//! Versioned messages shared by the Windows service, CLI and desktop host.

mod desktop;
mod elevated;
mod history;
mod reconnect;

pub use desktop::*;
pub use elevated::*;
pub use history::*;
pub use reconnect::*;

/// Fields the tray reads from public status snapshots, including v0.2 snapshots.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DesktopStatus {
    pub enabled: bool,
    pub direct_online: bool,
    pub paused_reason: Option<String>,
}
