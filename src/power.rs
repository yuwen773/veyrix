use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired,
    PowerSetRequest, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;

/// 接通交流电且自动恢复启用时，申请阻止系统自动休眠（屏幕仍可熄灭）。
pub struct PowerGuard {
    handle: HANDLE,
    active: bool,
}

impl PowerGuard {
    pub fn new() -> Self {
        Self {
            handle: INVALID_HANDLE_VALUE,
            active: false,
        }
    }

    pub fn update(&mut self, enabled: bool) {
        let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetSystemPowerStatus(&mut status) };
        if ok == 0 {
            return;
        }
        let needed = enabled && status.ACLineStatus == 1;
        if needed == self.active {
            return;
        }

        if needed {
            if self.handle == INVALID_HANDLE_VALUE || self.handle.is_null() {
                let mut reason_w: Vec<u16> = "Veyrix 校园网无人值守连接"
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let ctx = REASON_CONTEXT {
                    Version: POWER_REQUEST_CONTEXT_VERSION,
                    Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                    Reason: REASON_CONTEXT_0 {
                        SimpleReasonString: reason_w.as_mut_ptr(),
                    },
                };
                self.handle = unsafe { PowerCreateRequest(&ctx) };
            }
            if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
                let set_ok = unsafe { PowerSetRequest(self.handle, PowerRequestSystemRequired) };
                if set_ok != 0 {
                    self.active = true;
                }
            }
        } else if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            let clear_ok = unsafe { PowerClearRequest(self.handle, PowerRequestSystemRequired) };
            if clear_ok != 0 {
                self.active = false;
            }
        }
    }
}

impl Drop for PowerGuard {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            if self.active {
                unsafe {
                    PowerClearRequest(self.handle, PowerRequestSystemRequired);
                }
            }
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}
