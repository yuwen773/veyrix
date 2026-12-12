#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod elevation;
#[cfg(feature = "market-lab")]
mod market_lab;
mod preferences;
mod tray;
mod updates;

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use veyrix_proto::{ElevatedRequest, ElevatedResultCode};

#[tauri::command]
fn ping() -> &'static str {
    "pong"
}

#[tauri::command]
fn window_start_dragging(window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("unsupported window".into());
    }
    window.start_dragging().map_err(|_| "拖动窗口失败".into())
}

#[tauri::command]
fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("unsupported window".into());
    }
    window.minimize().map_err(|_| "最小化窗口失败".into())
}

#[tauri::command]
fn window_toggle_maximize(window: WebviewWindow) -> Result<bool, String> {
    if window.label() != "main" {
        return Err("unsupported window".into());
    }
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
fn window_close(window: WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("unsupported window".into());
    }
    window.close().map_err(|_| "关闭窗口失败".into())
}

#[tauri::command]
fn window_is_maximized(window: WebviewWindow) -> bool {
    window.label() == "main" && window.is_maximized().unwrap_or(false)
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
    let quiet = std::env::args_os().skip(1).any(|arg| arg == "--tray");
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            ping,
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
            #[cfg(feature = "market-lab")]
            market_lab::market_catalog,
            #[cfg(feature = "market-lab")]
            market_lab::market_installed,
            #[cfg(feature = "market-lab")]
            market_lab::market_apply,
            #[cfg(feature = "market-lab")]
            market_lab::traffic::traffic_summary,
            #[cfg(feature = "market-lab")]
            market_lab::traffic::traffic_hour,
            #[cfg(feature = "market-lab")]
            market_lab::traffic::traffic_change,
        ])
        .setup(move |app| {
            if cfg!(feature = "market-lab") {
                show_window_on_page(app.handle(), Some("market"))?;
                return Ok(());
            }
            if !cfg!(feature = "csp-spike") {
                tray::install(app.handle())?;
            }
            if !quiet {
                show_window(app.handle())?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())?;
    app.run(|_, event| {
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
    Ok(())
}
