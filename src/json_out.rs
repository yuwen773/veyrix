use std::fmt;
use std::io;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::interlock::MutexAcquireError;
use crate::store::Config;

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

#[derive(Debug, Clone)]
pub struct CliError {
    pub code: ErrorCode,
    pub message: String,
}

impl CliError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn into_anyhow(self) -> anyhow::Error {
        anyhow::Error::new(self)
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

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

impl<T: Serialize> JsonEnvelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            schema_version: EXPERIMENTAL_SCHEMA_VERSION.to_string(),
            stability: EXPERIMENTAL_STABILITY.to_string(),
            veyrix_version: env!("CARGO_PKG_VERSION").to_string(),
            generated_at: Utc::now(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }
}

impl JsonEnvelope<serde_json::Value> {
    pub fn err(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            schema_version: EXPERIMENTAL_SCHEMA_VERSION.to_string(),
            stability: EXPERIMENTAL_STABILITY.to_string(),
            veyrix_version: env!("CARGO_PKG_VERSION").to_string(),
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

impl EffectiveConfigSummary {
    pub fn from_config(cfg: &Config, has_credentials: bool) -> Self {
        Self {
            enabled: cfg.enabled,
            reclaim_other_profiles: cfg.reclaim_other_profiles,
            allow_active_disconnect: cfg.allow_active_disconnect,
            keep_awake_on_ac: cfg.keep_awake_on_ac,
            ignore_profiles_count: cfg.ignore_profiles.len(),
            has_credentials,
        }
    }
}

pub fn print_ok<T: Serialize>(data: T) -> anyhow::Result<()> {
    let envelope = JsonEnvelope::ok(data);
    println!("{}", serde_json::to_string_pretty(&envelope)?);
    Ok(())
}

pub fn classify_error(err: &anyhow::Error) -> JsonError {
    let code = err
        .downcast_ref::<CliError>()
        .map_or_else(|| classify_untyped_error(err), |cli_err| cli_err.code);
    let message = match code {
        ErrorCode::AccessDenied => "需要管理员权限执行此操作或访问受保护存储",
        ErrorCode::InvalidArgument => "命令参数无效，请查看 --help",
        ErrorCode::ConfigNotFound => "尚未配置，请先以管理员运行 veyrix setup",
        ErrorCode::ConfigInvalid => "配置无效，请检查配置参数或已保存的 Wi-Fi",
        ErrorCode::StorageSecurityError => "存储路径或权限未通过安全校验",
        ErrorCode::LockConflict => "操作受运行中任务或待恢复的安装事务阻止",
        ErrorCode::InternalError => "操作失败，可使用文本模式查看详细错误",
    };
    JsonError {
        code,
        message: message.to_string(),
    }
}

fn classify_untyped_error(err: &anyhow::Error) -> ErrorCode {
    for cause in err.chain() {
        let permission_denied = cause
            .downcast_ref::<io::Error>()
            .is_some_and(|err| err.kind() == io::ErrorKind::PermissionDenied);
        if permission_denied
            || matches!(
                cause.downcast_ref::<MutexAcquireError>(),
                Some(MutexAcquireError::AccessDenied(_))
            )
        {
            return ErrorCode::AccessDenied;
        }
    }

    let full = format!("{err:#}");
    if full.contains("拒绝访问") || full.contains("Access is denied") {
        ErrorCode::AccessDenied
    } else if full.contains("重解析点")
        || full.contains("重解析路径")
        || full.contains("符号链接")
        || full.contains("ACL")
        || full.contains("所有者")
        || full.contains("硬链接")
    {
        ErrorCode::StorageSecurityError
    } else if full.contains("互斥") || full.contains("占用") || full.contains("锁") {
        ErrorCode::LockConflict
    } else if full.contains("尚未配置") {
        ErrorCode::ConfigNotFound
    } else {
        ErrorCode::InternalError
    }
}

pub fn print_error(err: &anyhow::Error) {
    let json_err = classify_error(err);
    let envelope = JsonEnvelope::err(json_err.code, json_err.message);
    if let Ok(serialized) = serde_json::to_string_pretty(&envelope) {
        println!("{serialized}");
    } else {
        println!(
            r#"{{"schema_version":"0.2-experimental","stability":"experimental","ok":false,"error":{{"code":"INTERNAL_ERROR","message":"序列化错误信封失败"}}}}"#
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal::PORTAL_ORIGIN;

    #[test]
    fn json_envelope_marks_experimental_schema_and_version() {
        let env = JsonEnvelope::ok(serde_json::json!({"ping": true}));
        let val = serde_json::to_value(&env).unwrap();
        assert_eq!(val["schema_version"], EXPERIMENTAL_SCHEMA_VERSION);
        assert_eq!(val["stability"], EXPERIMENTAL_STABILITY);
        assert_eq!(val["veyrix_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(val["ok"], true);
        assert_eq!(val["data"]["ping"], true);
        assert!(val.get("error").is_none());
    }

    #[test]
    fn effective_config_summary_never_exposes_ssids_or_secrets() {
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "SecretCampusSSID".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec!["Alice-iPhone".into(), "BobHotspot".into()],
            allow_active_disconnect: false,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        let summary = EffectiveConfigSummary::from_config(&cfg, true);
        let serialized = serde_json::to_string(&summary).unwrap();
        assert!(!serialized.contains("SecretCampusSSID"));
        assert!(!serialized.contains("Alice-iPhone"));
        assert!(!serialized.contains("BobHotspot"));
        assert!(!serialized.contains("12345678-9abc-def0"));
        assert_eq!(summary.ignore_profiles_count, 2);
        assert!(!summary.allow_active_disconnect);
        assert!(summary.has_credentials);
    }

    #[test]
    fn json_errors_do_not_echo_paths_or_user_input() {
        let path = r"C:\Users\alice\private\diag.json";
        let output_error = anyhow::anyhow!("无法写入 {path}");
        let input_error =
            CliError::new(ErrorCode::ConfigInvalid, "无效输入 PrivateWiFi").into_anyhow();

        assert_eq!(classify_error(&output_error).code, ErrorCode::InternalError);
        assert!(!classify_error(&output_error).message.contains(path));
        assert_eq!(classify_error(&input_error).code, ErrorCode::ConfigInvalid);
        assert!(!classify_error(&input_error).message.contains("PrivateWiFi"));
    }

    #[test]
    fn classify_error_recognizes_cli_and_permission_errors() {
        let e1 = CliError::new(ErrorCode::InvalidArgument, "参数无效").into_anyhow();
        assert_eq!(classify_error(&e1).code, ErrorCode::InvalidArgument);

        let e2: anyhow::Error = io::Error::new(io::ErrorKind::PermissionDenied, "denied").into();
        let classified = classify_error(&e2);
        assert_eq!(classified.code, ErrorCode::AccessDenied);
        assert!(!classified.message.contains("C:\\"));
        let denied: anyhow::Error = crate::interlock::MutexAcquireError::AccessDenied(5).into();
        assert_eq!(classify_error(&denied).code, ErrorCode::AccessDenied);
    }
}
