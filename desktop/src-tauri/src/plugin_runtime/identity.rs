use std::fmt;

use super::PLUGIN_WEBVIEW_PREFIX;

pub const MAX_PLUGIN_ID_BYTES: usize = 64;
pub const NONCE_BYTES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PluginId(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginIdError {
    EmptyOrTooLong,
    InvalidCharacter,
    InvalidSegment,
    MissingNamespace,
}

impl PluginId {
    pub fn parse(value: &str) -> Result<Self, PluginIdError> {
        if value.is_empty() || value.len() > MAX_PLUGIN_ID_BYTES {
            return Err(PluginIdError::EmptyOrTooLong);
        }
        if !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        }) {
            return Err(PluginIdError::InvalidCharacter);
        }
        if !value.contains('.') {
            return Err(PluginIdError::MissingNamespace);
        }
        if value.split('.').any(|segment| {
            segment.is_empty()
                || !segment
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !segment
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
        }) {
            return Err(PluginIdError::InvalidSegment);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn webview_label(&self) -> WebviewLabel {
        // Tauri WebView labels reject dots. The plugin ID grammar also rejects
        // colons, so this mapping is reversible without collisions.
        WebviewLabel(format!(
            "{PLUGIN_WEBVIEW_PREFIX}{}",
            self.0.replace('.', ":")
        ))
    }
}

impl fmt::Display for PluginId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebviewLabel(String);

impl WebviewLabel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WebviewLabel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

pub fn is_plugin_webview_label(label: &str) -> bool {
    label
        .strip_prefix(PLUGIN_WEBVIEW_PREFIX)
        .is_some_and(|id| PluginId::parse(&id.replace(':', ".")).is_ok())
}

#[derive(Clone, PartialEq, Eq)]
pub struct LeaseToken([u8; NONCE_BYTES]);

impl LeaseToken {
    pub(crate) fn from_bytes(bytes: [u8; NONCE_BYTES]) -> Self {
        Self(bytes)
    }

    pub fn try_parse(value: &str) -> Option<Self> {
        decode_hex(value).map(Self)
    }

    pub fn as_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub(crate) fn constant_time_eq(&self, other: &Self) -> bool {
        let mut difference = 0u8;
        for (left, right) in self.0.iter().zip(other.0.iter()) {
            difference |= left ^ right;
        }
        difference == 0
    }
}

impl fmt::Debug for LeaseToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LeaseToken([REDACTED])")
    }
}

impl fmt::Display for LeaseToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_hex())
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn decode_hex(value: &str) -> Option<[u8; NONCE_BYTES]> {
    if value.len() != NONCE_BYTES * 2 || !value.is_ascii() {
        return None;
    }
    let mut output = [0u8; NONCE_BYTES];
    for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        output[index] = (decode_nibble(pair[0])? << 4) | decode_nibble(pair[1])?;
    }
    Some(output)
}

fn decode_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_ids_are_canonical_and_path_safe() {
        let id = PluginId::parse("official.traffic-monitor").unwrap();
        assert_eq!(id.as_str(), "official.traffic-monitor");
        assert_eq!(
            id.webview_label().as_str(),
            "veyrix-plugin-official:traffic-monitor"
        );
        assert!(is_plugin_webview_label(id.webview_label().as_str()));

        for invalid in [
            "",
            "traffic-monitor",
            "Official.traffic-monitor",
            "official..traffic-monitor",
            "official.traffic-monitor/evil",
            "official.traffic-monitor\\evil",
            ".official.monitor",
            "official.monitor.",
        ] {
            assert!(PluginId::parse(invalid).is_err(), "accepted {invalid:?}");
        }
    }

    #[test]
    fn lease_tokens_round_trip_without_exposing_debug_contents() {
        let token = LeaseToken([0xab; NONCE_BYTES]);
        let parsed = LeaseToken::try_parse(&token.to_string()).unwrap();
        assert!(token.constant_time_eq(&parsed));
        assert!(!format!("{token:?}").contains("abab"));
        assert!(LeaseToken::try_parse("not-a-token").is_none());
    }
}
