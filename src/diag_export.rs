use std::fs;
use std::path::{Component, Path, Prefix};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::json_out::{EXPERIMENTAL_SCHEMA_VERSION, EXPERIMENTAL_STABILITY};
use crate::portal::{PortalDiagnosis, PortalState};
use crate::probe::{ConnectivityKind, InternetCheck, ProbeStatus};
use crate::scm::{LegacyServiceStatus, ScmState};
use crate::store::{StatusSnapshot, atomic_write, pin_directory};
use crate::wifi::{WifiLink, WifiState};

/// 严格结构化白名单诊断导出包（v0.2 实验性）。
///
/// 隐私红线：
/// - 绝不包含任何原始日志文件（`logs\*.log`）或自由文本报错堆栈；
/// - 绝不包含任何凭据、账号、密码、Cookie、客户端 IPv4、MAC、DNS IP、主机名、Windows 用户路径或 Wi-Fi SSID。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SanitizedDiagnosticBundle {
    pub schema_version: String,
    pub stability: String,
    pub veyrix_version: String,
    pub generated_at: DateTime<Utc>,
    pub os_build: OsBuildSummary,
    pub service: ServiceExportSummary,
    pub status: Option<StatusExportSummary>,
    pub wifi: WifiExportSummary,
    pub internet: Option<InternetExportSummary>,
    pub portal: Option<PortalExportSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsBuildSummary {
    pub platform: String,
    pub arch: String,
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceExportSummary {
    pub veyrix_state: ScmState,
    pub legacy_conflict_detected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeStateCode {
    Online,
    PausedByUser,
    SafetyPaused,
    SubmissionPending,
    DnsFailure,
    ConnectivityUnknown,
    MixedFailure,
    HttpOrTlsFailure,
    Recovering,
    WaitingConfig,
    ConfigError,
    ProbeError,
    LegacyConflict,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PausedCategory {
    CredentialsRejected,
    BindingRejected,
    NeedsInteraction,
    UnsupportedProtocol,
    LegacyMigrationBlocked,
    StateIntegrityBlocked,
    PersistenceFailure,
    OtherSafetyPause,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusExportSummary {
    pub state: RuntimeStateCode,
    pub enabled: bool,
    pub wifi_state: WifiLinkStateCode,
    pub direct_online: bool,
    pub connectivity: Option<ConnectivityKind>,
    pub portal_state: PortalState,
    pub is_safety_paused: bool,
    pub paused_category: Option<PausedCategory>,
    pub submission_pending: bool,
    pub total_attempts: u32,
    pub disconnect_attempts: u32,
    pub last_recovery_seconds: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WifiLinkStateCode {
    NotConfigured,
    Unavailable,
    Disconnected,
    Associating,
    WaitingForAddress,
    Ready,
    OtherProfile,
    ReadFailed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WifiExportSummary {
    pub profile_configured: bool,
    pub link_state: WifiLinkStateCode,
    pub has_ipv4: bool,
    pub dns_server_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeExportItem {
    pub target: String,
    pub passed: bool,
    pub status: ProbeStatus,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternetExportSummary {
    pub online: bool,
    pub connectivity: ConnectivityKind,
    pub ip_liveness_reachable: Option<bool>,
    pub probes: Vec<ProbeExportItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PortalDiagnosisCode {
    PortalLoggedInOk,
    PortalNeedsLoginReady,
    PortalNeedsLoginMissingGateway,
    PortalConfigFlagsInvalid,
    PortalMissingClientIpv4,
    PortalUnknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalExportSummary {
    pub portal_state: PortalState,
    pub has_client_ipv4: bool,
    pub gateway_redirect_seen: bool,
    pub gateway_ready_for_login: bool,
    pub config_flags_ok: bool,
    pub elapsed_ms: u64,
    pub diagnosis_code: PortalDiagnosisCode,
}

#[repr(C)]
struct RtlOsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(lp_version_information: *mut RtlOsVersionInfoW) -> i32;
}

pub fn query_os_build() -> OsBuildSummary {
    let mut info = RtlOsVersionInfoW {
        dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0; 128],
    };
    let status = unsafe { RtlGetVersion(&mut info) };
    if status == 0 {
        OsBuildSummary {
            platform: "windows".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            major: info.dw_major_version,
            minor: info.dw_minor_version,
            build: info.dw_build_number,
        }
    } else {
        OsBuildSummary {
            platform: "windows".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            major: 0,
            minor: 0,
            build: 0,
        }
    }
}

pub fn build_bundle(
    veyrix_state: ScmState,
    legacy_statuses: &[LegacyServiceStatus],
    snapshot: Option<&StatusSnapshot>,
    profile_configured: bool,
    wifi_link: Option<&WifiLink>,
    internet: Option<&InternetCheck>,
    portal: Option<&PortalDiagnosis>,
) -> SanitizedDiagnosticBundle {
    let service = ServiceExportSummary {
        veyrix_state,
        legacy_conflict_detected: legacy_statuses.iter().any(LegacyServiceStatus::conflicts),
    };

    let status = snapshot.map(sanitize_status_snapshot);

    let wifi = match wifi_link {
        Some(link) => WifiExportSummary {
            profile_configured,
            link_state: map_wifi_state(&link.state),
            has_ipv4: link.address.is_some(),
            dns_server_count: link.dns_servers.len(),
        },
        None => WifiExportSummary {
            profile_configured,
            link_state: if profile_configured {
                WifiLinkStateCode::Unavailable
            } else {
                WifiLinkStateCode::NotConfigured
            },
            has_ipv4: false,
            dns_server_count: 0,
        },
    };

    let internet_export = internet.map(|net| InternetExportSummary {
        online: net.online,
        connectivity: net.connectivity,
        ip_liveness_reachable: net.ip_liveness_reachable,
        probes: net
            .probes
            .iter()
            .map(|p| ProbeExportItem {
                target: sanitize_probe_target(&p.target),
                passed: p.passed,
                status: p.status.clone(),
                elapsed_ms: p.elapsed_ms,
            })
            .collect(),
    });

    let portal_export = portal.map(|diag| PortalExportSummary {
        portal_state: diag.portal_state,
        has_client_ipv4: diag.has_client_ipv4,
        gateway_redirect_seen: diag.gateway_redirect_seen,
        gateway_ready_for_login: diag.gateway_ready_for_login,
        config_flags_ok: diag.config_flags_ok,
        elapsed_ms: diag.elapsed_ms,
        diagnosis_code: map_portal_diagnosis_code(diag),
    });

    SanitizedDiagnosticBundle {
        schema_version: EXPERIMENTAL_SCHEMA_VERSION.to_string(),
        stability: EXPERIMENTAL_STABILITY.to_string(),
        veyrix_version: env!("CARGO_PKG_VERSION").to_string(),
        generated_at: Utc::now(),
        os_build: query_os_build(),
        service,
        status,
        wifi,
        internet: internet_export,
        portal: portal_export,
    }
}

pub fn write_bundle(path: &Path, bundle: &SanitizedDiagnosticBundle) -> Result<()> {
    let path = std::path::absolute(path)?;
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)
                | Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    ) || path.components().any(|part| {
        matches!(part, Component::ParentDir)
            || matches!(part, Component::Normal(name) if name.to_string_lossy().contains(':'))
    }) {
        bail!("诊断导出需要普通文件路径");
    }
    let parent = path.parent().context("诊断导出路径缺少父目录")?;
    let mut pins = Vec::new();
    for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if matches!(dir.components().next_back(), Some(Component::Prefix(_))) {
            continue;
        }
        if !dir.is_dir() {
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("创建诊断导出目录失败：{}", dir.display()));
                }
            }
        }
        pins.push(pin_directory(dir)?);
    }
    let json = serde_json::to_string_pretty(bundle).context("序列化脱敏诊断包失败")?;
    atomic_write(&path, format!("{json}\n").as_bytes())
        .with_context(|| format!("写入脱敏诊断包失败：{}", path.display()))
}

fn sanitize_status_snapshot(snap: &StatusSnapshot) -> StatusExportSummary {
    StatusExportSummary {
        state: map_runtime_state(&snap.state),
        enabled: snap.enabled,
        wifi_state: map_wifi_state_label(&snap.wifi_state),
        direct_online: snap.direct_online,
        connectivity: snap.connectivity,
        portal_state: map_portal_state_label(&snap.portal_state),
        is_safety_paused: snap.paused_reason.is_some(),
        paused_category: snap.paused_reason.as_deref().map(map_paused_category),
        submission_pending: snap.submission_pending,
        total_attempts: snap.total_attempts,
        disconnect_attempts: snap.disconnect_attempts,
        last_recovery_seconds: snap.last_recovery_seconds,
    }
}

fn map_runtime_state(label: &str) -> RuntimeStateCode {
    match label {
        "校园网在线" => RuntimeStateCode::Online,
        "已暂停恢复" => RuntimeStateCode::PausedByUser,
        "认证已暂停" => RuntimeStateCode::SafetyPaused,
        "提交结果待复检" => RuntimeStateCode::SubmissionPending,
        "DNS 解析异常" => RuntimeStateCode::DnsFailure,
        "连通性未知(DNS)" => RuntimeStateCode::ConnectivityUnknown,
        "DNS/传输混合异常" => RuntimeStateCode::MixedFailure,
        "HTTP/TLS 异常" => RuntimeStateCode::HttpOrTlsFailure,
        "正在自愈" => RuntimeStateCode::Recovering,
        "等待配置" => RuntimeStateCode::WaitingConfig,
        "配置异常" => RuntimeStateCode::ConfigError,
        "检测异常" => RuntimeStateCode::ProbeError,
        "旧服务冲突" => RuntimeStateCode::LegacyConflict,
        _ => RuntimeStateCode::Unknown,
    }
}

fn map_wifi_state(state: &WifiState) -> WifiLinkStateCode {
    match state {
        WifiState::Unavailable => WifiLinkStateCode::Unavailable,
        WifiState::Disconnected => WifiLinkStateCode::Disconnected,
        WifiState::Associating => WifiLinkStateCode::Associating,
        WifiState::WaitingForAddress => WifiLinkStateCode::WaitingForAddress,
        WifiState::Ready => WifiLinkStateCode::Ready,
        WifiState::OtherProfile(_) => WifiLinkStateCode::OtherProfile,
    }
}

fn map_wifi_state_label(label: &str) -> WifiLinkStateCode {
    if label == "已连接" {
        WifiLinkStateCode::Ready
    } else if label == "未连接" {
        WifiLinkStateCode::Disconnected
    } else if label == "网卡未就绪" {
        WifiLinkStateCode::Unavailable
    } else if label == "正在关联/认证" {
        WifiLinkStateCode::Associating
    } else if label.starts_with("已关联") {
        WifiLinkStateCode::WaitingForAddress
    } else if label.starts_with("已连接到其他配置") {
        WifiLinkStateCode::OtherProfile
    } else if label == "未配置" {
        WifiLinkStateCode::NotConfigured
    } else if label == "读取失败" {
        WifiLinkStateCode::ReadFailed
    } else {
        WifiLinkStateCode::Unknown
    }
}

fn map_portal_state_label(label: &str) -> PortalState {
    match label {
        "已登录" => PortalState::LoggedIn,
        "需要登录" => PortalState::NeedsLogin,
        _ => PortalState::Unknown,
    }
}

fn map_paused_category(reason: &str) -> PausedCategory {
    if reason.starts_with("凭据发送前写入守卫状态失败") || reason.starts_with("写入守卫状态失败")
    {
        PausedCategory::PersistenceFailure
    } else if reason.contains("凭据") || reason.contains("密码") || reason.contains("账号") {
        PausedCategory::CredentialsRejected
    } else if reason.contains("VLAN") || reason.contains("MAC") || reason.contains("绑定") {
        PausedCategory::BindingRejected
    } else if reason.contains("人工验证") || reason.contains("验证码") {
        PausedCategory::NeedsInteraction
    } else if reason.contains("协议") || reason.contains("TLS") {
        PausedCategory::UnsupportedProtocol
    } else if reason.contains("旧版") || reason.contains("回退") {
        PausedCategory::LegacyMigrationBlocked
    } else if reason.contains("损坏") || reason.contains("缺失") || reason.contains("不可读")
    {
        PausedCategory::StateIntegrityBlocked
    } else if reason.contains("写入") || reason.contains("持久化") {
        PausedCategory::PersistenceFailure
    } else {
        PausedCategory::OtherSafetyPause
    }
}

fn map_portal_diagnosis_code(diag: &PortalDiagnosis) -> PortalDiagnosisCode {
    if diag.portal_state == PortalState::Unknown {
        return PortalDiagnosisCode::PortalUnknown;
    }
    if !diag.has_client_ipv4 {
        return PortalDiagnosisCode::PortalMissingClientIpv4;
    }
    if !diag.config_flags_ok {
        return PortalDiagnosisCode::PortalConfigFlagsInvalid;
    }
    if diag.portal_state == PortalState::LoggedIn {
        PortalDiagnosisCode::PortalLoggedInOk
    } else if diag.gateway_ready_for_login {
        PortalDiagnosisCode::PortalNeedsLoginReady
    } else {
        PortalDiagnosisCode::PortalNeedsLoginMissingGateway
    }
}

fn sanitize_probe_target(target: &str) -> String {
    match target {
        "BaiduRobots" | "MicrosoftRobots" => target.to_string(),
        _ => "OtherTarget".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_submission_persistence_failure_takes_precedence() {
        assert!(matches!(
            map_paused_category("凭据发送前写入守卫状态失败，已安全暂停并中止发包"),
            PausedCategory::PersistenceFailure
        ));
    }
    use crate::probe::ProbeResult;
    use std::net::Ipv4Addr;

    #[test]
    fn diagnostic_export_strict_allowlist_strips_all_sensitive_fields() {
        let snap = StatusSnapshot {
            updated_at: Utc::now(),
            state: "认证已暂停".into(),
            detail: "密码错误 user=2023123456 pass=TopSecretPwd! C:\\Users\\alice\\AppData".into(),
            enabled: true,
            wifi_profile: "MySecretCampusSSID".into(),
            wifi_state: "已连接到其他配置（Alice-iPhone-Hotspot）".into(),
            direct_online: false,
            dns_failure: false,
            connectivity: Some(ConnectivityKind::HttpOrTlsFailure),
            portal_state: "需要登录".into(),
            paused_reason: Some("凭据被拒绝：upstream echo TopSecretPwd! 2023123456".into()),
            paused_code: Some("credentials_rejected".into()),
            submission_pending: false,
            total_attempts: 2,
            disconnect_attempts: 1,
            last_recovery_seconds: Some(3.5),
            last_recovery_at: Some(Utc::now()),
            schema_version: Some(EXPERIMENTAL_SCHEMA_VERSION.into()),
            effective_config: None,
        };

        let link = WifiLink {
            state: WifiState::OtherProfile("Alice-iPhone-Hotspot".into()),
            address: Some(Ipv4Addr::new(10, 42, 88, 99)),
            if_index: 17,
            dns_servers: vec![Ipv4Addr::new(202, 197, 120, 1), Ipv4Addr::new(10, 0, 0, 53)],
        };

        let internet = InternetCheck {
            online: false,
            dns_failure: false,
            dns_unresolved: false,
            connectivity: ConnectivityKind::HttpOrTlsFailure,
            ip_liveness_reachable: Some(true),
            probes: vec![ProbeResult {
                target: "BaiduRobots".into(),
                passed: false,
                status: ProbeStatus::HijackSuspected,
                stage: crate::net::HttpStage::Http,
                elapsed_ms: 55,
                detail: "302 -> http://10.42.88.99/login?mac=AA:BB:CC:DD:EE:FF&user=2023123456"
                    .into(),
            }],
        };

        let portal = PortalDiagnosis {
            portal_state: PortalState::NeedsLogin,
            address_source: "GatewayRedirect(10.42.88.99)".into(),
            has_client_ipv4: true,
            gateway_redirect_seen: true,
            gateway_ready_for_login: true,
            config_flags_ok: true,
            summary: "自由错误文本含 C:\\Users\\alice\\secret 与 AA:BB:CC:DD:EE:FF".into(),
            elapsed_ms: 41,
        };

        let bundle = build_bundle(
            ScmState::Running,
            &[],
            Some(&snap),
            true,
            Some(&link),
            Some(&internet),
            Some(&portal),
        );

        let json = serde_json::to_string_pretty(&bundle).unwrap();

        let forbidden = [
            "TopSecretPwd!",
            "2023123456",
            "MySecretCampusSSID",
            "Alice-iPhone-Hotspot",
            "10.42.88.99",
            "202.197.120.1",
            "10.0.0.53",
            "AA:BB:CC:DD:EE:FF",
            "C:\\Users\\alice",
            "upstream echo",
            "自由错误文本",
        ];
        for needle in forbidden {
            assert!(
                !json.contains(needle),
                "脱敏诊断包绝不能包含敏感片段 `{needle}`，实际输出：\n{json}"
            );
        }

        assert_eq!(bundle.schema_version, EXPERIMENTAL_SCHEMA_VERSION);
        assert_eq!(bundle.stability, EXPERIMENTAL_STABILITY);
        assert_eq!(bundle.wifi.link_state, WifiLinkStateCode::OtherProfile);
        assert_eq!(bundle.wifi.dns_server_count, 2);
        assert!(bundle.wifi.has_ipv4);
        assert_eq!(
            bundle.status.as_ref().unwrap().paused_category,
            Some(PausedCategory::CredentialsRejected)
        );
        assert_eq!(
            bundle.portal.as_ref().unwrap().diagnosis_code,
            PortalDiagnosisCode::PortalNeedsLoginReady
        );
    }
}
