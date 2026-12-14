#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
#[path = "../src/plugin_bridge.rs"]
mod plugin_bridge;
#[path = "../src/plugin_runtime/mod.rs"]
mod plugin_runtime;

use std::{io, sync::mpsc, thread, time::Duration};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Webview, WebviewUrl, http,
    webview::{NewWindowResponse, WebviewBuilder},
    window::WindowBuilder,
};

const PLUGIN_ID: &str = "official.traffic-monitor";
const PLUGIN_WEBVIEW_LABEL: &str = "veyrix-plugin-official:traffic-monitor";
const HOST_PAGE: &str = include_str!("plugin-webview-spike/host.html");
const HOST_SCRIPT: &str = include_str!("plugin-webview-spike/host.js");
const PLUGIN_PAGE: &str = include_str!("plugin-webview-spike/plugin.html");
const PLUGIN_SCRIPT: &str = include_str!("plugin-webview-spike/probe.js");

#[tauri::command]
fn ping() -> &'static str {
    "host ping command was reachable"
}

#[tauri::command]
fn status() -> &'static str {
    "host status command was reachable"
}

#[tauri::command]
fn apply_guard_change() -> &'static str {
    "host guard command was reachable"
}

#[tauri::command]
fn export_diagnostic() -> &'static str {
    "host diagnostic command was reachable"
}

#[tauri::command]
fn window_minimize() -> &'static str {
    "host window command was reachable"
}

#[tauri::command]
fn plugin_spike_ping(webview: Webview) -> String {
    webview.label().to_owned()
}

