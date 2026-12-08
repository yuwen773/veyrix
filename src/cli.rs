use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use serde::Serialize;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
};
use zeroize::Zeroize;

use crate::diag_export;
use crate::interlock::{self, GuardianLease, InstallLease, ReconnectLeaseOutcome};
use crate::json_out::{self, CliError, EffectiveConfigSummary, ErrorCode};
use crate::net::DirectHttpClient;
#[cfg(test)]
use crate::policy::PersistedGuardState;
use crate::portal::{self, Credentials, PORTAL_ORIGIN, PortalDiagnosis};
use crate::probe::{self, ConnectivityKind, InternetCheck};
use crate::scm::{self, LegacyServiceStatus, ScmState};
use crate::service::{self, SERVICE_NAME};
use crate::store::{
    Config, GuardMigrationOutcome, LEGACY_AUTONETGUARD_DATA_DIR, StatusSnapshot, Store,
    validate_path_components,
};
use crate::wifi::{self, WifiActionResult, WifiProfile, WifiState};

#[derive(Parser, Debug)]
#[command(
    name = "veyrix",
    version,
    about = "Veyrix — Quietly resilient. 极简 Windows 校园网自愈守护服务与 CLI（CSUST Dr.COM）"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    pub fn wants_json(&self) -> bool {
        match &self.command {
            Command::Status { json }
            | Command::Diagnose { json, .. }
            | Command::Wifi { json }
            | Command::Logs { json, .. } => *json,
            Command::Config {
                action: ConfigAction::Show { json } | ConfigAction::Set { json, .. },
            } => *json,
            _ => false,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// 交互式配置主校园 Wi-Fi、自动拉回策略与加密凭据（需管理员权限；不清除已有认证暂停）
    Setup,
    /// 查看当前运行状态、服务状态、连通性分类与上次恢复耗时
    Status {
        /// 以实验性 JSON 格式输出（schema_version: 0.2-experimental）
        #[arg(long)]
        json: bool,
    },
    /// 只读完整诊断：Wi-Fi、绑定网卡直连外网、Dr.COM 门户状态（不改动网络，不发密码）
    Diagnose {
        /// 可选指定 Wi-Fi 配置名（未配置时自动检测当前已连 Wi-Fi）
        #[arg(long)]
        profile: Option<String>,
        /// 以实验性 JSON 格式输出（schema_version: 0.2-experimental）
        #[arg(long)]
        json: bool,
        /// 按严格结构化字段白名单导出脱敏诊断 JSON 包（不含凭据、日志原文、IP/MAC、SSID）
        #[arg(long)]
        export: Option<PathBuf>,
    },
    /// 列出本机所有已保存的 Wi-Fi 配置
    Wifi {
        /// 以实验性 JSON 格式输出（schema_version: 0.2-experimental）
        #[arg(long)]
        json: bool,
    },
    /// 查看最近日志
    Logs {
        /// 显示行数（默认 50）
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// 以实验性 JSON 格式输出（schema_version: 0.2-experimental）
        #[arg(long)]
        json: bool,
    },
    /// 查看或局部修改私有配置（需管理员权限；绝不输出凭据或清除安全暂停）
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// 暂停自动恢复（后台服务继续运行）
    Pause,
    /// 恢复自动自愈
    Resume,
    /// 解除安全认证暂停（如改完密码或核实网络后；状态文件损坏时拒绝自动解除）
    Unblock,
    /// 手动触发一次主校园 Wi-Fi 连接/拉回（与后台守护者单写者协调）
    Reconnect,
    /// 从过渡版 AutoNetGuard 保守迁移安全暂停、待决提交与断线额度（需管理员权限）
    MigrateState {
        /// 回退：在两边均已禁用并停写时，将安全状态交接回 AutoNetGuard
        #[arg(long)]
        to_legacy: bool,
    },
    /// 安装并启动 Windows 后台服务 Veyrix（需管理员权限）
    Install {
        /// 仅当旧版 AutoNet/AutoNetGuard 服务存在冲突时使用：安装文件但不启动、设为手动启动
        /// （不会绕过服务/前台的运行时互斥检查）
        #[arg(long)]
        allow_coexist: bool,
    },
    /// 停止并卸载 Windows 后台服务 Veyrix（需管理员权限）
    Uninstall {
        /// 一并删除数据目录（默认保留配置与日志）
        #[arg(long)]
        purge: bool,
    },
    /// 前台运行自愈循环（便于本地观察调试，Ctrl+C 退出）
    Run,
    /// 供 Windows 服务控制管理器 (SCM) 调用的内部入口
    #[command(hide = true)]
    Service,
    #[command(name = "__history-ipc", hide = true)]
    HistoryIpc,
    #[command(name = "__service-reconnect", hide = true)]
    ServiceReconnect,
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// 查看私有磁盘配置真值（需管理员权限；绝不解密或打印凭据）
    Show {
        /// 以实验性 JSON 格式输出（schema_version: 0.2-experimental）
        #[arg(long)]
        json: bool,
    },
    /// 局部更新非凭据策略开关（需管理员权限；未传入项保留原值）
    Set {
        /// 是否自动从其他未礼让 Wi-Fi 拉回主校园 Wi-Fi
        #[arg(long)]
        reclaim_other_profiles: Option<bool>,
        /// 是否允许满足严格独立准入条件后的主动断线兜底（默认 false）
        #[arg(long)]
        allow_active_disconnect: Option<bool>,
        /// 接通交流电且启用自动恢复时是否阻止系统自动休眠
        #[arg(long)]
        keep_awake_on_ac: Option<bool>,
        /// 向礼让名单添加外部 Wi-Fi 配置名（可多次指定）
        #[arg(long = "add-ignore-profile")]
        add_ignore_profile: Vec<String>,
        /// 从礼让名单移除指定 Wi-Fi 配置名（可多次指定）
        #[arg(long = "remove-ignore-profile")]
        remove_ignore_profile: Vec<String>,
        /// 清空礼让名单（与 --add-ignore-profile 互斥）
        #[arg(long, conflicts_with = "add_ignore_profile")]
        clear_ignore_profiles: bool,
        /// 切换主校园 Wi-Fi（自动校验本机已保存配置并同步更新网卡 GUID）
        #[arg(long)]
        wifi_profile: Option<String>,
        /// 以实验性 JSON 格式输出更新结果
        #[arg(long)]
        json: bool,
    },
}

pub fn dispatch(cli: Cli) -> Result<()> {
    let store = Store::default_location();
    match cli.command {
        Command::Setup => cmd_setup(&store),
        Command::Status { json } => cmd_status(&store, json),
        Command::Diagnose {
            profile,
            json,
            export,
        } => cmd_diagnose(&store, profile.as_deref(), json, export.as_deref()),
        Command::Wifi { json } => cmd_wifi(json),
        Command::Logs { lines, json } => cmd_logs(&store, lines, json),
        Command::Config { action } => match action {
            ConfigAction::Show { json } => cmd_config_show(&store, json),
            ConfigAction::Set {
                reclaim_other_profiles,
                allow_active_disconnect,
                keep_awake_on_ac,
                add_ignore_profile,
                remove_ignore_profile,
                clear_ignore_profiles,
                wifi_profile,
                json,
            } => cmd_config_set(
                &store,
                ConfigPatch {
                    reclaim_other_profiles,
                    allow_active_disconnect,
                    keep_awake_on_ac,
                    add_ignore_profiles: add_ignore_profile,
                    remove_ignore_profiles: remove_ignore_profile,
                    clear_ignore_profiles,
                    wifi_profile,
                },
                json,
            ),
        },
        Command::Pause => cmd_set_enabled(&store, false),
        Command::Resume => cmd_set_enabled(&store, true),
        Command::Unblock => cmd_unblock(&store),
        Command::Reconnect => cmd_reconnect(&store),
        Command::MigrateState { to_legacy } => cmd_migrate_state(&store, to_legacy),
        Command::Install { allow_coexist } => scm::install_service(&store, allow_coexist),
        Command::Uninstall { purge } => scm::uninstall_service(&store, purge),
        Command::Run => service::run_foreground(store),
        Command::Service => service::run_windows_service(),
        Command::HistoryIpc => crate::history_pipe::cli_request(),
        Command::ServiceReconnect => crate::reconnect_pipe::cli_request(),
    }
}

#[derive(Debug, Serialize)]
struct WifiListJson {
    profiles: Vec<WifiProfile>,
}

fn cmd_wifi(json: bool) -> Result<()> {
    let profiles = wifi::list_profiles()?;
    if json {
        return json_out::print_ok(WifiListJson { profiles });
    }
    if profiles.is_empty() {
        println!("未发现任何已保存的无线配置。");
        return Ok(());
    }
    for (idx, p) in profiles.iter().enumerate() {
        let conn = if p.connected {
            " [当前已连接]"
        } else {
            ""
        };
        let scope = if p.all_users {
            "所有用户"
        } else {
            "仅当前用户(注意：锁屏开机自启不可用)"
        };
        println!(
            "{:>2}. {} | 网卡: {} ({}) | {}{}",
            idx + 1,
            p.name,
            p.interface_name,
            p.interface_id,
            scope,
            conn
        );
    }
    Ok(())
}

fn cmd_setup(store: &Store) -> Result<()> {
    let _maintenance = InstallLease::acquire()?;
    if store.has_install_journal()? {
        bail!("安装事务尚未恢复，请先执行 veyrix install");
    }
    let profiles = wifi::list_profiles()?;
    if profiles.is_empty() {
        bail!("未找到任何已保存的 Wi-Fi 配置，请先在 Windows 中连接一次校园 Wi-Fi。");
    }

    println!("=== Veyrix 校园网自愈配置（Quietly resilient.） ===");
    println!("数据目录：{}", store.root().display());
    // 在询问密码之前完成安全目录创建与 ACL 验证，避免凭据写入到未受保护的目录。
    store.prepare_private_storage()?;

    println!("\n可用的已保存 Wi-Fi 配置：");
    let mut default_idx = 0usize;
    for (i, p) in profiles.iter().enumerate() {
        if p.connected {
            default_idx = i;
        }
        let conn = if p.connected { " *当前连接*" } else { "" };
        let user_warn = if !p.all_users {
            " [仅当前用户]"
        } else {
            ""
        };
        println!(
            "  [{}] {} ({}){}{}",
            i + 1,
            p.name,
            p.interface_name,
            user_warn,
            conn
        );
    }

    let choice_str = prompt_line(&format!(
        "\n请选择主校园 Wi-Fi 编号 [默认 {}]：",
        default_idx + 1
    ))?;
    let chosen_idx = if choice_str.is_empty() {
        default_idx
    } else {
        let n: usize = choice_str.parse().context("请输入有效的数字编号")?;
        if n == 0 || n > profiles.len() {
            bail!("编号超出范围");
        }
        n - 1
    };
    let chosen = &profiles[chosen_idx];
    if !chosen.all_users {
        println!(
            "提醒：配置 `{}` 仅对当前用户保存，开机停在 Windows 登录界面时 SYSTEM 服务可能无法连接它；\
             建议在 Windows 网络设置里将其保存为所有用户配置。",
            chosen.name
        );
    }

    let reclaim_ans =
        prompt_line("若 Windows 自动切到其他 Wi-Fi，是否自动拉回主 SSID？[Y/n，默认 Y]：")?;
    let reclaim_other_profiles = !reclaim_ans.eq_ignore_ascii_case("n");

    let ignore_raw = if reclaim_other_profiles {
        prompt_line("需要礼让（不拉回）的 Wi-Fi 名称，如手机热点（逗号分隔，可留空）：")?
    } else {
        String::new()
    };
    let ignore_profiles: Vec<String> = ignore_raw
        .split([',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let existing_creds = store.load_credentials().ok().flatten();
    let username = if let Some(old) = &existing_creds {
        let input = prompt_line(&format!("校园网账号 [直接回车沿用 {}]：", old.username))?;
        if input.is_empty() {
            old.username.clone()
        } else {
            input
        }
    } else {
        let input = prompt_line("校园网账号：")?;
        if input.is_empty() {
            bail!("账号不能为空");
        }
        input
    };

    let mut password = prompt_secret("校园网密码（输入不回显；同账号留空则保留原密码）：")?;
    if password.is_empty() {
        if let Some(old) = &existing_creds
            && old.username == username
        {
            password = old.password.clone();
        } else {
            bail!("首次配置或更换账号时密码不能为空");
        }
    }

    let cfg = Config {
        enabled: true,
        interface_id: chosen.interface_id.clone(),
        wifi_profile: chosen.name.clone(),
        reclaim_other_profiles,
        ignore_profiles,
        allow_active_disconnect: store
            .load_config()?
            .is_some_and(|old| old.allow_active_disconnect),
        keep_awake_on_ac: true,
        portal_origin: PORTAL_ORIGIN.into(),
    };

    let creds = Credentials {
        username,
        password: password.clone(),
    };
    password.zeroize();

    let _state_lock = store.wait_for_guard_state_lock()?;
    store.save_credentials(&creds)?;
    store.save_config(&cfg)?;

    println!("\n配置已保存（密码已使用 Windows DPAPI 机器级加密）：");
    println!("  主校园 Wi-Fi：{}", cfg.wifi_profile);
    println!(
        "  自动拉回主 SSID：{}",
        if cfg.reclaim_other_profiles {
            "开启"
        } else {
            "关闭"
        }
    );
    if !cfg.ignore_profiles.is_empty() {
        println!("  礼让列表：{}", cfg.ignore_profiles.join(", "));
    }

    // 严格职责分离：setup 绝不修改、覆盖或清除 guard_state.json；仅做只读检查并提醒用户显式处理。
    if let Some(notice) = guard_state_notice_after_setup(store) {
        println!("\n{notice}");
    }
    Ok(())
}

/// 只读检查 `guard_state.json` 并在存在安全暂停/待决/损坏时生成明确提示（绝不修改文件）。
fn guard_state_notice_after_setup(store: &Store) -> Option<String> {
    if !store.guard_state_path().exists() {
        return None;
    }
    match store.load_guard_state() {
        Ok(gs) if gs.paused_reason.is_some() || gs.submission_pending => {
            let reason = gs.paused_reason.as_deref().unwrap_or("上次凭据提交待决");
            Some(format!(
                "[安全提醒] 当前守卫状态仍处于认证暂停/待决（{reason}）。\n\
                 `veyrix setup` 不会隐式清除安全暂停；确认账号与密码无误后，请显式执行 `veyrix unblock`。"
            ))
        }
        Ok(_) => None,
        Err(err) => Some(format!(
            "[安全提醒] 守卫状态文件损坏或无法读取（{}：{err}）。\n\
             `veyrix setup` 已按安全策略保留原文件且不会重置；请人工核查后再决定处理方式。",
            store.guard_state_path().display()
        )),
    }
}

fn cmd_migrate_state(store: &Store, to_legacy: bool) -> Result<()> {
    let _maintenance = InstallLease::acquire()?;
    let _guardian = interlock::lock_idle_guardian()?;
    if let Some(conflict) = interlock::legacy_service_conflict() {
        bail!("请先停止旧版守护并取消自动启动：{conflict}");
    }
    store.prepare_private_storage()?;
    let _state = store.wait_for_guard_state_lock()?;
    if !store.is_default_production_location() {
        bail!("迁移须使用固定 Veyrix 数据目录");
    }
    let legacy_root = Path::new(LEGACY_AUTONETGUARD_DATA_DIR);
    if to_legacy {
        scm::require_service_disabled(SERVICE_NAME, true)?;
        scm::require_service_disabled("AutoNetGuard", false)?;
        if store.has_install_journal()? {
            bail!("安装事务尚未恢复，请先执行 veyrix install");
        }
        store.transfer_guard_state_to_legacy(legacy_root)?;
        println!("已回读确认旧版守卫状态，旧版保留安全暂停。");
        return Ok(());
    }
    if legacy_root
        .join("private")
        .join("guard_state.json")
        .try_exists()?
    {
        scm::require_service_disabled("AutoNetGuard", true)?;
    }
    let outcome = store.migrate_legacy_guard_state_from(legacy_root)?;
    match outcome {
        GuardMigrationOutcome::NotNeeded => {
            println!(
                "未发现旧版守卫状态文件（{LEGACY_AUTONETGUARD_DATA_DIR}\\private\\guard_state.json），无需迁移。"
            );
        }
        GuardMigrationOutcome::AlreadyUpToDate => {
            let cur = store.load_guard_state_or_block();
            println!(
                "Veyrix 安全状态已包含旧版全部约束，无需变更（暂停={}，待决={}，提交次数={}，断线次数={}）。",
                cur.paused_reason.is_some(),
                cur.submission_pending,
                cur.submission_attempts,
                cur.disconnect_attempts
            );
        }
        GuardMigrationOutcome::Migrated(state) => {
            println!(
                "已从 AutoNetGuard 保守迁移安全状态至 {}：",
                store.guard_state_path().display()
            );
            println!(
                "  安全暂停：{}",
                state.paused_reason.as_deref().unwrap_or("无")
            );
            println!(
                "  待决提交：{}",
                if state.submission_pending {
                    "是"
                } else {
                    "否"
                }
            );
            println!("  提交次数：{}", state.submission_attempts);
            println!("  断线次数：{}/3", state.disconnect_attempts);
        }
        GuardMigrationOutcome::BlockedFromCorruptLegacy(reason) => {
            eprintln!("警告：{reason}");
            eprintln!(
                "已在 {} 落盘安全暂停；人工排查确认前 Veyrix 不会自动提交凭据。",
                store.guard_state_path().display()
            );
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct LegacyServiceJson {
    name: &'static str,
    installed: bool,
    state: ScmState,
    auto_starts: bool,
    conflicts: bool,
}

impl From<LegacyServiceStatus> for LegacyServiceJson {
    fn from(s: LegacyServiceStatus) -> Self {
        Self {
            name: s.name,
            installed: s.installed,
            state: s.state,
            auto_starts: s.auto_starts(),
            conflicts: s.conflicts(),
        }
    }
}

#[derive(Debug, Serialize)]
struct StatusJsonData {
    service_name: &'static str,
    service_state: ScmState,
    legacy_services: Vec<LegacyServiceJson>,
    snapshot: Option<StatusSnapshot>,
}

fn cmd_status(store: &Store, json: bool) -> Result<()> {
    let svc_state = scm::query_service_state(SERVICE_NAME);
    let legacy_statuses = scm::all_legacy_statuses();
    let snapshot = store.load_status()?;

    if json {
        return json_out::print_ok(StatusJsonData {
            service_name: SERVICE_NAME,
            service_state: svc_state,
            legacy_services: legacy_statuses.into_iter().map(Into::into).collect(),
            snapshot,
        });
    }

    println!("=== Veyrix 状态（Quietly resilient.） ===");
    println!("  后台服务 ({SERVICE_NAME})：{}", svc_state.label());
    for legacy in legacy_statuses {
        if legacy.conflicts() {
            println!(
                "  [冲突警告] {} —— 请停用并设为手动/禁用。",
                legacy.summary()
            );
        } else if legacy.installed && legacy.state != ScmState::NotInstalled {
            println!(
                "  旧版回退 ({})：{}（无冲突）",
                legacy.name,
                legacy.state.label()
            );
        }
    }

    match snapshot {
        Some(st) => {
            let local_time = st.updated_at.with_timezone(&Local);
            println!("  更新时间：{}", local_time.format("%Y-%m-%d %H:%M:%S"));
            println!("  总状态　：{}", st.state);
            println!("  主 Wi-Fi：{}（{}）", st.wifi_profile, st.wifi_state);
            let net_text = if st.direct_online {
                "可达".into()
            } else if let Some(kind) = st.connectivity {
                format!("不可达（{}）", kind.label())
            } else if st.dns_failure {
                "不可达（DNS 解析异常，不计入断线判定）".into()
            } else {
                "不可达".into()
            };
            println!("  外网直连：{net_text}");
            println!("  门户状态：{}", st.portal_state);
            println!(
                "  自动恢复：{}",
                if st.enabled { "已开启" } else { "已暂停" }
            );
            if let Some(cfg_sum) = &st.effective_config {
                println!(
                    "  生效策略：拉回={} | 主动断线={} | 交流防休眠={} | 礼让项={} | 凭据={}",
                    if cfg_sum.reclaim_other_profiles {
                        "开"
                    } else {
                        "关"
                    },
                    if cfg_sum.allow_active_disconnect {
                        "开"
                    } else {
                        "关"
                    },
                    if cfg_sum.keep_awake_on_ac {
                        "开"
                    } else {
                        "关"
                    },
                    cfg_sum.ignore_profiles_count,
                    if cfg_sum.has_credentials {
                        "已配置"
                    } else {
                        "未配置"
                    }
                );
            }
            if let Some(reason) = &st.paused_reason {
                println!("  安全暂停：{reason}");
            }
            if st.submission_pending {
                println!("  待决提交：是（等待只读复检/冷却）");
            }
            println!(
                "  动作统计：本轮尝试 {} 次 | 主动断线 {}/3 次",
                st.total_attempts, st.disconnect_attempts
            );
            if let Some(secs) = st.last_recovery_seconds {
                let at = st
                    .last_recovery_at
                    .map(|t| {
                        t.with_timezone(&Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default();
                println!("  上次恢复：{secs:.2} 秒（{at}）");
            }
            println!("  详情　　：{}", st.detail);
        }
        None => {
            println!("  尚无运行状态快照（服务未运行或尚未完成首轮检测）。");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct DiagnoseLinkJson {
    source: &'static str,
    profile_name: String,
    interface_id: String,
    state: WifiState,
    state_label: String,
    address: Option<String>,
    if_index: u32,
    dns_servers: Vec<String>,
}

#[derive(Debug, Serialize)]
struct DiagnoseJsonData {
    target_found: bool,
    link: Option<DiagnoseLinkJson>,
    internet: Option<InternetCheck>,
    portal: Option<PortalDiagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exported_path: Option<String>,
}

fn cmd_diagnose(
    store: &Store,
    override_profile: Option<&str>,
    json: bool,
    export_path: Option<&Path>,
) -> Result<()> {
    let target = resolve_diagnose_target(
        export_path.is_none().then_some(store),
        override_profile,
        wifi::list_profiles,
    )?;
    let svc_state = scm::query_service_state(SERVICE_NAME);
    let legacy_statuses = scm::all_legacy_statuses();
    let status_snapshot = store.load_status().ok().flatten();

    let Some((iface_id, profile_name, origin, source)) = target else {
        let exported_str = if let Some(path) = export_path {
            let bundle = diag_export::build_bundle(
                svc_state,
                &legacy_statuses,
                status_snapshot.as_ref(),
                false,
                None,
                None,
                None,
            );
            diag_export::write_bundle(path, &bundle)?;
            Some(path.display().to_string())
        } else {
            None
        };

        if json {
            return json_out::print_ok(DiagnoseJsonData {
                target_found: false,
                link: None,
                internet: None,
                portal: None,
                exported_path: exported_str,
            });
        }

        println!("=== Veyrix 只读诊断（不修改 Wi-Fi、不加载或提交凭据）===");
        println!("未检测到已配置的校园 Wi-Fi，且当前未连接任何 Wi-Fi。");
        println!("可先连接校园 Wi-Fi，或使用 `veyrix diagnose --profile <名称>` 指定配置。");
        if let Some(exported) = exported_str {
            println!(
                "\n已按严格字段白名单导出脱敏诊断包至：{exported}（不含凭据、日志原文、IP/MAC、SSID 及本机用户信息）。"
            );
        }
        return Ok(());
    };

    let link = wifi::read_link(&iface_id, &profile_name)?;
    let (net_check, portal_diag) = if link.state == WifiState::Ready {
        let http = DirectHttpClient::from_link(&link).context("初始化绑定网卡客户端失败")?;
        let net = probe::check_internet(&http);
        let portal = portal::diagnose_portal(&http, &origin);
        (Some(net), Some(portal))
    } else {
        (None, None)
    };

    let exported_str = if let Some(path) = export_path {
        let bundle = diag_export::build_bundle(
            svc_state,
            &legacy_statuses,
            status_snapshot.as_ref(),
            true,
            Some(&link),
            net_check.as_ref(),
            portal_diag.as_ref(),
        );
        diag_export::write_bundle(path, &bundle)?;
        Some(path.display().to_string())
    } else {
        None
    };

    if json {
        return json_out::print_ok(DiagnoseJsonData {
            target_found: true,
            link: Some(DiagnoseLinkJson {
                source,
                profile_name,
                interface_id: iface_id,
                state_label: link.state.label(),
                state: link.state,
                address: link.address.map(|a| a.to_string()),
                if_index: link.if_index,
                dns_servers: link.dns_servers.iter().map(|d| d.to_string()).collect(),
            }),
            internet: net_check,
            portal: portal_diag,
            exported_path: exported_str,
        });
    }

    println!("=== Veyrix 只读诊断（不修改 Wi-Fi、不加载或提交凭据）===");
    println!("[1/3] Wi-Fi 链路检查（来源：{source}）");
    println!("  目标配置：{profile_name}");
    println!("  网卡 GUID：{iface_id}");
    println!("  链路状态：{}", link.state.label());
    println!(
        "  网卡 IPv4：{}（接口索引 {}）",
        link.address
            .map(|a| a.to_string())
            .unwrap_or_else(|| "无".into()),
        link.if_index
    );
    let dns_text = if link.dns_servers.is_empty() {
        "无".into()
    } else {
        link.dns_servers
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("  网卡 DNS：{dns_text}");

    let (Some(net_check), Some(diag)) = (net_check, portal_diag) else {
        println!("\n结论：Wi-Fi 链路未就绪，跳过外网与门户探测。");
        if let Some(exported) = exported_str {
            println!(
                "\n已按严格字段白名单导出脱敏诊断包至：{exported}（不含凭据、日志原文、IP/MAC、SSID 及本机用户信息）。"
            );
        }
        return Ok(());
    };

    println!("\n[2/3] 绑定网卡直连外网探测（绕过系统代理/TUN）");
    for p in &net_check.probes {
        println!(
            "  - {:<16} {:<6} {:>4}ms  {}",
            p.target,
            if p.passed { "PASS" } else { "FAIL" },
            p.elapsed_ms,
            p.detail
        );
    }
    let ip_live_text = match net_check.ip_liveness_reachable {
        Some(true) => "（无域名双公网 IP 存活：可达）",
        Some(false) => "（无域名双公网 IP 存活：不可达）",
        None => "",
    };
    println!(
        "  直连结论：{}{} {}",
        if net_check.online {
            "校园网直连在线"
        } else {
            net_check.connectivity.label()
        },
        ip_live_text,
        if net_check.connectivity == ConnectivityKind::DnsFailure {
            "[纯 DNS 故障，不触发主动断线]"
        } else if net_check.connectivity == ConnectivityKind::ConnectivityUnknown {
            "[外网 DNS 失败，需结合门户与双 IP 结果判断]"
        } else {
            ""
        }
    );

    println!("\n[3/3] CSUST Dr.COM 门户只读诊断（{origin}）");
    println!(
        "  门户状态：{}（耗时 {}ms）",
        diag.portal_state.label(),
        diag.elapsed_ms
    );
    println!(
        "  客户端 IPv4：{}（来源：{}）",
        if diag.has_client_ipv4 {
            "已获取"
        } else {
            "缺失"
        },
        diag.address_source
    );
    println!(
        "  网关 302：{} | 登录参数就绪：{}",
        if diag.gateway_redirect_seen {
            "已捕获"
        } else {
            "无重定向"
        },
        if diag.gateway_ready_for_login {
            "是"
        } else {
            "否"
        }
    );
    println!(
        "  802 配置标志：{}",
        if diag.config_flags_ok {
            "正常（en_md5/password_cut/enable_r3=0）"
        } else {
            "未通过"
        }
    );
    println!("  诊断结论：{}", diag.summary);

    if let Some(exported) = exported_str {
        println!(
            "\n已按严格字段白名单导出脱敏诊断包至：{exported}（不含凭据、日志原文、IP/MAC、SSID 及本机用户信息）。"
        );
    }

    Ok(())
}

fn resolve_diagnose_target(
    config_store: Option<&Store>,
    override_profile: Option<&str>,
    list_profiles: impl FnOnce() -> Result<Vec<WifiProfile>>,
) -> Result<Option<(String, String, String, &'static str)>> {
    if let Some(name) = override_profile {
        let profiles = list_profiles()?;
        let matched = profiles
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("未找到名为 `{name}` 的已保存 Wi-Fi 配置"))?;
        return Ok(Some((
            matched.interface_id,
            matched.name,
            PORTAL_ORIGIN.into(),
            "命令行 --profile",
        )));
    }
    if let Some(store) = config_store
        && let Ok(Some(cfg)) = store.load_config()
    {
        return Ok(Some((
            cfg.interface_id,
            cfg.wifi_profile,
            cfg.portal_origin,
            "已保存配置",
        )));
    }
    let profiles = list_profiles()?;
    if let Some(conn) = profiles.into_iter().find(|p| p.connected) {
        return Ok(Some((
            conn.interface_id,
            conn.name,
            PORTAL_ORIGIN.into(),
            "自动检测当前已连 Wi-Fi",
        )));
    }
    Ok(None)
}

#[derive(Debug, Serialize)]
struct LogsJsonData {
    requested_lines: usize,
    count: usize,
    entries: Vec<String>,
}

fn cmd_logs(store: &Store, lines: usize, json: bool) -> Result<()> {
    let entries = store.read_recent_logs(lines)?;
    if json {
        return json_out::print_ok(LogsJsonData {
            requested_lines: lines,
            count: entries.len(),
            entries,
        });
    }
    if entries.is_empty() {
        println!("暂无日志（目录：{}）。", store.logs_dir().display());
        return Ok(());
    }
    for line in entries {
        println!("{line}");
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct ConfigPatch {
    reclaim_other_profiles: Option<bool>,
    allow_active_disconnect: Option<bool>,
    keep_awake_on_ac: Option<bool>,
    add_ignore_profiles: Vec<String>,
    remove_ignore_profiles: Vec<String>,
    clear_ignore_profiles: bool,
    wifi_profile: Option<String>,
}

impl ConfigPatch {
    fn is_empty(&self) -> bool {
        self.reclaim_other_profiles.is_none()
            && self.allow_active_disconnect.is_none()
            && self.keep_awake_on_ac.is_none()
            && self.add_ignore_profiles.is_empty()
            && self.remove_ignore_profiles.is_empty()
            && !self.clear_ignore_profiles
            && self.wifi_profile.is_none()
    }
}

#[derive(Debug, Clone, Serialize)]
struct ConfigShowData {
    enabled: bool,
    interface_id: String,
    wifi_profile: String,
    reclaim_other_profiles: bool,
    ignore_profiles: Vec<String>,
    allow_active_disconnect: bool,
    keep_awake_on_ac: bool,
    portal_origin: String,
    has_credentials: bool,
    matches_running_snapshot: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
struct ConfigSetJsonData {
    changed: bool,
    config: ConfigShowData,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

fn config_not_found() -> anyhow::Error {
    CliError::new(
        ErrorCode::ConfigNotFound,
        "尚未配置，请先以管理员运行 `veyrix setup`",
    )
    .into_anyhow()
}

fn require_config_path(store: &Store) -> Result<()> {
    let path = store.config_path();
    validate_path_components(&path)?;
    if !path.try_exists()? {
        return Err(config_not_found());
    }
    Ok(())
}

fn read_config_show(store: &Store) -> Result<ConfigShowData> {
    require_config_path(store)?;
    let _state = store.wait_for_guard_state_lock()?;
    let _pins = store.pin_storage()?;
    store.verify_runtime_storage()?;
    let cfg = store.load_config()?.ok_or_else(config_not_found)?;
    Ok(build_config_show_data(store, cfg, store.has_credentials()?))
}

fn build_config_show_data(store: &Store, cfg: Config, has_credentials: bool) -> ConfigShowData {
    let summary = EffectiveConfigSummary::from_config(&cfg, has_credentials);
    let matches_running_snapshot = store.load_status().ok().flatten().and_then(|snap| {
        let effective = snap.effective_config?;
        let running = store.load_running_config(snap.updated_at).ok().flatten()?;
        Some(effective == summary && running == cfg)
    });
    ConfigShowData {
        enabled: cfg.enabled,
        interface_id: cfg.interface_id,
        wifi_profile: cfg.wifi_profile,
        reclaim_other_profiles: cfg.reclaim_other_profiles,
        ignore_profiles: cfg.ignore_profiles,
        allow_active_disconnect: cfg.allow_active_disconnect,
        keep_awake_on_ac: cfg.keep_awake_on_ac,
        portal_origin: cfg.portal_origin,
        has_credentials,
        matches_running_snapshot,
    }
}

fn cmd_config_show(store: &Store, json: bool) -> Result<()> {
    let data = read_config_show(store)?;
    if json {
        return json_out::print_ok(data);
    }

    println!("=== Veyrix 私有配置（磁盘真值，不含凭据）===");
    println!("  自动恢复：{}", if data.enabled { "开启" } else { "暂停" });
    println!(
        "  主 Wi-Fi：{}（网卡 {}）",
        data.wifi_profile, data.interface_id
    );
    println!(
        "  自动拉回主 SSID：{}",
        if data.reclaim_other_profiles {
            "开启"
        } else {
            "关闭"
        }
    );
    println!(
        "  礼让名单：{}",
        if data.ignore_profiles.is_empty() {
            "无".to_string()
        } else {
            data.ignore_profiles.join(", ")
        }
    );
    println!(
        "  主动断线兜底：{}",
        if data.allow_active_disconnect {
            "开启"
        } else {
            "关闭（推荐默认）"
        }
    );
    println!(
        "  交流电防休眠：{}",
        if data.keep_awake_on_ac {
            "开启"
        } else {
            "关闭"
        }
    );
    println!("  门户地址：{}", data.portal_origin);
    println!(
        "  加密凭据：{}",
        if data.has_credentials {
            "已配置（DPAPI LocalMachine）"
        } else {
            "未配置"
        }
    );
    if let Some(matches) = data.matches_running_snapshot {
        println!(
            "  与运行快照一致：{}",
            if matches {
                "是"
            } else {
                "否（服务尚未发布与磁盘配置一致的状态）"
            }
        );
    }
    Ok(())
}

fn validate_config_patch(patch: &ConfigPatch) -> Result<()> {
    if patch.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "请至少指定一项需要修改的配置参数（可运行 `veyrix config set --help` 查看）",
        )
        .into_anyhow());
    }

    if patch.add_ignore_profiles.iter().any(|name| {
        patch
            .remove_ignore_profiles
            .iter()
            .any(|removed| name.trim().eq_ignore_ascii_case(removed.trim()))
    }) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "不能在同一次更新中添加并移除同名礼让 Wi-Fi",
        )
        .into_anyhow());
    }
    Ok(())
}

fn apply_config_patch(
    cfg: &mut Config,
    patch: &ConfigPatch,
    available_profiles: Option<&[WifiProfile]>,
) -> Result<(bool, Option<String>)> {
    let mut changed = false;
    let mut warning = None;

    if let Some(v) = patch.reclaim_other_profiles
        && cfg.reclaim_other_profiles != v
    {
        cfg.reclaim_other_profiles = v;
        changed = true;
    }

    if let Some(v) = patch.allow_active_disconnect
        && cfg.allow_active_disconnect != v
    {
        cfg.allow_active_disconnect = v;
        changed = true;
    }

    if let Some(v) = patch.keep_awake_on_ac
        && cfg.keep_awake_on_ac != v
    {
        cfg.keep_awake_on_ac = v;
        changed = true;
    }

    if patch.clear_ignore_profiles && !cfg.ignore_profiles.is_empty() {
        cfg.ignore_profiles.clear();
        changed = true;
    }

    for raw in &patch.remove_ignore_profiles {
        let name = raw.trim();
        if name.is_empty() {
            return Err(
                CliError::new(ErrorCode::InvalidArgument, "礼让 Wi-Fi 名称不能为空").into_anyhow(),
            );
        }
        let before = cfg.ignore_profiles.len();
        cfg.ignore_profiles
            .retain(|p| !p.eq_ignore_ascii_case(name));
        if cfg.ignore_profiles.len() != before {
            changed = true;
        }
    }

    for raw in &patch.add_ignore_profiles {
        let name = raw.trim();
        if name.is_empty() {
            return Err(
                CliError::new(ErrorCode::InvalidArgument, "礼让 Wi-Fi 名称不能为空").into_anyhow(),
            );
        }
        if !cfg
            .ignore_profiles
            .iter()
            .any(|p| p.eq_ignore_ascii_case(name))
        {
            cfg.ignore_profiles.push(name.to_string());
            changed = true;
        }
    }

    if let Some(raw_profile) = &patch.wifi_profile {
        let target_name = raw_profile.trim();
        if target_name.is_empty() {
            return Err(
                CliError::new(ErrorCode::InvalidArgument, "主 Wi-Fi 名称不能为空").into_anyhow(),
            );
        }
        let profiles = available_profiles.ok_or_else(|| {
            CliError::new(ErrorCode::InternalError, "无法读取本机已保存 Wi-Fi 列表").into_anyhow()
        })?;
        let matched = profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(target_name))
            .ok_or_else(|| {
                CliError::new(
                    ErrorCode::ConfigInvalid,
                    format!("未找到名为 `{target_name}` 的已保存 Wi-Fi 配置"),
                )
                .into_anyhow()
            })?;
        if !matched.all_users {
            warning = Some(format!(
                "配置 `{}` 仅对当前用户保存，锁屏/开机无人值守时 SYSTEM 服务可能无法连接",
                matched.name
            ));
        }
        if cfg.wifi_profile != matched.name || cfg.interface_id != matched.interface_id {
            cfg.wifi_profile = matched.name.clone();
            cfg.interface_id = matched.interface_id.clone();
            changed = true;
        }
    }

    cfg.validate()
        .map_err(|e| CliError::new(ErrorCode::ConfigInvalid, format!("{e:#}")).into_anyhow())?;
    Ok((changed, warning))
}

fn apply_config_set_locked(
    store: &Store,
    patch: &ConfigPatch,
    available_profiles: Option<&[WifiProfile]>,
) -> Result<ConfigSetJsonData> {
    validate_config_patch(patch)?;
    let _pins = store.pin_storage()?;
    store.verify_runtime_storage()?;
    if store.has_install_journal()? {
        return Err(CliError::new(
            ErrorCode::LockConflict,
            "安装事务尚未恢复，请先执行 veyrix install",
        )
        .into_anyhow());
    }
    let mut cfg = store.load_config()?.ok_or_else(config_not_found)?;
    let (changed, warning) = apply_config_patch(&mut cfg, patch, available_profiles)?;
    let has_credentials = store.has_credentials()?;
    if changed {
        store.save_config(&cfg)?;
        store.append_log("INFO", "已通过 `veyrix config set` 局部更新配置。");
    }
    let show = build_config_show_data(store, cfg, has_credentials);
    Ok(ConfigSetJsonData {
        changed,
        config: show,
        warning,
    })
}

fn cmd_config_set(store: &Store, patch: ConfigPatch, json: bool) -> Result<()> {
    validate_config_patch(&patch)?;
    require_config_path(store)?;
    let _maintenance = InstallLease::acquire()?;
    let _state = store.wait_for_guard_state_lock()?;
    let profiles = if patch.wifi_profile.is_some() {
        Some(wifi::list_profiles()?)
    } else {
        None
    };
    let result = apply_config_set_locked(store, &patch, profiles.as_deref())?;
    if json {
        return json_out::print_ok(result);
    }

    if result.changed {
        println!("配置已保存。可用 veyrix config show 检查服务是否已加载新配置。");
    } else {
        println!("配置未发生变化（指定参数与当前值相同）。");
    }
    if let Some(warn) = result.warning {
        println!("提醒：{warn}");
    }
    Ok(())
}

fn cmd_set_enabled(store: &Store, enabled: bool) -> Result<()> {
    let _maintenance = InstallLease::acquire()?;
    if store.has_install_journal()? {
        bail!("安装事务尚未恢复，请先执行 veyrix install");
    }
    let _state = store.wait_for_guard_state_lock()?;
    let mut cfg = store
        .load_config()?
        .context("尚未配置，请先运行 `veyrix setup`")?;
    cfg.enabled = enabled;
    store.save_config(&cfg)?;
    let msg = if enabled {
        "已开启自动恢复（后台服务将在 2 秒内生效）。"
    } else {
        "已暂停自动恢复（后台服务将在 2 秒内生效）。"
    };
    store.append_log("INFO", msg);
    println!("{msg}");
    Ok(())
}

fn cmd_unblock(store: &Store) -> Result<()> {
    let _maintenance = InstallLease::acquire()?;
    if store.has_install_journal()? {
        bail!("安装事务尚未恢复，请先执行 veyrix install");
    }
    let _state = store.wait_for_guard_state_lock()?;
    if !store.unblock_auth()? {
        println!("当前没有认证暂停、待决提交或已使用的提交额度。");
        return Ok(());
    }
    store.append_log("INFO", "用户已通过 CLI 解除认证暂停。");
    println!("已解除认证暂停，后台服务将在下一轮检测中重新评估。");
    Ok(())
}

fn cmd_reconnect(store: &Store) -> Result<()> {
    let _admission = InstallLease::acquire()?;
    if store.has_install_journal()? {
        bail!("安装事务尚未恢复，请先执行 veyrix install");
    }
    match GuardianLease::try_acquire_for_reconnect(store)? {
        ReconnectLeaseOutcome::GuardianActive => {
            let _request_lock = store.lock_reconnect_request()?;
            let request = {
                let _state = store.wait_for_guard_state_lock()?;
                store.write_reconnect_request()?
            };
            let deadline = std::time::Instant::now() + crate::store::RECONNECT_TIMEOUT;
            while std::time::Instant::now() < deadline {
                if let Some((ok, message)) = store.read_reconnect_reply(&request)? {
                    if !ok {
                        bail!("{message}");
                    }
                    println!("{message}");
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            bail!("等待守护者重连回执超时，无法确认是否已执行")
        }
        ReconnectLeaseOutcome::Acquired(_lease) => {
            let cfg = store
                .load_config()?
                .context("尚未配置，请先运行 veyrix setup")?;
            if let Some(conflict) = interlock::legacy_service_conflict() {
                bail!("检测到旧服务冲突，中止重连：{conflict}");
            }
            match wifi::connect_profile(&cfg.interface_id, &cfg.wifi_profile, true)? {
                WifiActionResult::Issued => {
                    println!(
                        "已持独占租约请求连接/拉回主校园 Wi-Fi：{}",
                        cfg.wifi_profile
                    );
                }
                WifiActionResult::Skipped(why) => {
                    println!("跳过重连：{why}");
                }
                WifiActionResult::Failed(code) => {
                    bail!("请求连接失败，Win32 错误码 {code}");
                }
            }
            Ok(())
        }
    }
}

fn prompt_line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn prompt_secret(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;

    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut old_mode = 0u32;
    let echo_disabled = if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
        let got = unsafe { GetConsoleMode(handle, &mut old_mode) };
        if got != 0 {
            let new_mode = old_mode & !ENABLE_ECHO_INPUT;
            unsafe { SetConsoleMode(handle, new_mode) != 0 }
        } else {
            false
        }
    } else {
        false
    };

    if !echo_disabled {
        bail!("无法关闭控制台回显，已取消读取密码");
    }

    let mut line = zeroize::Zeroizing::new(String::new());
    let read_res = io::stdin().lock().read_line(&mut line);
    let restored = unsafe { SetConsoleMode(handle, old_mode) };
    println!();
    if restored == 0 {
        bail!("恢复控制台输入模式失败");
    }
    if read_res? == 0 {
        bail!("未读取到密码输入");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn isolated_store(tag: &str) -> Store {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("veyrix-cli-{tag}-{stamp}"));
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        store
    }

    #[test]
    fn setup_notice_preserves_paused_and_corrupt_guard_state_without_clearing() {
        let store = isolated_store("setup-preserve");
        let paused = PersistedGuardState {
            paused_reason: Some("凭据被拒绝".into()),
            disconnect_attempts: 2,
            submission_pending: true,
            submission_attempts: 2,
            ..PersistedGuardState::default()
        };
        store.save_guard_state(&paused).unwrap();

        let notice = guard_state_notice_after_setup(&store).expect("应提示存在安全暂停");
        assert!(notice.contains("veyrix unblock"));
        // 核验文件未被修改或清空
        assert_eq!(store.load_guard_state().unwrap(), paused);

        // 损坏文件同样不得被 setup 覆盖或重置
        std::fs::write(store.guard_state_path(), b"{ broken").unwrap();
        let corrupt_notice = guard_state_notice_after_setup(&store).expect("应提示状态文件损坏");
        assert!(corrupt_notice.contains("不会重置"));
        assert_eq!(
            std::fs::read_to_string(store.guard_state_path()).unwrap(),
            "{ broken"
        );

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn config_set_updates_only_requested_fields_and_preserves_guard_state() {
        let store = isolated_store("config-set-partial");
        let initial_cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec!["ExistingHotspot".into()],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&initial_cfg).unwrap();

        let paused = PersistedGuardState {
            paused_reason: Some("凭据被拒绝".into()),
            disconnect_attempts: 1,
            submission_pending: true,
            submission_attempts: 2,
            ..PersistedGuardState::default()
        };
        store.save_guard_state(&paused).unwrap();

        // 仅添加礼让项：必须保留 allow_active_disconnect=false 与 guard_state.json 不变
        let res = apply_config_set_locked(
            &store,
            &ConfigPatch {
                add_ignore_profiles: vec!["PhoneHotspot".into(), "existinghotspot".into()],
                ..ConfigPatch::default()
            },
            None,
        )
        .unwrap();
        assert!(res.changed);
        assert_eq!(
            res.config.ignore_profiles,
            vec!["ExistingHotspot", "PhoneHotspot"]
        );
        assert!(!res.config.allow_active_disconnect);
        assert!(res.config.keep_awake_on_ac);
        assert_eq!(store.load_guard_state().unwrap(), paused);

        // 切换主 Wi-Fi 应同步更新 interface_id，并提示仅当前用户配置
        let profiles = vec![WifiProfile {
            interface_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            interface_name: "WLAN".into(),
            name: "csust-5G".into(),
            all_users: false,
            connected: true,
        }];
        let res2 = apply_config_set_locked(
            &store,
            &ConfigPatch {
                wifi_profile: Some("csust-5g".into()),
                allow_active_disconnect: Some(true),
                ..ConfigPatch::default()
            },
            Some(&profiles),
        )
        .unwrap();
        assert!(res2.changed);
        assert_eq!(res2.config.wifi_profile, "csust-5G");
        assert_eq!(
            res2.config.interface_id,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
        assert!(res2.config.allow_active_disconnect);
        assert!(res2.warning.is_some());
        assert_eq!(store.load_guard_state().unwrap(), paused);

        let before = store.load_config().unwrap().unwrap();
        let conflict = ConfigPatch {
            add_ignore_profiles: vec![" HotspotA ".into()],
            remove_ignore_profiles: vec!["hotspota".into()],
            ..ConfigPatch::default()
        };
        let err = apply_config_set_locked(&store, &conflict, None).unwrap_err();
        assert_eq!(
            json_out::classify_error(&err).code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            store.load_config().unwrap().unwrap().ignore_profiles,
            before.ignore_profiles
        );

        // 空 patch 必须拒绝
        let err = apply_config_set_locked(&store, &ConfigPatch::default(), None).unwrap_err();
        assert_eq!(
            json_out::classify_error(&err).code,
            ErrorCode::InvalidArgument
        );

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn config_set_rejects_pending_install_journal_before_updating() {
        let store = isolated_store("config-install-journal");
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec![],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();
        std::fs::write(store.install_journal_path(), b"pending").unwrap();
        let state = store.lock_guard_state().unwrap();
        let err = apply_config_set_locked(
            &store,
            &ConfigPatch {
                keep_awake_on_ac: Some(false),
                ..ConfigPatch::default()
            },
            None,
        )
        .unwrap_err();
        assert_eq!(json_out::classify_error(&err).code, ErrorCode::LockConflict);
        assert_eq!(store.load_config().unwrap().unwrap(), cfg);
        drop(state);
        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn config_set_preserves_config_when_credential_metadata_is_invalid() {
        let store = isolated_store("config-invalid-credentials");
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec![],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();
        std::fs::create_dir(store.cred_path()).unwrap();
        assert!(store.has_credentials().is_err());
        let state = store.lock_guard_state().unwrap();

        let result = apply_config_set_locked(
            &store,
            &ConfigPatch {
                keep_awake_on_ac: Some(false),
                ..ConfigPatch::default()
            },
            None,
        );

        assert!(result.is_err());
        assert_eq!(store.load_config().unwrap().unwrap(), cfg);
        drop(state);
        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn diagnose_export_selects_connected_profile_instead_of_private_config() {
        let store = isolated_store("diagnose-export-target");
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "configured-campus".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec![],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();

        let normal_target =
            resolve_diagnose_target(Some(&store), None, || panic!("unexpected WLAN lookup"))
                .unwrap()
                .unwrap();
        assert_eq!(normal_target.1, "configured-campus");

        let profiles = || {
            Ok(vec![WifiProfile {
                interface_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                interface_name: "WLAN".into(),
                name: "connected-network".into(),
                all_users: true,
                connected: true,
            }])
        };
        let export_target = resolve_diagnose_target(None, None, profiles)
            .unwrap()
            .unwrap();
        assert_eq!(export_target.1, "connected-network");
        let explicit_target = resolve_diagnose_target(None, Some("CONNECTED-NETWORK"), profiles)
            .unwrap()
            .unwrap();
        assert_eq!(explicit_target.1, "connected-network");

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn config_show_reports_snapshot_match_and_legacy_status_compat() {
        let store = isolated_store("config-show-match");
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec!["HotspotA".into()],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();

        // 写入不含 schema_version / effective_config 的旧版 v0.1 status.json，验证平滑向后兼容
        let legacy_json = r#"{
            "updated_at": "2026-11-26T12:00:00Z",
            "state": "校园网在线",
            "detail": "ok",
            "enabled": true,
            "wifi_profile": "csust-bg",
            "wifi_state": "已连接",
            "direct_online": true,
            "portal_state": "已登录",
            "paused_reason": null,
            "submission_pending": false,
            "total_attempts": 0,
            "disconnect_attempts": 0,
            "last_recovery_seconds": null,
            "last_recovery_at": null
        }"#;
        std::fs::write(store.status_path(), legacy_json).unwrap();
        let loaded_legacy = store.load_status().unwrap().unwrap();
        assert!(loaded_legacy.schema_version.is_none());
        assert!(loaded_legacy.effective_config.is_none());

        let show1 = read_config_show(&store).unwrap();
        assert_eq!(show1.matches_running_snapshot, None);
        assert!(!show1.has_credentials);

        // 写入包含 effective_config 的新版快照，应识别一致
        let new_snap = StatusSnapshot {
            effective_config: Some(EffectiveConfigSummary::from_config(&cfg, false)),
            schema_version: Some(json_out::EXPERIMENTAL_SCHEMA_VERSION.into()),
            ..loaded_legacy
        };
        store.save_status(&new_snap).unwrap();
        assert_eq!(
            read_config_show(&store).unwrap().matches_running_snapshot,
            None
        );
        store
            .save_running_config(new_snap.updated_at, &cfg)
            .unwrap();
        let show2 = read_config_show(&store).unwrap();
        assert_eq!(show2.matches_running_snapshot, Some(true));
        let mut changed = cfg;
        changed.ignore_profiles = vec!["HotspotB".into()];
        store.save_config(&changed).unwrap();
        assert_eq!(
            read_config_show(&store).unwrap().matches_running_snapshot,
            Some(false)
        );

        let lock = store.lock_guard_state().unwrap();
        let other = store.clone();
        let reader = std::thread::spawn(move || read_config_show(&other).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!reader.is_finished());
        drop(lock);
        assert_eq!(reader.join().unwrap().ignore_profiles, ["HotspotB"]);

        let _ = std::fs::remove_dir_all(store.root());
    }
}
