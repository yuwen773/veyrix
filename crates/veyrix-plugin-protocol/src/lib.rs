//! Versioned request, response and frame types shared by Veyrix and official plugins.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::fmt;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_PAYLOAD_BYTES: usize = 192 * 1024;
pub const MAX_REQUEST_ID_BYTES: usize = 64;
pub const MAX_PLUGIN_ID_BYTES: usize = 64;
pub const MAX_COMMAND_BYTES: usize = 96;
pub const MAX_DEADLINE_AHEAD_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol: u16,
    pub request_id: String,
    pub plugin_id: String,
    pub command: String,
    pub deadline_unix_ms: u64,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub protocol: u16,
    pub request_id: String,
    pub plugin_id: String,
    #[serde(flatten)]
    pub result: ResponseResult,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", content = "body", rename_all = "snake_case")]
pub enum ResponseResult {
    Ok(Value),
    Err(RpcError),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidFrame,
    FrameTooLarge,
    UnsupportedVersion,
    InvalidRequest,
    PluginMismatch,
    DeadlineExceeded,
    UnknownCommand,
    PermissionDenied,
    Unavailable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    FrameTooShort,
    FrameTooLarge,
    InvalidLength,
    InvalidJson,
    InvalidRequest,
    PluginMismatch,
    DeadlineExceeded,
    DeadlineTooFar,
    UnsupportedVersion,
}

impl Request {
    pub fn validate(
        &self,
        expected_plugin_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), ProtocolError> {
        if self.protocol != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion);
        }
        if !valid_token(&self.request_id, MAX_REQUEST_ID_BYTES)
            || !valid_plugin_id(&self.plugin_id)
            || !valid_token(&self.command, MAX_COMMAND_BYTES)
        {
            return Err(ProtocolError::InvalidRequest);
        }
        if self.plugin_id != expected_plugin_id {
            return Err(ProtocolError::PluginMismatch);
        }
        if self.deadline_unix_ms <= now_unix_ms {
            return Err(ProtocolError::DeadlineExceeded);
        }
        if self.deadline_unix_ms.saturating_sub(now_unix_ms) > MAX_DEADLINE_AHEAD_MS {
            return Err(ProtocolError::DeadlineTooFar);
        }
        let payload =
            serde_json::to_vec(&self.payload).map_err(|_| ProtocolError::InvalidRequest)?;
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidRequest);
        }
        Ok(())
    }
}

impl Response {
    pub fn ok(request: &Request, value: Value) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            request_id: request.request_id.clone(),
            plugin_id: request.plugin_id.clone(),
            result: ResponseResult::Ok(value),
        }
    }

    pub fn error(request: &Request, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            request_id: request.request_id.clone(),
            plugin_id: request.plugin_id.clone(),
            result: ResponseResult::Err(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    let body = serde_json::to_vec(value).map_err(|_| ProtocolError::InvalidJson)?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let length = u32::try_from(body.len()).map_err(|_| ProtocolError::FrameTooLarge)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

pub fn decode_frame<T: DeserializeOwned>(bytes: &[u8]) -> Result<(T, usize), ProtocolError> {
    let header = bytes.get(..4).ok_or(ProtocolError::FrameTooShort)?;
    let length = u32::from_be_bytes(header.try_into().expect("four-byte header")) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let end = 4usize
        .checked_add(length)
        .ok_or(ProtocolError::InvalidLength)?;
    if bytes.len() < end {
        return Err(ProtocolError::FrameTooShort);
    }
    let value = serde_json::from_slice(&bytes[4..end]).map_err(|_| ProtocolError::InvalidJson)?;
    Ok((value, end))
}

pub fn valid_plugin_id(value: &str) -> bool {
    valid_token(value, MAX_PLUGIN_ID_BYTES)
        && value.contains('.')
        && value
            .split('.')
            .all(|segment| !segment.is_empty() && segment.as_bytes()[0].is_ascii_alphanumeric())
}

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::FrameTooShort => "frame is incomplete",
            Self::FrameTooLarge => "frame exceeds the protocol limit",
            Self::InvalidLength => "frame length is invalid",
            Self::InvalidJson => "frame body is not valid JSON",
            Self::InvalidRequest => "request violates protocol constraints",
            Self::PluginMismatch => "request targets a different plugin",
            Self::DeadlineExceeded => "request deadline has expired",
            Self::DeadlineTooFar => "request deadline exceeds the maximum lifetime",
            Self::UnsupportedVersion => "protocol version is unsupported",
        })
    }
}