#[tauri::command]
fn plugin_spike_finish(
    app: AppHandle,
    webview: Webview,
    passed: bool,
    detail: String,
) -> Result<(), String> {
    if webview.label() != PLUGIN_WEBVIEW_LABEL {
        return Err("unexpected plugin webview".into());
    }
    eprintln!("plugin spike result: passed={passed}, detail={detail}");
    app.exit(if passed { 0 } else { 2 });
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(plugin_bridge::PluginBridgeState::default())
        .invoke_handler(tauri::generate_handler![
            ping,
            status,
            apply_guard_change,
            export_diagnostic,
            window_minimize,
            plugin_bridge::plugin_bridge_invoke,
            plugin_spike_ping,
            plugin_spike_finish
        ])
        .register_uri_scheme_protocol("veyrix-plugin", |_context, request| {
            let uri = request.uri();
            let path = uri.path();
            let asset = match (uri.host(), path) {
                (Some("app.host"), "/index.html") => Some(("text/html; charset=utf-8", HOST_PAGE)),
                (Some("app.host"), "/host.js") => {
                    Some(("application/javascript; charset=utf-8", HOST_SCRIPT))
                }
                (Some(PLUGIN_ID), "/index.html") => Some(("text/html; charset=utf-8", PLUGIN_PAGE)),
                (Some(PLUGIN_ID), "/probe.js") => {
                    Some(("application/javascript; charset=utf-8", PLUGIN_SCRIPT))
                }
                (Some("localhost"), "/app.host/index.html") => {
                    Some(("text/html; charset=utf-8", HOST_PAGE))
                }
                (Some("localhost"), "/app.host/host.js") => {
                    Some(("application/javascript; charset=utf-8", HOST_SCRIPT))
                }
                (Some("localhost"), path)
                    if path == format!("/{PLUGIN_ID}/index.html") =>
                {
                    Some(("text/html; charset=utf-8", PLUGIN_PAGE))
                }
                (Some("localhost"), path)
                    if path == format!("/{PLUGIN_ID}/probe.js") =>
                {
                    Some(("application/javascript; charset=utf-8", PLUGIN_SCRIPT))
                }
                (Some("veyrix-plugin.localhost"), "/app.host/index.html") => {
                    Some(("text/html; charset=utf-8", HOST_PAGE))
                }
                (Some("veyrix-plugin.localhost"), "/app.host/host.js") => {
                    Some(("application/javascript; charset=utf-8", HOST_SCRIPT))
                }
                (Some("veyrix-plugin.localhost"), path)
                    if path == format!("/{PLUGIN_ID}/index.html") =>
                {
                    Some(("text/html; charset=utf-8", PLUGIN_PAGE))
                }
                (Some("veyrix-plugin.localhost"), path)
                    if path == format!("/{PLUGIN_ID}/probe.js") =>
                {
                    Some(("application/javascript; charset=utf-8", PLUGIN_SCRIPT))
                }
                _ => None,
            };
            match asset {
                Some((content_type, body)) => http::Response::builder()
                    .status(http::StatusCode::OK)
                    .header(http::header::CONTENT_TYPE, content_type)
                    .header(
                        "Content-Security-Policy",
                        "default-src 'none'; script-src 'self' http://veyrix-plugin.localhost; style-src 'unsafe-inline'; connect-src ipc: http://ipc.localhost",
                    )
                    .header("X-Content-Type-Options", "nosniff")
                    .body(body.as_bytes().to_vec())
                    .expect("valid static response"),
                None => http::Response::builder()
                    .status(http::StatusCode::NOT_FOUND)
                    .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
                    .body(b"not found".to_vec())
                    .expect("valid error response"),
            }
        })
        .setup(|app| {
            let window = WindowBuilder::new(app, "plugin-platform-spike")
                .title("Veyrix Plugin Platform P1 Spike")
                .inner_size(1000.0, 700.0)
                .min_inner_size(760.0, 560.0)
                .build()?;
            let handle = app.handle().clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(250));
                if let Err(error) = build_webviews(&window) {
                    eprintln!("plugin webview spike failed: {error}");
                    handle.exit(1);
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("run plugin platform spike");
}

fn build_webviews(window: &tauri::Window) -> tauri::Result<()> {
    let (host_ready_tx, host_ready_rx) = mpsc::channel();
    let lease = window
        .app_handle()
        .state::<plugin_bridge::PluginBridgeState>()
        .issue_lease(PLUGIN_ID)
        .map_err(io::Error::other)?;
    let identity = serde_json::json!({
        "pluginId": lease.plugin_id().to_string(),
        "leaseToken": lease.token().to_string(),
        "webviewLabel": lease.webview_label().to_string(),
    })
    .to_string();
    let plugin_data_directory = window
        .app_handle()
        .path()
        .app_local_data_dir()?
        .join("plugin-webviews")
        .join(PLUGIN_ID);
    let host = WebviewBuilder::new(
        "plugin-platform-host",
        WebviewUrl::CustomProtocol(
            "veyrix-plugin://localhost/app.host/index.html"
                .parse()
                .expect("static host URL"),
        ),
    )
    .auto_resize()
    .on_navigation(|url| is_plugin_navigation(url, "/app.host/"))
    .on_document_title_changed(move |_, title| {
        if title == "veyrix:host-storage-ready" {
            let _ = host_ready_tx.send(());
        }
    });
    window.add_child(
        host,
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(1000.0, 700.0),
    )?;
    host_ready_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("host storage barrier was not ready: {error}"),
            )
        })?;

    let plugin = WebviewBuilder::new(
        PLUGIN_WEBVIEW_LABEL,
        WebviewUrl::CustomProtocol(
            format!("veyrix-plugin://localhost/{PLUGIN_ID}/index.html")
                .parse()
                .expect("static plugin URL"),
        ),
    )
    .data_directory(plugin_data_directory)
    .initialization_script(format!(
        "Object.defineProperty(window, '__VEYRIX_PLUGIN_IDENTITY__', \
         {{ value: Object.freeze({identity}), writable: false, configurable: false }});"
    ))
    .on_navigation(|url| is_plugin_navigation(url, &format!("/{PLUGIN_ID}/")))
    .on_new_window(|_, _| NewWindowResponse::Deny)
    .on_document_title_changed(|_, title| {
        if title.starts_with("veyrix:") {
            eprintln!("plugin probe: {title}");
        }
    });
    window.add_child(
        plugin,
        LogicalPosition::new(270.0, 40.0),
        LogicalSize::new(700.0, 620.0),
    )?;
    Ok(())
}

fn is_plugin_navigation(url: &tauri::Url, expected_path: &str) -> bool {
    let path_allowed = url.path().starts_with(expected_path);
    match url.scheme() {
        "veyrix-plugin" => url.host_str() == Some("localhost") && path_allowed,
        "http" => url.host_str() == Some("veyrix-plugin.localhost") && path_allowed,
        _ => false,
    }
}
