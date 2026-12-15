use sha2::{Digest, Sha256};
use std::path::Path;

fn main() {
    for (input, output) in [
        ("VEYRIX_CORE_BINARY", "VEYRIX_CORE_SHA256"),
        ("VEYRIX_BOOTSTRAP_BINARY", "VEYRIX_BOOTSTRAP_SHA256"),
    ] {
        println!("cargo:rerun-if-env-changed={input}");
        if let Some(value) = std::env::var_os(input) {
            let path = Path::new(&value);
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(path)
                .unwrap_or_else(|err| panic!("failed to hash {}: {err}", path.display()));
            let checksum: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            println!("cargo:rustc-env={output}={checksum}");
        }
    }
    if std::env::var_os("CARGO_FEATURE_TRUSTED_BOOTSTRAP").is_some()
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=veyrix-bootstrap=/DEPENDENTLOADFLAG:0x800");
    }
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "ping",
            "window_start_dragging",
            "window_minimize",
            "window_toggle_maximize",
            "window_close",
            "window_is_maximized",
            "tray_hide",
            "tray_open_page",
            "tray_toggle_guard",
            "tray_quit",
            "sync_preferences",
            "status",
            "wifi_profiles",
            "history",
            "diagnose",
            "recent_logs",
            "reconnect",
            "apply_guard_change",
            "export_diagnostic",
            "reveal_diagnostic",
            "tray_autostart",
            "set_tray_autostart",
            "desktop_version",
            "check_desktop_update",
            "open_project_link",
            "plugin_bridge_invoke",
            "plugin_manager_list",
            "plugin_manager_pick_package",
            "plugin_manager_install_local",
            "plugin_manager_set_enabled",
            "plugin_manager_rollback",
            "plugin_manager_uninstall",
            "plugin_market_snapshot",
            "plugin_market_refresh",
            "plugin_market_install",
            "plugin_view_open",
            "plugin_view_bounds",
            "plugin_view_theme",
            "plugin_view_close",
            // 仅存在于 spike 示例：plugin_spike_ping 只在此声明、不在能力里授权，
            // 是 probe.js 用来断言“插件 WebView 调用宿主命令会被拒绝”的负例；
            // 删除后该断言会退化成“命令不存在”，隔离证据随之失效。
            // plugin_spike_finish 则是在能力中授权的回报命令。
            "plugin_spike_ping",
            "plugin_spike_finish",
        ]));
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
