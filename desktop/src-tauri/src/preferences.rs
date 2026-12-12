use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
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
