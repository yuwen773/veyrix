use crate::plugin_bridge::PluginBridgeState;
use crate::plugin_runtime::PluginId;
use serde::Deserialize;
#[cfg(test)]
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::RwLock,
};
use tauri::{
    LogicalPosition, LogicalSize, WebviewUrl,
    http::{self, header},
    webview::{NewWindowResponse, WebviewBuilder},
};

const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;
const MIN_PLUGIN_VIEW_WIDTH: f64 = 240.0;
const MIN_PLUGIN_VIEW_HEIGHT: f64 = 180.0;
const MAX_PLUGIN_VIEW_WIDTH: f64 = 16_384.0;
const MAX_PLUGIN_VIEW_HEIGHT: f64 = 16_384.0;
/// 位置上限：多屏虚拟桌面量级，超过视为异常 rect 而非真实窗口位置。
const MAX_PLUGIN_VIEW_POSITION: f64 = 32_767.0;

#[derive(Clone, Debug)]
pub struct PluginWebviewDefinition {
    pub plugin_id: String,
    pub ui_directory: PathBuf,
    pub data_directory: PathBuf,
}

impl PluginWebviewDefinition {
    pub fn new(
        plugin_id: impl Into<String>,
        ui_directory: impl Into<PathBuf>,
        data_directory: impl Into<PathBuf>,
    ) -> Result<Self, PluginWebviewError> {
        let plugin_id = plugin_id.into();
        PluginId::parse(&plugin_id).map_err(|_| PluginWebviewError::InvalidIdentity)?;
        let ui_directory = checked_directory(ui_directory.into())?;
        let data_directory = std::path::absolute(data_directory.into())
            .map_err(|_| PluginWebviewError::InvalidPath)?;
        Ok(Self {
            plugin_id,
            ui_directory,
            data_directory,
        })
    }

    pub fn webview_label(&self) -> Result<String, PluginWebviewError> {
        PluginId::parse(&self.plugin_id)
            .map(|id| id.webview_label().as_str().to_owned())
            .map_err(|_| PluginWebviewError::InvalidIdentity)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginViewBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl PluginViewBounds {
    fn validate(self) -> Result<Self, PluginWebviewError> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.x < 0.0
            || self.y < 0.0
            || self.x > MAX_PLUGIN_VIEW_POSITION
            || self.y > MAX_PLUGIN_VIEW_POSITION
            || !(MIN_PLUGIN_VIEW_WIDTH..=MAX_PLUGIN_VIEW_WIDTH).contains(&self.width)
            || !(MIN_PLUGIN_VIEW_HEIGHT..=MAX_PLUGIN_VIEW_HEIGHT).contains(&self.height)
        {
            return Err(PluginWebviewError::InvalidBounds);
        }
        Ok(self)
    }
}

#[derive(Debug)]
pub enum PluginWebviewError {
    InvalidIdentity,
    InvalidPath,
    InvalidBounds,
    InvalidRequest,
    NotFound,
    Unavailable,
    Io(io::Error),
    Tauri(tauri::Error),
}

impl std::fmt::Display for PluginWebviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidIdentity => "plugin identity is invalid",
            Self::InvalidPath => "plugin asset path is invalid",
            Self::InvalidBounds => "plugin view bounds are invalid",
            Self::InvalidRequest => "plugin WebView request is invalid",
            Self::NotFound => "plugin asset was not found",
            Self::Unavailable => "plugin WebView is unavailable",
            Self::Io(_) => "plugin asset I/O failed",
            Self::Tauri(_) => "plugin WebView operation failed",
        })
    }
}

