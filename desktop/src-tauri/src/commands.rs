use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use veyrix_proto::{
    ElevatedRequest, ElevatedResultCode, HISTORY_VERSION, HistoryQuery, HistoryRequest,
    ServiceReconnectResult,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const MAX_COMMAND_OUTPUT: usize = 2 * 1024 * 1024;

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

#[tauri::command]
pub async fn export_diagnostic(app: AppHandle) -> Result<bool, String> {
    let save = tauri::async_runtime::spawn_blocking(crate::preferences::diagnostic_destination)
        .await
        .map_err(|_| "保存对话框中断".to_string())??;
    let Some(path) = save else {
        return Ok(false);
    };
    let path = path
        .into_os_string()
        .into_string()
        .map_err(|_| "文件名包含无效字符".to_string())?;
    let result = call(
        app,
        vec!["diagnose".into(), "--json".into(), "--export".into(), path],
        None,
    )
    .await?;
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("诊断包导出失败".into());
    }
    Ok(true)
}
