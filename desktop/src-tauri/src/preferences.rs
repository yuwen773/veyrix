use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_VALUE: &str = "Veyrix";

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[tauri::command]
pub fn tray_autostart() -> bool {
    let key = wide(OsStr::new(RUN_KEY));
    let name = wide(OsStr::new(STARTUP_VALUE));
    let mut size = 0;
    (unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    }) == ERROR_SUCCESS
        && size > 2
}

#[tauri::command]
pub fn set_tray_autostart(enabled: bool) -> Result<(), String> {
    let key = wide(OsStr::new(RUN_KEY));
    let name = wide(OsStr::new(STARTUP_VALUE));
    let exe = std::env::current_exe().map_err(|_| "无法获取当前程序位置".to_string())?;
    let text = wide(OsStr::new(&format!("\"{}\" --tray", exe.display())));
    let mut value_key = null_mut();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut value_key,
        )
    };
    if opened != ERROR_SUCCESS {
        return Err("无法访问当前用户的登录启动设置".into());
    }
    let result = if enabled {
        unsafe {
            RegSetValueExW(
                value_key,
                name.as_ptr(),
                0,
                REG_SZ,
                text.as_ptr().cast(),
                (text.len() * size_of::<u16>()) as u32,
            )
        }
    } else {
        unsafe { RegDeleteValueW(value_key, name.as_ptr()) }
    };
    unsafe {
        RegCloseKey(value_key);
    }
    if result == ERROR_SUCCESS || !enabled && result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err("无法保存当前用户的登录启动设置".into())
    }
}

pub fn diagnostic_destination() -> Result<Option<PathBuf>, String> {
    let mut path = vec![0u16; 32768];
    let default = wide(OsStr::new("veyrix-diagnostic.json"));
    path[..default.len()].copy_from_slice(&default);
    let title = wide(OsStr::new("导出脱敏诊断包"));
    let filter = wide(OsStr::new("JSON 文件 (*.json)\0*.json\0"));
    let extension = wide(OsStr::new("json"));
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = path.as_mut_ptr();
    dialog.nMaxFile = path.len() as u32;
    dialog.lpstrTitle = title.as_ptr();
    dialog.lpstrDefExt = extension.as_ptr();
    dialog.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if unsafe { GetSaveFileNameW(&mut dialog) } != 0 {
        let len = path
            .iter()
            .position(|part| *part == 0)
            .unwrap_or(path.len());
        return Ok(Some(PathBuf::from(OsString::from_wide(&path[..len]))));
    }
    if unsafe { CommDlgExtendedError() } == 0 {
        Ok(None)
    } else {
        Err("文件保存对话框不可用".into())
    }
}
