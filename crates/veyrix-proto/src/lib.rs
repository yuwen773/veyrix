//! Versioned messages shared by the Windows service, CLI and desktop host.

mod elevated;
mod history;
mod reconnect;

pub use elevated::*;
pub use history::*;
pub use reconnect::*;

/// Read-only projection of the public status snapshot. Extra v0.2 snapshot fields
/// are accepted so the desktop can display status from an existing installation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DesktopStatus {
    pub updated_at: String,
    pub enabled: bool,
    pub wifi_profile: String,
    pub wifi_state: String,
    pub direct_online: bool,
    pub portal_state: String,
    pub paused_reason: Option<String>,
    pub submission_pending: bool,
}
