use serde::{Deserialize, Serialize};

pub const RECONNECT_VERSION: u16 = 1;
pub const RECONNECT_PIPE: &str = r"\\.\pipe\Veyrix.Reconnect.v1";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceReconnectRequest {
    pub version: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceReconnectResult {
    Issued,
    Refused,
    Busy,
    TimedOut,
    Unavailable,
    InvalidRequest,
}
