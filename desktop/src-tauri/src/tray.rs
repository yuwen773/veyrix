use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, Position, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};
use veyrix_proto::DesktopStatus;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HSTRING, IInspectable};

const TRAY_ID: &str = "veyrix";
pub const TRAY_WINDOW_LABEL: &str = "tray-menu";
const TRAY_POPOVER_WIDTH: f64 = 240.0;
const TRAY_POPOVER_HEIGHT: f64 = 224.0;
const TRAY_IDLE_RECLAIM_SECS: u64 = 20;

static QUITTING: AtomicBool = AtomicBool::new(false);
static LAST_BLUR_MS: AtomicU64 = AtomicU64::new(0);
static HIDE_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn mark_quitting() {
    QUITTING.store(true, Ordering::Relaxed);
}

pub fn current_enabled() -> Option<bool> {
    snapshot().map(|status| status.enabled)
}

pub fn theme_background_color() -> Color {
    if dark_mode() {
        Color(28, 22, 41, 255)
    } else {
        Color(248, 245, 242, 255)
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn schedule_idle_reclaim(app: AppHandle, generation: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(TRAY_IDLE_RECLAIM_SECS));
        if QUITTING.load(Ordering::Relaxed) || HIDE_GENERATION.load(Ordering::Acquire) != generation
        {
            return;
        }
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if HIDE_GENERATION.load(Ordering::Acquire) != generation {
                return;
            }
            if let Some(window) = handle.get_webview_window(TRAY_WINDOW_LABEL)
                && !window.is_visible().unwrap_or(false)
            {
                let _ = window.close();
            }
        });
    });
}

pub fn hide_popover(app: &AppHandle) {
    let generation = HIDE_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    if let Some(window) = app.get_webview_window(TRAY_WINDOW_LABEL) {
        let _ = window.hide();
        schedule_idle_reclaim(app.clone(), generation);
    }
}

