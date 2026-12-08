use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const ELEVATED_VERSION: u16 = 1;
pub const MAX_ELEVATED_REQUEST_BYTES: usize = 16 * 1024;
pub const ELEVATED_PIPE_PREFIX: &str = r"\\.\pipe\Veyrix.Elevated.v1.";

pub const BOOTSTRAP_WORKER_ROOT: &str = r"C:\ProgramData";
pub const BOOTSTRAP_EXE: &str = "veyrix-bootstrap.exe";

pub fn worker_directory(id: &str) -> std::path::PathBuf {
    std::path::Path::new(BOOTSTRAP_WORKER_ROOT).join(format!("VeyrixBroker-{id}"))
}

pub fn parse_elevation_id(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    u128::from_str_radix(text, 16).ok().map(u128::to_be_bytes)
}

#[derive(Clone, Copy)]
pub struct ElevatedHeader {
    pub payload_len: usize,
}

impl ElevatedHeader {
    pub const SIZE: usize = 26;

    pub fn encode(nonce: [u8; 16], payload_len: usize) -> Option<[u8; Self::SIZE]> {
        if !(1..=MAX_ELEVATED_REQUEST_BYTES).contains(&payload_len) {
            return None;
        }
        let mut bytes = [0u8; Self::SIZE];
        bytes[..4].copy_from_slice(b"VYRX");
        bytes[4..6].copy_from_slice(&ELEVATED_VERSION.to_le_bytes());
        bytes[6..22].copy_from_slice(&nonce);
        bytes[22..].copy_from_slice(&(payload_len as u32).to_le_bytes());
        Some(bytes)
    }

    pub fn decode(bytes: [u8; Self::SIZE], nonce: [u8; 16]) -> Option<Self> {
        if &bytes[..4] != b"VYRX"
            || bytes[4..6] != ELEVATED_VERSION.to_le_bytes()
            || bytes[6..22] != nonce
        {
            return None;
        }
        let payload_len = u32::from_le_bytes(bytes[22..].try_into().ok()?) as usize;
        (1..=MAX_ELEVATED_REQUEST_BYTES)
            .contains(&payload_len)
            .then_some(Self { payload_len })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ElevatedRequest {
    EnableGuard {
        target: WifiTarget,
        credentials: Option<CredentialInput>,
    },
    UpdateCredentials {
        credentials: CredentialInput,
        unblock_after_save: bool,
    },
    UpdateSettings {
        settings: SettingsPatch,
    },
    Unblock {},
    SetEnabled {
        enabled: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialInput {
    pub username: Zeroizing<String>,
    pub password: Zeroizing<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WifiTarget {
    pub interface_id: String,
    pub profile_name: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    pub target: Option<WifiTarget>,
    pub reclaim_other_profiles: Option<bool>,
    pub ignore_profiles: Option<Vec<String>>,
    #[serde(default)]
    pub add_ignored_profiles: Vec<String>,
    #[serde(default)]
    pub remove_ignored_profiles: Vec<String>,
    pub keep_awake_on_ac: Option<bool>,
    pub allow_active_disconnect: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ElevatedReply {
    Progress { phase: ElevatedPhase },
    Result { code: ElevatedResultCode },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevatedPhase {
    SavingConfiguration,
    InstallingService,
    CheckingService,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevatedResultCode {
    Applied,
    AuthorizationCancelled,
    ComponentVerificationFailed,
    WifiChanged,
    LegacyConflict,
    ConfigurationSaveFailed,
    SavedButUnblockFailed,
    SavedButServiceUnavailable,
    NeedsAdministratorReview,
    Busy,
    InvalidRequest,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevated_operations_reject_unlisted_operations_and_fields() {
        let request = r#"{"type":"set_enabled","enabled":false}"#;
        assert!(matches!(
            serde_json::from_str(request).unwrap(),
            ElevatedRequest::SetEnabled { enabled: false }
        ));

        for input in [
            r#"{"type":"reconnect"}"#,
            r#"{"type":"unblock","command":"invalid"}"#,
            r#"{"type":"update_settings","settings":{"portal_origin":"invalid"}}"#,
            r#"{"type":"enable_guard","path":"invalid"}"#,
        ] {
            assert!(
                serde_json::from_str::<ElevatedRequest>(input).is_err(),
                "{input}"
            );
        }
    }

    #[test]
    fn elevated_frame_rejects_wrong_nonce_version_and_oversized_request() {
        let nonce = [0x2a; 16];
        let mut frame = ElevatedHeader::encode(nonce, 128).unwrap();
        assert_eq!(
            ElevatedHeader::decode(frame, nonce).unwrap().payload_len,
            128
        );
        assert!(ElevatedHeader::decode(frame, [0x2b; 16]).is_none());
        frame[4] = 0;
        assert!(ElevatedHeader::decode(frame, nonce).is_none());
        assert!(ElevatedHeader::encode(nonce, MAX_ELEVATED_REQUEST_BYTES + 1).is_none());
        assert!(ElevatedHeader::encode(nonce, 0).is_none());
    }
}