impl std::error::Error for PluginWebviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Tauri(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for PluginWebviewError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<tauri::Error> for PluginWebviewError {
    fn from(error: tauri::Error) -> Self {
        Self::Tauri(error)
    }
}

#[derive(Default)]
pub struct PluginWebAssets {
    roots: RwLock<HashMap<String, PathBuf>>,
}

impl PluginWebAssets {
    pub fn publish(&self, definition: &PluginWebviewDefinition) -> Result<(), PluginWebviewError> {
        let mut roots = self
            .roots
            .write()
            .map_err(|_| PluginWebviewError::Unavailable)?;
        roots.insert(
            definition.plugin_id.clone(),
            definition.ui_directory.clone(),
        );
        Ok(())
    }

    pub fn remove(&self, plugin_id: &str) -> Result<(), PluginWebviewError> {
        self.roots
            .write()
            .map_err(|_| PluginWebviewError::Unavailable)?
            .remove(plugin_id);
        Ok(())
    }

    fn root(&self, plugin_id: &str) -> Result<PathBuf, PluginWebviewError> {
        if PluginId::parse(plugin_id).is_err() {
            return Err(PluginWebviewError::InvalidIdentity);
        }
        self.roots
            .read()
            .map_err(|_| PluginWebviewError::Unavailable)?
            .get(plugin_id)
            .cloned()
            .ok_or(PluginWebviewError::NotFound)
    }

    fn response(&self, uri: &http::Uri) -> http::Response<Vec<u8>> {
        self.try_response(uri).unwrap_or_else(|error| match error {
            PluginWebviewError::NotFound => response(
                http::StatusCode::NOT_FOUND,
                "text/plain; charset=utf-8",
                b"not found".to_vec(),
            ),
            _ => response(
                http::StatusCode::BAD_REQUEST,
                "text/plain; charset=utf-8",
                b"invalid plugin asset request".to_vec(),
            ),
        })
    }

    fn try_response(&self, uri: &http::Uri) -> Result<http::Response<Vec<u8>>, PluginWebviewError> {
        if !matches!(
            (uri.scheme_str(), uri.host()),
            (Some("veyrix-plugin"), Some("localhost"))
                | (Some("http"), Some("veyrix-plugin.localhost"))
        ) {
            return Err(PluginWebviewError::InvalidRequest);
        }
        let path = uri
            .path()
            .strip_prefix("/plugin/")
            .ok_or(PluginWebviewError::InvalidRequest)?;
        let (plugin_id, relative) = path
            .split_once('/')
            .ok_or(PluginWebviewError::InvalidRequest)?;
        PluginId::parse(plugin_id).map_err(|_| PluginWebviewError::InvalidIdentity)?;
        validate_asset_path(relative)?;
        let root = self.root(plugin_id)?;
        let path = root.join(relative);
        ensure_no_reparse_components(&root, relative)?;
        let mut file = veyrix_fs::open_regular(&path).map_err(|error| match error {
            veyrix_fs::FsError::Io(error) if error.kind() == io::ErrorKind::NotFound => {
                PluginWebviewError::NotFound
            }
            veyrix_fs::FsError::Io(error) => PluginWebviewError::Io(error),
            veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge => {
                PluginWebviewError::InvalidPath
            }
        })?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.len() > MAX_ASSET_BYTES
            || veyrix_fs::is_unsafe_link(&metadata)
        {
            return Err(PluginWebviewError::InvalidPath);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.by_ref()
            .take(MAX_ASSET_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err(PluginWebviewError::InvalidPath);
        }
        Ok(response(
            http::StatusCode::OK,
            content_type(relative),
            bytes,
        ))
    }
}

fn response(
    status: http::StatusCode,
    content_type: &str,
    body: Vec<u8>,
) -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data:; font-src 'self' data:; connect-src ipc: http://ipc.localhost; \
             object-src 'none'; base-uri 'none'; frame-src 'none'; form-action 'none'",
        )
        .body(body)
        .expect("static plugin response headers are valid")
}

pub fn protocol_response(assets: &PluginWebAssets, uri: &http::Uri) -> http::Response<Vec<u8>> {
    assets.response(uri)
}

