use std::{fmt, io};

use veyrix_plugin_protocol::ProtocolError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    Accept,
    Connect,
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerField {
    ProcessId,
    PipeProcessId,
    SessionId,
    PipeSessionId,
    ProcessAlive,
    Image,
    UserSid,
    LogonSid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseField {
    Protocol,
    RequestId,
    PluginId,
}

#[derive(Debug)]
pub enum IpcError {
    Timeout(TimeoutStage),
    Disconnected,
    PeerMismatch(PeerField),
    ResponseMismatch(ResponseField),
    Protocol(ProtocolError),
    FrameTooLarge,
    EmptyMessage,
    TrailingBytes,
    InvalidArgument(&'static str),
    IdentityUnavailable,
    Io(io::Error),
}

impl IpcError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout(_))
    }

    pub fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected)
    }

    pub fn is_peer_mismatch(&self) -> bool {
        matches!(self, Self::PeerMismatch(_))
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(TimeoutStage::Accept) => {
                formatter.write_str("plugin Named Pipe accept deadline expired")
            }
            Self::Timeout(TimeoutStage::Connect) => {
                formatter.write_str("plugin Named Pipe connect deadline expired")
            }
            Self::Timeout(TimeoutStage::Read) => {
                formatter.write_str("plugin Named Pipe read deadline expired")
            }
            Self::Timeout(TimeoutStage::Write) => {
                formatter.write_str("plugin Named Pipe write deadline expired")
            }
            Self::Disconnected => formatter.write_str("plugin Named Pipe disconnected"),
            Self::PeerMismatch(field) => {
                write!(formatter, "plugin Named Pipe peer mismatch: {field:?}")
            }
            Self::ResponseMismatch(field) => {
                write!(formatter, "plugin Named Pipe response mismatch: {field:?}")
            }
            Self::Protocol(error) => write!(formatter, "plugin protocol error: {error}"),
            Self::FrameTooLarge => {
                formatter.write_str("Named Pipe message exceeds the protocol limit")
            }
            Self::EmptyMessage => formatter.write_str("empty Named Pipe message"),
            Self::TrailingBytes => formatter.write_str("Named Pipe message has trailing bytes"),
            Self::InvalidArgument(message) => formatter.write_str(message),
            Self::IdentityUnavailable => {
                formatter.write_str("Named Pipe peer identity is unavailable")
            }
            Self::Io(error) => write!(formatter, "Named Pipe I/O error: {error}"),
        }
    }
}

impl std::error::Error for IpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for IpcError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProtocolError> for IpcError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}
