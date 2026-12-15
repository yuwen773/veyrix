//! Desktop-facing contract shared by the CLI JSON envelope and the Tauri host.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const EXPERIMENTAL_SCHEMA_VERSION: &str = "0.2-experimental";
pub const EXPERIMENTAL_STABILITY: &str = "experimental";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    AccessDenied,
    InvalidArgument,
    ConfigNotFound,
    ConfigInvalid,
    StorageSecurityError,
    LockConflict,
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonEnvelope<T> {
    pub schema_version: String,
    pub stability: String,
    pub veyrix_version: String,
    pub generated_at: DateTime<Utc>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonError>,
}

impl<T> JsonEnvelope<T> {
    pub fn ok(data: T, veyrix_version: impl Into<String>) -> Self {
        Self {
            schema_version: EXPERIMENTAL_SCHEMA_VERSION.to_string(),
            stability: EXPERIMENTAL_STABILITY.to_string(),
            veyrix_version: veyrix_version.into(),
            generated_at: Utc::now(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(
        code: ErrorCode,
        message: impl Into<String>,
        veyrix_version: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: EXPERIMENTAL_SCHEMA_VERSION.to_string(),
            stability: EXPERIMENTAL_STABILITY.to_string(),
            veyrix_version: veyrix_version.into(),
            generated_at: Utc::now(),
            ok: false,
            data: None,
            error: Some(JsonError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectivityKind {
    /// 至少一条 HTTPS robots.txt 探针通过。
    Online,
    /// 全部探针栽在 DNS，且至少一个无域名公网 IP 探针有响应（纯 DNS / WFP 53 拦截）。
    DnsFailure,
    /// 全部探针栽在 DNS，且无域名公网 IP 探针也未获响应（连通性未知，无链路假死独立证据）。
    ConnectivityUnknown,
    /// 混合失败（部分探针 DNS 失败，部分非 DNS 失败）；结论不充分，不得主动断线。
    MixedFailure,
    /// DNS 已解析成功，但失败来自 TLS/HTTP 状态码/门户劫持/正文不匹配；不得直接视为物理链路假死。
    HttpOrTlsFailure,
    /// 全部探针均已越过 DNS 阶段，且全部表现为超时或 TCP 连接失败。
    TransportUnreachable,
}

impl ConnectivityKind {
    pub fn is_dns_unresolved(self) -> bool {
        matches!(
            self,
            Self::DnsFailure | Self::ConnectivityUnknown | Self::MixedFailure
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "外网在线",
            Self::DnsFailure => "DNS 解析故障（IP 链路可达）",
            Self::ConnectivityUnknown => "DNS 全部失败且连通性未知",
            Self::MixedFailure => "DNS/传输混合异常",
            Self::HttpOrTlsFailure => "HTTP/TLS 或门户拦截异常",
            Self::TransportUnreachable => "外网传输不可达",
        }
    }
}

/// 投影到公开只读 `status.json` 的非敏感生效配置摘要（绝不包含凭据、账号、SSID 或路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfigSummary {
    pub enabled: bool,
    pub reclaim_other_profiles: bool,
    pub allow_active_disconnect: bool,
    pub keep_awake_on_ac: bool,
    pub ignore_profiles_count: usize,
    pub has_credentials: bool,
}

/// 写给普通用户只读查看的运行状态快照（不含任何密码、Cookie 或凭据 URL）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub updated_at: DateTime<Utc>,
    pub state: String,
    pub detail: String,
    pub enabled: bool,
    pub wifi_profile: String,
    pub wifi_state: String,
    pub direct_online: bool,
    /// 探测失败的原因是纯 DNS 解析异常（而非链路/门户问题）。
    #[serde(default)]
    pub dns_failure: bool,
    /// 细粒度外网连通性分类（用于区分纯 DNS、连通性未知、混合异常与传输不可达）。
    #[serde(default)]
    pub connectivity: Option<ConnectivityKind>,
    pub portal_state: String,
    pub paused_reason: Option<String>,
    /// 暂停原因的稳定分类码（前端按码映射文案，不再对中文原因做关键词匹配）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_code: Option<String>,
    pub submission_pending: bool,
    pub total_attempts: u32,
    pub disconnect_attempts: u32,
    pub last_recovery_seconds: Option<f64>,
    pub last_recovery_at: Option<DateTime<Utc>>,
    /// 实验性状态快照 Schema 版本（向后兼容旧版 `status.json`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    /// 投影出的非敏感生效配置摘要（供普通用户只读查询，绝不含凭据/账号/SSID）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_config: Option<EffectiveConfigSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScmState {
    NotInstalled,
    Running,
    Stopped,
    Other,
}

impl ScmState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "未安装",
            Self::Running => "运行中",
            Self::Stopped => "已停止",
            Self::Other => "过渡状态",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiProfile {
    pub interface_id: String,
    pub interface_name: String,
    pub name: String,
    pub all_users: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WifiState {
    Unavailable,
    Disconnected,
    Associating,
    WaitingForAddress,
    Ready,
    OtherProfile(String),
}

impl WifiState {
    pub fn label(&self) -> String {
        match self {
            Self::Unavailable => "网卡未就绪".to_string(),
            Self::Disconnected => "未连接".to_string(),
            Self::Associating => "正在关联/认证".to_string(),
            Self::WaitingForAddress => "已关联，等待 DHCP/IPv4".to_string(),
            Self::Ready => "已连接".to_string(),
            Self::OtherProfile(name) => format!("已连接到其他配置（{name}）"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalState {
    Unknown,
    LoggedIn,
    NeedsLogin,
}

impl PortalState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::LoggedIn => "已登录",
            Self::NeedsLogin => "需要登录",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalDiagnosis {
    pub portal_state: PortalState,
    pub address_source: String,
    pub has_client_ipv4: bool,
    pub gateway_redirect_seen: bool,
    pub gateway_ready_for_login: bool,
    pub config_flags_ok: bool,
    pub summary: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeStatus {
    Passed,
    HijackSuspected,
    HttpStatus(u16),
    ContentMismatch,
    TlsError,
    Timeout,
    /// 域名解析失败。DNS 故障与物理链路假死必须严格分离，策略层据此免除主动断线。
    DnsError,
    TransportError,
    TcpUnreachable,
}

impl ProbeStatus {
    pub fn is_transport_unreachable(&self) -> bool {
        matches!(self, Self::TcpUnreachable)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnoseLink {
    pub source: String,
    pub profile_name: String,
    pub interface_id: String,
    pub state: WifiState,
    pub state_label: String,
    pub address: Option<String>,
    pub if_index: u32,
    pub dns_servers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnoseProbe {
    pub target: String,
    pub passed: bool,
    pub status: ProbeStatus,
    pub elapsed_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnoseInternet {
    pub online: bool,
    pub dns_failure: bool,
    pub dns_unresolved: bool,
    pub connectivity: ConnectivityKind,
    pub ip_liveness_reachable: Option<bool>,
    pub probes: Vec<DiagnoseProbe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnoseReply {
    pub target_found: bool,
    pub link: Option<DiagnoseLink>,
    pub internet: Option<DiagnoseInternet>,
    pub portal: Option<PortalDiagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogEventKind {
    #[default]
    Generic,
    State,
    Recovery,
    ConnectivityRecovery,
    PortalAuth,
    WifiAction,
    Pause,
    Diagnostic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LogTopic {
    Dns,
    Http,
    Portal,
    Wifi,
    Pause,
    Auth,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogEventFields {
    #[serde(default)]
    pub kind: LogEventKind,
    #[serde(default)]
    pub state: Option<String>,
    /// 状态稳定码（`online`/`paused`/`needs_login` 等），前端据此分组而非匹配中文文案。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_code: Option<String>,
    #[serde(default)]
    pub wifi: Option<String>,
    /// Wi-Fi 稳定码（`connected` 等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_code: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub topics: Vec<LogTopic>,
    #[serde(default)]
    pub recovered: bool,
    #[serde(default)]
    pub fault: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub date: String,
    pub time: String,
    pub timestamp_ms: i64,
    pub level: String,
    pub message: String,
    #[serde(flatten)]
    pub fields: LogEventFields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIssue {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
}

impl PluginIssue {
    pub fn code(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: None,
            plugin_id: None,
        }
    }

    pub fn with_detail(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: Some(detail.into()),
            plugin_id: None,
        }
    }

    pub fn for_plugin(
        plugin_id: impl Into<String>,
        code: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            code: code.into(),
            detail,
            plugin_id: Some(plugin_id.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyServiceJson {
    pub name: String,
    pub installed: bool,
    pub state: ScmState,
    pub auto_starts: bool,
    pub conflicts: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReply {
    pub service_name: String,
    pub service_state: ScmState,
    pub legacy_services: Vec<LegacyServiceJson>,
    pub snapshot: Option<StatusSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WifiListReply {
    pub profiles: Vec<WifiProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogsReply {
    pub requested_lines: usize,
    pub count: usize,
    pub entries: Vec<String>,
    pub events: Vec<LogEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reply_keeps_the_desktop_field_names() {
        let snapshot = StatusSnapshot {
            updated_at: Utc::now(),
            state: "校园网在线".into(),
            detail: "ok".into(),
            enabled: true,
            wifi_profile: "campus".into(),
            wifi_state: "已连接".into(),
            direct_online: true,
            dns_failure: false,
            connectivity: Some(ConnectivityKind::Online),
            portal_state: "已登录".into(),
            paused_reason: None,
            paused_code: None,
            submission_pending: false,
            total_attempts: 0,
            disconnect_attempts: 0,
            last_recovery_seconds: None,
            last_recovery_at: None,
            schema_version: Some(EXPERIMENTAL_SCHEMA_VERSION.into()),
            effective_config: Some(EffectiveConfigSummary {
                enabled: true,
                reclaim_other_profiles: true,
                allow_active_disconnect: false,
                keep_awake_on_ac: true,
                ignore_profiles_count: 0,
                has_credentials: true,
            }),
        };
        let reply = StatusReply {
            service_name: "Veyrix".into(),
            service_state: ScmState::Running,
            legacy_services: vec![LegacyServiceJson {
                name: "AutoNet".into(),
                installed: false,
                state: ScmState::NotInstalled,
                auto_starts: false,
                conflicts: false,
            }],
            snapshot: Some(snapshot),
        };
        let envelope = JsonEnvelope::ok(reply, "0.4.0");
        let value = serde_json::to_value(&envelope).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["veyrix_version"], "0.4.0");
        assert_eq!(value["data"]["service_state"], "Running");
        assert_eq!(value["data"]["snapshot"]["direct_online"], true);
        assert_eq!(value["data"]["snapshot"]["connectivity"], "Online");
        assert_eq!(
            value["data"]["snapshot"]["effective_config"]["has_credentials"],
            true
        );
    }

    #[test]
    fn diagnose_reply_keeps_the_desktop_field_names() {
        let reply = DiagnoseReply {
            target_found: true,
            link: None,
            internet: Some(DiagnoseInternet {
                online: false,
                dns_failure: true,
                dns_unresolved: true,
                connectivity: ConnectivityKind::DnsFailure,
                ip_liveness_reachable: Some(true),
                probes: vec![],
            }),
            portal: Some(PortalDiagnosis {
                portal_state: PortalState::NeedsLogin,
                address_source: "dhcp".into(),
                has_client_ipv4: true,
                gateway_redirect_seen: false,
                gateway_ready_for_login: true,
                config_flags_ok: true,
                summary: "需要登录".into(),
                elapsed_ms: 12,
            }),
            exported_path: None,
        };
        let value = serde_json::to_value(&reply).unwrap();
        // 前端历史上误读 `portal.state`，这里把正确字段名 `portal_state` 锁死。
        assert_eq!(value["portal"]["portal_state"], "NeedsLogin");
        assert_eq!(value["portal"]["summary"], "需要登录");
        assert_eq!(value["internet"]["connectivity"], "DnsFailure");
        assert!(value["portal"].get("state").is_none());
    }

    #[test]
    fn logs_reply_and_plugin_issue_keep_the_desktop_field_names() {
        let reply = LogsReply {
            requested_lines: 10,
            count: 1,
            entries: vec!["line".into()],
            events: vec![LogEntry {
                date: "2026-12-07".into(),
                time: "09:00:00".into(),
                timestamp_ms: 1,
                level: "INFO".into(),
                message: "状态=校园网在线".into(),
                fields: LogEventFields {
                    kind: LogEventKind::State,
                    state: Some("校园网在线".into()),
                    state_code: Some("online".into()),
                    wifi_code: Some("connected".into()),
                    ..Default::default()
                },
            }],
        };
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(value["count"], 1);
        assert_eq!(value["events"][0]["kind"], "state");
        assert_eq!(value["events"][0]["state_code"], "online");
        assert_eq!(value["events"][0]["wifi_code"], "connected");

        let issue = PluginIssue::for_plugin("official.x", "plugin_catalog_replay", None);
        let value = serde_json::to_value(&issue).unwrap();
        assert_eq!(value["code"], "plugin_catalog_replay");
        assert_eq!(value["pluginId"], "official.x");
        assert!(value.get("detail").is_none());
    }

    #[test]
    fn log_entry_deserializes_missing_flattened_fields_as_defaults() {
        // 新旧版本 events.jsonl 互读：缺字段的行不能整行被丢弃。
        let entry: LogEntry =
            serde_json::from_str(r#"{"date":"2026-12-07","time":"09:00:00","timestamp_ms":1,"level":"INFO","message":"m"}"#)
                .unwrap();
        assert_eq!(entry.fields.kind, LogEventKind::Generic);
        assert!(entry.fields.topics.is_empty());
        assert!(!entry.fields.fault);
    }
}
