use std::io::{self, BufRead, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
};
use zeroize::Zeroize;

use crate::interlock::{self, GuardianLease, InstallLease, ReconnectLeaseOutcome};
use crate::net::DirectHttpClient;
#[cfg(test)]
use crate::policy::PersistedGuardState;
use crate::portal::{self, Credentials, PORTAL_ORIGIN};
use crate::probe::{self, ConnectivityKind};
use crate::scm::{self, ScmState};
use crate::service::{self, SERVICE_NAME};
use crate::store::{Config, GuardMigrationOutcome, LEGACY_AUTONETGUARD_DATA_DIR, Store};
use crate::wifi::{self, WifiActionResult, WifiState};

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

#[derive(Subcommand, Debug)]
pub enum Command {
    /// 交互式配置主校园 Wi-Fi、自动拉回策略与加密凭据（需管理员权限；不清除已有认证暂停）
    Setup,
    /// 查看当前运行状态、服务状态、连通性分类与上次恢复耗时
    Status,
    /// 只读完整诊断：Wi-Fi、绑定网卡直连外网、Dr.COM 门户状态（不改动网络，不发密码）
    Diagnose {
        /// 可选指定 Wi-Fi 配置名（未配置时自动检测当前已连 Wi-Fi）
        #[arg(long)]
        profile: Option<String>,
    },
    /// 列出本机所有已保存的 Wi-Fi 配置
    Wifi,
    /// 查看最近日志
    Logs {
        /// 显示行数（默认 50）
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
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
}

pub fn dispatch(cli: Cli) -> Result<()> {
    let store = Store::default_location();
    match cli.command {
        Command::Setup => cmd_setup(&store),
        Command::Status => cmd_status(&store),
        Command::Diagnose { profile } => cmd_diagnose(&store, profile.as_deref()),
        Command::Wifi => cmd_wifi(),
        Command::Logs { lines } => cmd_logs(&store, lines),
        Command::Pause => cmd_set_enabled(&store, false),
        Command::Resume => cmd_set_enabled(&store, true),
        Command::Unblock => cmd_unblock(&store),
        Command::Reconnect => cmd_reconnect(&store),
        Command::MigrateState { to_legacy } => cmd_migrate_state(&store, to_legacy),
        Command::Install { allow_coexist } => scm::install_service(&store, allow_coexist),
        Command::Uninstall { purge } => scm::uninstall_service(&store, purge),
        Command::Run => service::run_foreground(store),
        Command::Service => service::run_windows_service(),
    }
}

fn cmd_wifi() -> Result<()> {
    let profiles = wifi::list_profiles()?;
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
        if store.install_journal_path().try_exists()? {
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

fn cmd_status(store: &Store) -> Result<()> {
    let svc_state = scm::query_service_state(SERVICE_NAME);
    let legacy_statuses = scm::all_legacy_statuses();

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

    match store.load_status()? {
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

fn cmd_diagnose(store: &Store, override_profile: Option<&str>) -> Result<()> {
    println!("=== Veyrix 只读诊断（不修改 Wi-Fi、不加载或提交凭据）===");

    let (iface_id, profile_name, origin, source) =
        match resolve_diagnose_target(store, override_profile)? {
            Some(t) => t,
            None => {
                println!("未检测到已配置的校园 Wi-Fi，且当前未连接任何 Wi-Fi。");
                println!(
                    "可先连接校园 Wi-Fi，或使用 `veyrix diagnose --profile <名称>` 指定配置。"
                );
                return Ok(());
            }
        };

    println!("[1/3] Wi-Fi 链路检查（来源：{source}）");
    println!("  目标配置：{profile_name}");
    println!("  网卡 GUID：{iface_id}");

    let link = wifi::read_link(&iface_id, &profile_name)?;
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

    if link.state != WifiState::Ready {
        println!("\n结论：Wi-Fi 链路未就绪，跳过外网与门户探测。");
        return Ok(());
    }

    let http = DirectHttpClient::from_link(&link).context("初始化绑定网卡客户端失败")?;

    println!("\n[2/3] 绑定网卡直连外网探测（绕过系统代理/TUN）");
    let net_check = probe::check_internet(&http);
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
        if net_check.connectivity == ConnectivityKind::ConnectivityUnknown {
            "[不触发主动断线]"
        } else {
            ""
        }
    );

    println!("\n[3/3] CSUST Dr.COM 门户只读诊断（{origin}）");
    let diag = portal::diagnose_portal(&http, &origin);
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

    Ok(())
}

fn resolve_diagnose_target(
    store: &Store,
    override_profile: Option<&str>,
) -> Result<Option<(String, String, String, &'static str)>> {
    if let Some(name) = override_profile {
        let profiles = wifi::list_profiles()?;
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
    if let Ok(Some(cfg)) = store.load_config() {
        return Ok(Some((
            cfg.interface_id,
            cfg.wifi_profile,
            cfg.portal_origin,
            "已保存配置",
        )));
    }
    let profiles = wifi::list_profiles()?;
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

fn cmd_logs(store: &Store, lines: usize) -> Result<()> {
    let entries = store.read_recent_logs(lines)?;
    if entries.is_empty() {
        println!("暂无日志（目录：{}）。", store.logs_dir().display());
        return Ok(());
    }
    for line in entries {
        println!("{line}");
    }
    Ok(())
}

fn cmd_set_enabled(store: &Store, enabled: bool) -> Result<()> {
    let _maintenance = InstallLease::acquire()?;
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
    let _state = store.wait_for_guard_state_lock()?;
    let mut gs = store
        .load_guard_state()
        .context("请先核对并修复守卫状态文件")?;
    if gs.paused_reason.is_none() && !gs.submission_pending && gs.submission_attempts == 0 {
        println!("当前没有认证暂停、待决提交或已使用的提交额度。");
        return Ok(());
    }
    gs.unblock_generation = gs
        .unblock_generation
        .checked_add(1)
        .context("解除代际溢出")?;
    gs.paused_reason = None;
    gs.submission_pending = false;
    gs.submission_in_flight = false;
    gs.submission_attempts = 0;
    gs.auth_not_before_ms = None;
    store.save_guard_state(&gs)?;
    store.append_log("INFO", "用户已通过 CLI 解除认证暂停。");
    println!("已解除认证暂停，后台服务将在下一轮检测中重新评估。");
    Ok(())
}

fn cmd_reconnect(store: &Store) -> Result<()> {
    let _admission = InstallLease::acquire()?;
    if store.install_journal_path().try_exists()? {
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
}
