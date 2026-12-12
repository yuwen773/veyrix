use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null_mut;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use veyrix_proto::{
    ElevatedRequest, ElevatedResultCode, HISTORY_VERSION, HistoryQuery, HistoryRequest,
    ServiceReconnectResult,
};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
use windows_sys::core::GUID;

const MAX_COMMAND_OUTPUT: usize = 2 * 1024 * 1024;
const DIAGNOSTIC_PREFIX: &str = "veyrix-diagnostic-";
const DIAGNOSTIC_SUFFIX: &str = ".json";
/// FOLDERID_Desktop
const FOLDERID_DESKTOP: GUID = GUID {
    data1: 0xB4BF_CC3A,
    data2: 0xDB2C,
    data3: 0x424C,
    data4: [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41],
};

#[tauri::command]
pub async fn status(app: AppHandle) -> Result<Value, String> {
    call(app, vec!["status".into(), "--json".into()], None).await
}

#[tauri::command]
pub async fn wifi_profiles(app: AppHandle) -> Result<Value, String> {
    call(app, vec!["wifi".into(), "--json".into()], None).await
}

#[tauri::command]
pub async fn history(app: AppHandle, query: HistoryQuery) -> Result<Value, String> {
    let input = serde_json::to_vec(&HistoryRequest {
        version: HISTORY_VERSION,
        query,
    })
    .map_err(|_| "历史查询无效".to_string())?;
    call(app, vec!["__history-ipc".into()], Some(input)).await
}

#[tauri::command]
pub async fn recent_logs(app: AppHandle) -> Result<Value, String> {
    call(
        app,
        vec!["logs".into(), "--json".into(), "-n".into(), "20".into()],
        None,
    )
    .await
}

#[tauri::command]
pub async fn diagnose(app: AppHandle) -> Result<Value, String> {
    call(app, vec!["diagnose".into(), "--json".into()], None).await
}

#[tauri::command]
pub async fn reconnect(app: AppHandle) -> ServiceReconnectResult {
    call(app, vec!["__service-reconnect".into()], None)
        .await
        .ok()
        .and_then(|result| serde_json::from_value(result).ok())
        .unwrap_or(ServiceReconnectResult::Unavailable)
}

#[tauri::command]
pub async fn apply_guard_change(
    window: WebviewWindow,
    request: ElevatedRequest,
) -> ElevatedResultCode {
    if window.label() != "main" {
        return ElevatedResultCode::InvalidRequest;
    }
    apply(window.app_handle().clone(), request).await
}

pub async fn apply(app: AppHandle, request: ElevatedRequest) -> ElevatedResultCode {
    let Ok(path) = app.path().resource_dir() else {
        return ElevatedResultCode::ComponentVerificationFailed;
    };
    tauri::async_runtime::spawn_blocking(move || {
        crate::elevation::submit(&path, request, |reply| {
            let _ = app.emit_to("main", "guard-progress", reply);
        })
    })
    .await
    .unwrap_or(ElevatedResultCode::NeedsAdministratorReview)
}

async fn call(app: AppHandle, args: Vec<String>, input: Option<Vec<u8>>) -> Result<Value, String> {
    let core = core_path(&app).map_err(|_| "Veyrix 核心组件不可用".to_string())?;
    tauri::async_runtime::spawn_blocking(move || query_core(&core, &args, input))
        .await
        .map_err(|_| "Veyrix 查询已中断".to_string())?
        .map_err(|_| "Veyrix 查询失败".to_string())
}

fn core_path(app: &AppHandle) -> Result<PathBuf> {
    let bundled = app
        .path()
        .resource_dir()?
        .join("payload")
        .join("veyrix.exe");
    if bundled.is_file() {
        return Ok(bundled);
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("VEYRIX_DEV_CORE") {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute(),
            "development executable must use an absolute path"
        );
        return Ok(path);
    }
    Ok(PathBuf::from(r"C:\Program Files\Veyrix\veyrix.exe"))
}

