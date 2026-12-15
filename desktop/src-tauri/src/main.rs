#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod elevation;
#[allow(dead_code)]
mod http_client;
mod plugin_bridge;
mod plugin_host;
mod plugin_issue;
mod plugin_lifecycle;
mod plugin_manager;
mod plugin_market;
mod plugin_policy;
mod plugin_process;
mod plugin_runtime;
mod plugin_supervisor;
mod plugin_webview;
mod preferences;
mod tray;
mod updates;

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, Webview, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent,
};
use veyrix_proto::{ElevatedRequest, ElevatedResultCode};

/// 托盘是否安装成功：失败时降级为普通窗口模式（不 prevent_exit），而不是起不来或关不掉。
static TRAY_INSTALLED: AtomicBool = AtomicBool::new(false);

#[tauri::command]
fn ping() -> &'static str {
    "pong"
}

#[tauri::command]
#[cfg(feature = "plugin-platform-spike")]
fn plugin_spike_ping(webview: Webview) -> String {
    webview.label().to_owned()
}

#[tauri::command]
#[cfg(feature = "plugin-platform-spike")]
fn plugin_spike_finish(webview: Webview, passed: bool, detail: String) -> Result<(), String> {
    if webview.label() != "veyrix-plugin-traffic" {
        return Err("unexpected plugin webview".into());
    }
    eprintln!("plugin spike result: passed={passed}, detail={detail}");
    webview.app_handle().exit(if passed { 0 } else { 2 });
    Ok(())
}

#[tauri::command]
fn window_start_dragging(webview: Webview) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("unsupported window".into());
    }
    webview
        .window()
        .start_dragging()
        .map_err(|_| "拖动窗口失败".into())
}

#[tauri::command]
fn window_minimize(webview: Webview) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("unsupported window".into());
    }
    webview
        .window()
        .minimize()
        .map_err(|_| "最小化窗口失败".into())
}

#[tauri::command]
fn window_toggle_maximize(webview: Webview) -> Result<bool, String> {
    if webview.label() != "main" {
        return Err("unsupported window".into());
    }
    let window: Window = webview.window();
    let maximized = window.is_maximized().unwrap_or(false);
    if maximized {
        window
            .unmaximize()
            .map_err(|_| "还原窗口失败".to_string())?;
        Ok(false)
    } else {
        window
            .maximize()
            .map_err(|_| "最大化窗口失败".to_string())?;
        Ok(true)
    }
}

#[tauri::command]
fn window_close(webview: Webview) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("unsupported window".into());
    }
    webview.window().close().map_err(|_| "关闭窗口失败".into())
}

#[tauri::command]
fn window_is_maximized(webview: Webview) -> bool {
    webview.label() == "main" && webview.window().is_maximized().unwrap_or(false)
}

#[tauri::command]
fn tray_hide(app: AppHandle) {
    tray::hide_popover(&app);
}

#[tauri::command]
fn tray_open_page(app: AppHandle, page: String) -> Result<(), String> {
    tray::hide_popover(&app);
    let target = match page.as_str() {
        "diagnose" => "diagnose",
        "settings" => "settings",
        _ => "overview",
    };
    show_window_on_page(&app, Some(target)).map_err(|_| "打开主窗口失败".to_string())
}

#[tauri::command]
async fn tray_toggle_guard(window: WebviewWindow) -> ElevatedResultCode {
    if window.label() != tray::TRAY_WINDOW_LABEL {
        return ElevatedResultCode::InvalidRequest;
    }
    let Some(enabled) = tray::current_enabled() else {
        return ElevatedResultCode::NeedsAdministratorReview;
    };
    commands::apply(
        window.app_handle().clone(),
        ElevatedRequest::SetEnabled { enabled: !enabled },
    )
    .await
}

#[tauri::command]
fn tray_quit(window: WebviewWindow) {
    if window.label() != tray::TRAY_WINDOW_LABEL {
        return;
    }
    tray::mark_quitting();
    window.app_handle().exit(0);
}

#[derive(Clone, Serialize)]
struct PrefsPayload {
    theme: String,
    reduced: bool,
}

#[tauri::command]
fn sync_preferences(app: AppHandle, theme: String, reduced: bool) {
    let payload = PrefsPayload { theme, reduced };
    let _ = app.emit_to(
        tray::TRAY_WINDOW_LABEL,
        "veyrix-prefs-changed",
        payload.clone(),
    );
    let _ = app.emit_to("main", "veyrix-prefs-changed", payload);
}