impl std::error::Error for ProtocolError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> Request {
        Request {
            protocol: PROTOCOL_VERSION,
            request_id: "request-1".into(),
            plugin_id: "official.traffic-monitor".into(),
            command: "traffic.snapshot".into(),
            deadline_unix_ms: 2_000,
            payload: json!({"start": 1, "end": 2}),
        }
    }

    #[test]
    fn request_frame_round_trips_with_trailing_bytes() {
        let original = request();
        let mut frame = encode_frame(&original).unwrap();
        frame.extend_from_slice(b"next");

        let (decoded, consumed) = decode_frame::<Request>(&frame).unwrap();

        assert_eq!(decoded, original);
        assert_eq!(consumed, frame.len() - 4);
    }

    #[test]
    fn request_validation_rejects_wrong_plugin_and_version() {
        let mut value = request();
        value.plugin_id = "official.other-plugin".into();
        assert_eq!(
            value.validate("official.traffic-monitor", 1_000),
            Err(ProtocolError::PluginMismatch)
        );

        value = request();
        value.protocol = PROTOCOL_VERSION + 1;
        assert_eq!(
            value.validate("official.traffic-monitor", 1_000),
            Err(ProtocolError::UnsupportedVersion)
        );
    }

    #[test]
    fn request_validation_rejects_expired_deadline() {
        let mut value = request();
        value.deadline_unix_ms = 1_000;

        assert_eq!(
            value.validate("official.traffic-monitor", 1_000),
            Err(ProtocolError::DeadlineExceeded)
        );
    }

    #[test]
    fn request_validation_rejects_deadline_beyond_maximum_lifetime() {
        let mut value = request();
        value.deadline_unix_ms = 1_000 + MAX_DEADLINE_AHEAD_MS + 1;

        assert_eq!(
            value.validate("official.traffic-monitor", 1_000),
            Err(ProtocolError::DeadlineTooFar)
        );
    }

    #[test]
    fn request_validation_rejects_oversized_payload() {
        let mut value = request();
        value.payload = json!("x".repeat(MAX_PAYLOAD_BYTES));

        assert_eq!(
            value.validate("official.traffic-monitor", 1_000),
            Err(ProtocolError::InvalidRequest)
        );
    }

    #[test]
    fn frame_decoder_rejects_oversized_and_truncated_frames() {
        let oversized = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        assert_eq!(
            decode_frame::<Request>(&oversized),
            Err(ProtocolError::FrameTooLarge)
        );
        assert_eq!(
            decode_frame::<Request>(&[0, 0, 0, 4, b'{']),
            Err(ProtocolError::FrameTooShort)
        );
    }

    #[test]
    fn plugin_identifiers_are_stable_and_path_safe() {
        assert!(valid_plugin_id("official.traffic-monitor"));
        assert!(!valid_plugin_id("traffic-monitor"));
        assert!(!valid_plugin_id("official..traffic-monitor"));
        assert!(!valid_plugin_id("official.traffic-monitor/"));
        assert!(!valid_plugin_id("Official.traffic-monitor"));
    }

    #[test]
    fn error_response_preserves_request_identity() {
        let request = request();
        let response = Response::error(&request, ErrorCode::Unavailable, "worker stopped");

        assert_eq!(response.request_id, "request-1");
        assert_eq!(response.plugin_id, "official.traffic-monitor");
        assert!(matches!(
            response.result,
            ResponseResult::Err(RpcError {
                code: ErrorCode::Unavailable,
                ..
            })
        ));
    }
}