pub fn open(
    window: &tauri::Webview,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    definition: PluginWebviewDefinition,
    bounds: PluginViewBounds,
) -> Result<(), PluginWebviewError> {
    if window.label() != "main" {
        return Err(PluginWebviewError::Unavailable);
    }
    let bounds = bounds.validate()?;
    let label = definition.webview_label()?;
    let native_window = window.window();
    for existing in native_window.webviews() {
        if existing.label() == label {
            existing.close()?;
            break;
        }
    }

    assets.publish(&definition)?;
    let lease = bridge
        .issue_lease(&definition.plugin_id)
        .map_err(|_| PluginWebviewError::Unavailable)?;
    let identity = serde_json::json!({
        "pluginId": lease.plugin_id().to_string(),
        "leaseToken": lease.token().to_string(),
        "webviewLabel": lease.webview_label().to_string(),
    })
    .to_string();
    let initialization_script = format!(
        "Object.defineProperty(window, '__VEYRIX_PLUGIN_IDENTITY__', {{ \
         value: Object.freeze({identity}), writable: false, configurable: false }});"
    );
    let expected_path = format!("/plugin/{}/", definition.plugin_id);
    let plugin_id = definition.plugin_id.clone();
    let data_directory = definition.data_directory.join("webview");
    fs::create_dir_all(&data_directory)?;
    let builder = WebviewBuilder::new(
        label,
        WebviewUrl::CustomProtocol(
            format!(
                "veyrix-plugin://localhost/plugin/{}/index.html",
                definition.plugin_id
            )
            .parse()
            .map_err(|_| PluginWebviewError::InvalidIdentity)?,
        ),
    )
    .background_color(tauri::window::Color(248, 245, 242, 255))
    .data_directory(data_directory)
    .initialization_script(&initialization_script)
    .on_navigation(move |url| is_plugin_navigation(url, &expected_path))
    .on_new_window(|_, _| NewWindowResponse::Deny);
    #[cfg(debug_assertions)]
    let builder = builder.on_document_title_changed(|webview, title| {
        eprintln!("plugin WebView {} title: {title}", webview.label());
    });
    let webview = native_window.add_child(
        builder,
        LogicalPosition::new(bounds.x, bounds.y),
        LogicalSize::new(bounds.width, bounds.height),
    )?;
    webview.eval(format!(
        "document.documentElement.dataset.pluginId = {};",
        serde_json::to_string(&plugin_id).map_err(|_| PluginWebviewError::InvalidIdentity)?
    ))?;
    Ok(())
}

pub fn set_bounds(
    window: &tauri::Webview,
    plugin_id: &str,
    bounds: PluginViewBounds,
) -> Result<(), PluginWebviewError> {
    if window.label() != "main" {
        return Err(PluginWebviewError::Unavailable);
    }
    let bounds = bounds.validate()?;
    let label = PluginId::parse(plugin_id)
        .map_err(|_| PluginWebviewError::InvalidIdentity)?
        .webview_label()
        .as_str()
        .to_owned();
    let webview = window
        .window()
        .webviews()
        .into_iter()
        .find(|webview| webview.label() == label)
        .ok_or(PluginWebviewError::NotFound)?;
    webview.set_position(LogicalPosition::new(bounds.x, bounds.y))?;
    webview.set_size(LogicalSize::new(bounds.width, bounds.height))?;
    Ok(())
}

pub fn close(window: &tauri::Webview, plugin_id: &str) -> Result<(), PluginWebviewError> {
    if window.label() != "main" {
        return Err(PluginWebviewError::Unavailable);
    }
    let label = PluginId::parse(plugin_id)
        .map_err(|_| PluginWebviewError::InvalidIdentity)?
        .webview_label()
        .as_str()
        .to_owned();
    if let Some(webview) = window
        .window()
        .webviews()
        .into_iter()
        .find(|webview| webview.label() == label)
    {
        webview.close()?;
    }
    Ok(())
}

pub fn set_theme(
    window: &tauri::Webview,
    plugin_id: &str,
    theme: &str,
) -> Result<(), PluginWebviewError> {
    if !matches!(theme, "light" | "dark" | "system") {
        return Err(PluginWebviewError::InvalidRequest);
    }
    let label = PluginId::parse(plugin_id)
        .map_err(|_| PluginWebviewError::InvalidIdentity)?
        .webview_label()
        .as_str()
        .to_owned();
    let webview = window
        .window()
        .webviews()
        .into_iter()
        .find(|webview| webview.label() == label)
        .ok_or(PluginWebviewError::NotFound)?;
    webview.eval(format!(
        "document.documentElement.dataset.theme = {};",
        serde_json::to_string(theme).map_err(|_| PluginWebviewError::InvalidRequest)?
    ))?;
    Ok(())
}

/// 逐组件拒绝重解析点：根目录下某中间组件是 junction 时，最终文件 metadata
/// 看起来仍是普通文件，这一条堵住「先 open 跟随、后校验」的缺口。
fn ensure_no_reparse_components(root: &Path, relative: &str) -> Result<(), PluginWebviewError> {
    let mut current = root.to_path_buf();
    for component in relative.split('/') {
        current.push(component);
        let metadata = fs::symlink_metadata(&current).map_err(PluginWebviewError::Io)?;
        if veyrix_fs::is_unsafe_link(&metadata) {
            return Err(PluginWebviewError::InvalidPath);
        }
    }
    Ok(())
}