fn query_core(path: &Path, args: &[String], input: Option<Vec<u8>>) -> Result<Value> {
    let has_input = input.is_some();
    let mut child = Command::new(path)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(if has_input {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().context("missing core stdin")?;
        stdin.write_all(&input)?;
    }
    let output = child.wait_with_output()?;
    ensure!(
        output.stdout.len() <= MAX_COMMAND_OUTPUT,
        "core response exceeds expected size"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// 导出位置由程序决定：桌面上的一个带时间戳的文件，不会覆盖任何东西。
#[tauri::command]
pub async fn export_diagnostic(app: AppHandle) -> Result<String, String> {
    let path = desktop_dir()?
        .join(format!(
            "{DIAGNOSTIC_PREFIX}{}{DIAGNOSTIC_SUFFIX}",
            local_stamp()
        ))
        .into_os_string()
        .into_string()
        .map_err(|_| "桌面路径包含无效字符".to_string())?;
    let result = call(
        app,
        vec![
            "diagnose".into(),
            "--json".into(),
            "--export".into(),
            path.clone(),
        ],
        None,
    )
    .await?;
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("诊断包导出失败".into());
    }
    Ok(path)
}

/// 只接受本程序刚导出的那种文件：直接位于桌面、文件名符合诊断包命名。
#[tauri::command]
pub async fn reveal_diagnostic(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let file = PathBuf::from(&path);
        let on_desktop =
            desktop_dir().is_ok_and(|desktop| file.parent() == Some(desktop.as_path()));
        if !on_desktop || !is_diagnostic_file(&file) || !file.is_file() {
            return Err("诊断包文件不存在".to_string());
        }
        Command::new("explorer.exe")
            .arg(format!("/select,{path}"))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| "无法打开所在文件夹".to_string())?;
        Ok(())
    })
    .await
    .map_err(|_| "无法打开所在文件夹".to_string())?
}

fn desktop_dir() -> Result<PathBuf, String> {
    let mut raw = null_mut();
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_DESKTOP, 0, null_mut(), &mut raw) };
    if status != 0 || raw.is_null() {
        return Err("无法定位桌面文件夹".into());
    }
    let len = unsafe { std::slice::from_raw_parts(raw, 32768) }
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(0);
    let path = PathBuf::from(OsString::from_wide(unsafe {
        std::slice::from_raw_parts(raw, len)
    }));
    unsafe { CoTaskMemFree(raw.cast()) };
    Ok(path)
}

fn local_stamp() -> String {
    let mut now: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut now) };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    )
}

fn is_diagnostic_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let Some(stamp) = name
        .strip_prefix(DIAGNOSTIC_PREFIX)
        .and_then(|rest| rest.strip_suffix(DIAGNOSTIC_SUFFIX))
    else {
        return false;
    };
    stamp.len() == 15
        && stamp.chars().enumerate().all(|(index, part)| {
            if index == 8 {
                part == '-'
            } else {
                part.is_ascii_digit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_timestamped_diagnostic_names_are_revealed() {
        assert!(is_diagnostic_file(Path::new(
            r"C:\Users\test\Desktop\veyrix-diagnostic-20261212-143005.json"
        )));
        assert!(!is_diagnostic_file(Path::new(
            r"C:\Users\test\Desktop\veyrix-diagnostic-20261212-143005.json.exe"
        )));
        assert!(!is_diagnostic_file(Path::new(
            r"C:\Users\test\Desktop\veyrix-diagnostic-2026.json"
        )));
        assert!(!is_diagnostic_file(Path::new(
            r"C:\Users\test\Desktop\other-20261212-143005.json"
        )));
        assert!(!is_diagnostic_file(Path::new(
            r"C:\Users\test\Desktop\veyrix-diagnostic-20261212-14300a.json"
        )));
    }

    #[test]
    fn local_stamp_has_the_file_name_shape() {
        let stamp = local_stamp();
        assert_eq!(stamp.len(), 15);
        assert_eq!(stamp.as_bytes()[8], b'-');
        let name = format!("{DIAGNOSTIC_PREFIX}{stamp}{DIAGNOSTIC_SUFFIX}");
        assert!(is_diagnostic_file(Path::new(&name)));
    }
}