#[cfg(target_os = "windows")]
pub fn apply_win11_rounded_corners(window: &WebviewWindow) {
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut core::ffi::c_void,
            dwattribute: u32,
            pvattribute: *const core::ffi::c_void,
            cbattribute: u32,
        ) -> i32;
    }
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    if let Ok(hwnd) = window.hwnd() {
        let pref = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd.0,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&pref as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn apply_win11_rounded_corners(_window: &WebviewWindow) {}

pub fn show_window(app: &AppHandle) -> tauri::Result<()> {
    show_window_on_page(app, None)
}

pub fn show_window_on_page(app: &AppHandle, page: Option<&str>) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        window.show()?;
        window.set_focus()?;
        if let Some(target) = page {
            let _ = app.emit_to("main", "navigate-page", target);
        }
        return Ok(());
    }
    let url = match page {
        Some(target) => WebviewUrl::App(format!("index.html?page={target}").into()),
        None => WebviewUrl::default(),
    };
    let builder = WebviewWindowBuilder::new(app, "main", url)
        .title("Veyrix")
        .inner_size(940.0, 680.0)
        .min_inner_size(760.0, 560.0)
        .decorations(false)
        .shadow(true)
        .background_color(tray::theme_background_color())
        .devtools(false);
    #[cfg(feature = "csp-spike")]
    let builder = builder.on_document_title_changed(|window, title| {
        if title == "veyrix:ipc-allowed" || title == "veyrix:ipc-fallback" {
            window
                .app_handle()
                .exit(i32::from(title == "veyrix:ipc-fallback"));
        }
    });
    let window = builder.build()?;
    apply_win11_rounded_corners(&window);
    let handle = app.clone();
    let watched = window.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Resized(_)) {
            let maximized = watched.is_maximized().unwrap_or(false);
            let _ = handle.emit_to("main", "window-maximized", maximized);
        }
    });
    Ok(())
}

fn main() -> tauri::Result<()> {
    if std::env::args_os().any(|arg| arg == "--plugin-supervisor") {
        match plugin_supervisor::run() {
            Ok(()) => std::process::exit(0),
            Err(error) => {
                eprintln!("plugin supervisor failed: {error}");
                std::process::exit(1);
            }
        }
    }
    if let Err(error) = run() {
        let text = "无法启动 Veyrix 桌面界面。请确认已安装 Microsoft Edge WebView2 Runtime，然后重新打开 Veyrix。";
        let title: Vec<u16> = "Veyrix".encode_utf16().chain(Some(0)).collect();
        let message: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }
        return Err(error);
    }
    Ok(())
}

fn run() -> tauri::Result<()> {
    let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
    let quiet = arguments.iter().any(|arg| arg == "--tray");
    let startup_page = arguments
        .windows(2)
        .find(|pair| pair[0] == "--page")
        .and_then(|pair| pair[1].to_str())
        .map(str::to_owned);
    let plugin_assets = std::sync::Arc::new(plugin_webview::PluginWebAssets::default());
    let protocol_assets = plugin_assets.clone();
    let plugin_runtime = plugin_manager::PluginRuntimeState::open_local();
    let plugin_market = plugin_market::PluginMarketState::open(plugin_runtime.clone());
    let builder = tauri::Builder::default()
        .manage(plugin_assets)
        .manage(plugin_runtime)
        .manage(plugin_market)
        .manage(plugin_bridge::PluginBridgeState::default())
        .register_uri_scheme_protocol("veyrix-plugin", move |_context, request| {
            plugin_webview::protocol_response(&protocol_assets, request.uri())
        });
    let app = builder
        .invoke_handler(tauri::generate_handler![
            ping,
            plugin_bridge::plugin_bridge_invoke,
            plugin_manager::plugin_manager_list,
            plugin_manager::plugin_manager_pick_package,
            plugin_manager::plugin_manager_install_local,
            plugin_manager::plugin_manager_set_enabled,
            plugin_manager::plugin_manager_rollback,
            plugin_manager::plugin_manager_uninstall,
            plugin_market::plugin_market_snapshot,
            plugin_market::plugin_market_refresh,
            plugin_market::plugin_market_install,
            plugin_manager::plugin_view_open,
            plugin_manager::plugin_view_bounds,
            plugin_manager::plugin_view_theme,
            plugin_manager::plugin_view_close,
            #[cfg(feature = "plugin-platform-spike")]
            plugin_spike_ping,
            #[cfg(feature = "plugin-platform-spike")]
            plugin_spike_finish,
            window_start_dragging,
            window_minimize,
            window_toggle_maximize,
            window_close,
            window_is_maximized,
            tray_hide,
            tray_open_page,
            tray_toggle_guard,
            tray_quit,
            sync_preferences,
            commands::status,
            commands::wifi_profiles,
            commands::history,
            commands::diagnose,
            commands::recent_logs,
            commands::reconnect,
            commands::apply_guard_change,
            commands::export_diagnostic,
            commands::reveal_diagnostic,
            preferences::tray_autostart,
            preferences::set_tray_autostart,
            updates::desktop_version,
            updates::check_desktop_update,
            updates::open_project_link,
        ])
        .setup(move |app| {
            if let Err(error) = app
                .state::<plugin_manager::PluginRuntimeState>()
                .initialize(
                    app.state::<plugin_bridge::PluginBridgeState>().inner(),
                    app.state::<std::sync::Arc<plugin_webview::PluginWebAssets>>()
                        .inner()
                        .as_ref(),
                )
            {
                eprintln!("plugin runtime initialization failed: {error}");
            }
            // Keep the per-user supervisor alive independently of this window.
            // A second instance exits immediately when another session leads.
            plugin_supervisor::ensure_running();
            if !cfg!(feature = "csp-spike") {
                match tray::install(app.handle()) {
                    Ok(()) => TRAY_INSTALLED.store(true, Ordering::Relaxed),
                    Err(error) => {
                        eprintln!("tray install failed, continuing without tray: {error}")
                    }
                }
            }
            if !quiet {
                show_window_on_page(app.handle(), startup_page.as_deref())?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())?;
    app.run(|_, event| {
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
            && TRAY_INSTALLED.load(Ordering::Relaxed)
        {
            api.prevent_exit();
        }
    });
    Ok(())
}
