mod identity;
mod registry;

pub use identity::{LeaseToken, PluginId, PluginIdError, WebviewLabel, is_plugin_webview_label};
pub use registry::{LeaseHandle, LeaseResolutionError, PluginRegistry, ResolvedPlugin};

pub const PLUGIN_WEBVIEW_PREFIX: &str = "veyrix-plugin-";