fn checked_directory(path: PathBuf) -> Result<PathBuf, PluginWebviewError> {
    let path = std::path::absolute(path).map_err(|_| PluginWebviewError::InvalidPath)?;
    let metadata = fs::symlink_metadata(&path).map_err(|_| PluginWebviewError::InvalidPath)?;
    if !metadata.is_dir() || veyrix_fs::is_unsafe_link(&metadata) {
        return Err(PluginWebviewError::InvalidPath);
    }
    Ok(path)
}

fn validate_asset_path(path: &str) -> Result<(), PluginWebviewError> {
    if path.is_empty()
        || path.len() > 4096
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('%')
        || path.contains(':')
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-' | b'_'))
    {
        return Err(PluginWebviewError::InvalidPath);
    }
    if path.split('/').any(|component| {
        component.is_empty()
            || matches!(component, "." | "..")
            || component.ends_with(['.', ' '])
            || is_windows_device_name(component)
    }) {
        return Err(PluginWebviewError::InvalidPath);
    }
    Ok(())
}

fn is_windows_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper.len() == 4
        && matches!(&upper[..3], "COM" | "LPT")
        && matches!(upper.as_bytes()[3], b'1'..=b'9')
}

fn content_type(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn is_plugin_navigation(url: &tauri::Url, expected_path: &str) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("veyrix-plugin", Some("localhost")) | ("http", Some("veyrix-plugin.localhost"))
    ) && url.path().starts_with(expected_path)
}

#[cfg(test)]
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIdentity {
    plugin_id: String,
    webview_label: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_paths_reject_traversal_drive_and_windows_aliases() {
        for path in [
            "",
            "../index.html",
            "assets/../index.html",
            "C:/index.html",
            "assets\\app.js",
            "assets//app.js",
            "nul.html",
            "assets/CON.txt",
            "COM1.js",
            "LPT9",
            "aux.",
            "fonts/trailing.",
            "assets/app.js:stream",
            "assets/%2e%2e/app.js",
        ] {
            assert!(validate_asset_path(path).is_err(), "accepted {path:?}");
        }
        for path in ["index.html", "assets/index-123.js", "fonts/a_b.woff2"] {
            assert!(validate_asset_path(path).is_ok(), "rejected {path:?}");
        }
    }

    #[test]
    fn bounds_are_finite_bounded_and_not_too_small() {
        assert!(
            PluginViewBounds {
                x: 200.0,
                y: 36.0,
                width: 800.0,
                height: 600.0,
            }
            .validate()
            .is_ok()
        );
        for bounds in [
            PluginViewBounds {
                x: -1.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            PluginViewBounds {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 600.0,
            },
            PluginViewBounds {
                x: f64::NAN,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            PluginViewBounds {
                x: 99_999.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            PluginViewBounds {
                x: 0.0,
                y: 40_000.0,
                width: 800.0,
                height: 600.0,
            },
        ] {
            assert!(bounds.validate().is_err());
        }
    }

    #[test]
    fn content_types_cover_the_built_plugin_bundle() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/index-123.js"),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(content_type("assets/index.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("asset.unknown"), "application/octet-stream");
    }

    #[test]
    fn navigation_is_limited_to_its_own_plugin_prefix() {
        let allowed = "veyrix-plugin://localhost/plugin/official.traffic-monitor/index.html"
            .parse()
            .unwrap();
        let other = "veyrix-plugin://localhost/plugin/official.other/index.html"
            .parse()
            .unwrap();
        let external = "https://example.com/plugin/official.traffic-monitor/"
            .parse()
            .unwrap();
        assert!(is_plugin_navigation(
            &allowed,
            "/plugin/official.traffic-monitor/"
        ));
        assert!(!is_plugin_navigation(
            &other,
            "/plugin/official.traffic-monitor/"
        ));
        assert!(!is_plugin_navigation(
            &external,
            "/plugin/official.traffic-monitor/"
        ));
    }

    #[test]
    fn identity_descriptor_uses_the_canonical_tauri_label() {
        let root =
            std::env::temp_dir().join(format!("veyrix-plugin-webview-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let definition =
            PluginWebviewDefinition::new("official.traffic-monitor", &root, &root).unwrap();
        assert_eq!(
            definition.webview_label().unwrap(),
            "veyrix-plugin-official:traffic-monitor"
        );
        let webview_label = definition.webview_label().unwrap();
        let identity = PluginIdentity {
            plugin_id: definition.plugin_id,
            webview_label,
        };
        assert_eq!(identity.plugin_id, "official.traffic-monitor");
        let _ = fs::remove_dir_all(root);
    }
}