pub fn toggle_popover(app: &AppHandle, cursor: PhysicalPosition<f64>) -> tauri::Result<()> {
    if let Some(existing) = app.get_webview_window(TRAY_WINDOW_LABEL)
        && existing.is_visible().unwrap_or(false)
    {
        hide_popover(app);
        return Ok(());
    }

    let since_blur = now_epoch_ms().saturating_sub(LAST_BLUR_MS.load(Ordering::Relaxed));
    if since_blur < 220 {
        return Ok(());
    }

    // Cancel any pending idle WebView2 reclaim before showing.
    HIDE_GENERATION.fetch_add(1, Ordering::AcqRel);

    let window = if let Some(existing) = app.get_webview_window(TRAY_WINDOW_LABEL) {
        existing
    } else {
        let created = WebviewWindowBuilder::new(
            app,
            TRAY_WINDOW_LABEL,
            WebviewUrl::App("index.html?view=tray".into()),
        )
        .title("Veyrix 快捷菜单")
        .inner_size(TRAY_POPOVER_WIDTH, TRAY_POPOVER_HEIGHT)
        .resizable(false)
        .decorations(false)
        .shadow(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .background_color(theme_background_color())
        .devtools(false)
        .build()?;

        crate::apply_win11_rounded_corners(&created);
        let handle = app.clone();
        created.on_window_event(move |event| {
            if matches!(event, WindowEvent::Focused(false)) {
                LAST_BLUR_MS.store(now_epoch_ms(), Ordering::Relaxed);
                hide_popover(&handle);
            }
        });
        created
    };

    position_popover(&window, cursor);
    let _ = app.emit_to(TRAY_WINDOW_LABEL, "tray-refresh", ());
    window.show()?;
    window.set_focus()?;
    Ok(())
}

fn position_popover(window: &tauri::WebviewWindow, cursor: PhysicalPosition<f64>) {
    let monitor = window
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten());

    let Some(monitor) = monitor else {
        return;
    };

    let scale = monitor.scale_factor();
    let width = (TRAY_POPOVER_WIDTH * scale).round() as i32;
    let height = (TRAY_POPOVER_HEIGHT * scale).round() as i32;
    let margin = (10.0 * scale).round() as i32;

    let work = monitor.work_area();
    let work_left = work.position.x;
    let work_top = work.position.y;
    let work_right = work_left + work.size.width as i32;
    let work_bottom = work_top + work.size.height as i32;

    let cursor_x = cursor.x.round() as i32;
    let cursor_y = cursor.y.round() as i32;

    let min_x = work_left + margin;
    let max_x = (work_right - width - margin).max(min_x);
    let x = (cursor_x - width / 2).clamp(min_x, max_x);

    let min_y = work_top + margin;
    let max_y = (work_bottom - height - margin).max(min_y);
    let in_lower_half = cursor_y > work_top + (work.size.height as i32) / 2;
    let desired_y = if in_lower_half {
        cursor_y - height - margin
    } else {
        cursor_y + margin
    };
    let y = desired_y.clamp(min_y, max_y);

    let _ = window.set_position(Position::Physical(PhysicalPosition::new(x, y)));
}

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Veyrix")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => {
                let app = tray.app_handle();
                hide_popover(app);
                let _ = crate::show_window(app);
            }
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                position,
                ..
            } => {
                let app = tray.app_handle().clone();
                let _ = tray.app_handle().run_on_main_thread(move || {
                    let _ = toggle_popover(&app, position);
                });
            }
            _ => {}
        });
    if let Ok(icon) = tray_icon(false, dark_mode()) {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    let app = app.clone();
    std::thread::spawn(move || {
        let mut previous = None;
        let mut initialized_runtime = None;
        let mut active_toast = None;
        let mut previous_pause = None;
        while !QUITTING.load(Ordering::Relaxed) {
            let summary = snapshot()
                .map(|status| {
                    let paused = status.paused_reason.is_some();
                    let text = if paused {
                        "认证待处理"
                    } else if !status.enabled {
                        "已暂停"
                    } else if status.direct_online {
                        "校园网在线"
                    } else {
                        "正在观察"
                    };
                    (text, paused, dark_mode())
                })
                .unwrap_or(("等待状态更新", false, dark_mode()));
            if summary.0 != "等待状态更新" {
                if previous_pause == Some(false) && summary.1 {
                    let can_notify = initialized_runtime.get_or_insert_with(|| unsafe {
                        RoInitialize(RO_INIT_MULTITHREADED).is_ok()
                    });
                    if *can_notify {
                        active_toast = show_pause_toast(&app).ok();
                    }
                }
                previous_pause = Some(summary.1);
            }
            if previous != Some(summary)
                && let Some(tray) = app.tray_by_id(TRAY_ID)
            {
                let _ = tray.set_tooltip(Some(format!("Veyrix · {}", summary.0)));
                if let Ok(icon) = tray_icon(summary.1, summary.2) {
                    let _ = tray.set_icon(Some(icon));
                }
                previous = Some(summary);
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        drop(active_toast);
        if initialized_runtime == Some(true) {
            unsafe { RoUninitialize() };
        }
    });
    Ok(())
}

fn snapshot() -> Option<DesktopStatus> {
    let path = r"C:\ProgramData\Veyrix\status.json";
    if std::fs::metadata(path).ok()?.len() > 65536 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn tray_icon(paused: bool, dark: bool) -> tauri::Result<Image<'static>> {
    let bytes: &[u8] = if paused {
        include_bytes!("../../../assets/brand/tray/tray-mono-32.png")
    } else if dark {
        include_bytes!("../../../assets/brand/tray/tray-white-32.png")
    } else {
        include_bytes!("../../../assets/brand/tray/tray-iris-32.png")
    };
    Ok(Image::from_bytes(bytes)?.to_owned())
}

fn show_pause_toast(app: &AppHandle) -> windows::core::Result<ToastNotification> {
    show_toast(
        app,
        "校园网认证已安全暂停。打开 Veyrix 查看处理办法。",
        "guard-attention",
    )
}

fn show_toast(
    app: &AppHandle,
    message: &str,
    event: &'static str,
) -> windows::core::Result<ToastNotification> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>Veyrix</text><text>{message}</text></binding></visual></toast>"
    )))?;
    let notification = ToastNotification::CreateToastNotification(&xml)?;
    let handle = app.clone();
    notification.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, _| {
            let app = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                if crate::show_window(&app).is_ok() {
                    let _ = app.emit_to("main", event, ());
                }
            });
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(&app.config().identifier))?
        .Show(&notification)?;
    Ok(notification)
}

fn dark_mode() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let name = "AppsUseLightTheme"
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut data = 1u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && data == 0
}
