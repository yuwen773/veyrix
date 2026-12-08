use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use veyrix_proto::{MAX_HISTORY_REQUEST_BYTES, MAX_HISTORY_RESPONSE_BYTES};
use windows_service::service::{ServiceAccess, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE,
    INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_NOWAIT, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
    SetNamedPipeHandleState,
};

use crate::service::SERVICE_NAME;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(25);
const LISTEN_INTERVAL: Duration = Duration::from_millis(100);
// FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE.
// Interactive users can exchange messages in an existing instance.
const PIPE_ACCESS: u32 =
    FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;
const PIPE_MODE: u32 = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;

pub struct Server {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Server {
    pub fn start(
        name: &str,
        thread_name: &str,
        handler: impl Fn(&[u8], &AtomicBool) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let pipe = create_server(name)?;
        let thread = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                run(pipe.as_raw_handle(), &handler, &signal);
            })?;
        Ok(Self { stop, thread })
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.thread.join();
    }
}

pub fn exchange(name: &str, bytes: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    ensure!(
        bytes.len() <= MAX_HISTORY_REQUEST_BYTES,
        "服务请求超出长度限制"
    );
    let expected_pid = service_pid()?;
    let open_deadline = Instant::now() + TIMEOUT;
    let pipe = loop {
        match open_client(name) {
            Ok(pipe) => break pipe,
            Err(err)
                if err
                    .downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error)
                    == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < open_deadline =>
            {
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => return Err(err),
        }
    };
    let raw = pipe.as_raw_handle();
    let mut pid = 0;
    ensure!(
        unsafe { GetNamedPipeServerProcessId(raw, &mut pid) } != 0 && pid == expected_pid,
        "服务管道对端身份无法验证"
    );
    write_message(raw, bytes)?;
    let deadline = Instant::now() + timeout;
    let mut buffer = vec![0; MAX_HISTORY_RESPONSE_BYTES];
    while Instant::now() < deadline {
        if let Some(response) = read_message(raw, &mut buffer)? {
            ensure!(service_pid()? == pid, "Veyrix 服务进程已改变");
            return Ok(response.to_vec());
        }
        thread::sleep(POLL_INTERVAL);
    }
    bail!("等待服务响应超时")
}

fn service_pid() -> Result<u32> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let svc = manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)?;
    let status = svc.query_status()?;
    ensure!(
        status.current_state == ServiceState::Running,
        "Veyrix 服务未运行"
    );
    status
        .process_id
        .filter(|pid| *pid != 0)
        .context("Veyrix 服务 PID 不可用")
}

fn create_server(name: &str) -> Result<OwnedHandle> {
    let sddl = wide("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100183;;;IU)");
    let mut descriptor = null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    };
    if converted == 0 {
        return Err(io::Error::last_os_error()).context("创建服务管道权限描述符失败");
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = wide(name);
    let handle = owned(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_MODE,
            1,
            MAX_HISTORY_RESPONSE_BYTES as u32,
            MAX_HISTORY_REQUEST_BYTES as u32,
            TIMEOUT.as_millis() as u32,
            &attrs,
        )
    });
    unsafe {
        LocalFree(descriptor);
    }
    Ok(handle?)
}

pub(crate) fn open_client(name: &str) -> Result<OwnedHandle> {
    let name = wide(name);
    let handle = owned(unsafe {
        CreateFileW(
            name.as_ptr(),
            PIPE_ACCESS,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    })?;
    if unsafe { SetNamedPipeHandleState(handle.as_raw_handle(), &PIPE_MODE, null(), null()) } == 0 {
        return Err(io::Error::last_os_error()).context("设置服务管道消息模式失败");
    }
    Ok(handle)
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run(pipe: HANDLE, handler: &impl Fn(&[u8], &AtomicBool) -> Result<Vec<u8>>, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        let result = unsafe { ConnectNamedPipe(pipe, null_mut()) };
        let error = io::Error::last_os_error()
            .raw_os_error()
            .map(|code| code as u32);
        if result == 0 && error == Some(ERROR_PIPE_CONNECTED) {
            let _ = respond(pipe, handler, stop);
            unsafe {
                DisconnectNamedPipe(pipe);
            }
        } else if result == 0 && error != Some(ERROR_PIPE_LISTENING) {
            unsafe {
                DisconnectNamedPipe(pipe);
            }
        }
        thread::sleep(LISTEN_INTERVAL);
    }
}

fn respond(
    pipe: HANDLE,
    handler: &impl Fn(&[u8], &AtomicBool) -> Result<Vec<u8>>,
    stop: &AtomicBool,
) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut buffer = [0; MAX_HISTORY_REQUEST_BYTES];
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        if let Some(bytes) = read_message(pipe, &mut buffer)? {
            let response = handler(bytes, stop)?;
            ensure!(!stop.load(Ordering::Acquire), "Veyrix 服务正在停止");
            ensure!(
                response.len() <= MAX_HISTORY_RESPONSE_BYTES,
                "服务响应超出长度限制"
            );
            write_message(pipe, &response)?;
            // The client closes its end after reading the reply.
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
                if !matches!(read_message(pipe, &mut buffer), Ok(None)) {
                    break;
                }
                thread::sleep(POLL_INTERVAL);
            }
            return Ok(());
        }
        thread::sleep(POLL_INTERVAL);
    }
    bail!("服务请求超时")
}

pub(crate) fn read_message(pipe: HANDLE, buffer: &mut [u8]) -> io::Result<Option<&[u8]>> {
    let mut received = 0;
    let ok = unsafe {
        ReadFile(
            pipe,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            &mut received,
            null_mut(),
        )
    };
    if ok != 0 {
        return Ok(Some(&buffer[..received as usize]));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_DATA as i32) {
        return Ok(None);
    }
    Err(error)
}

pub(crate) fn write_message(pipe: HANDLE, message: &[u8]) -> Result<()> {
    let mut written = 0;
    let ok = unsafe {
        WriteFile(
            pipe,
            message.as_ptr(),
            message.len() as u32,
            &mut written,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error()).context("写入服务消息失败");
    }
    ensure!(written as usize == message.len(), "服务管道未接收完整消息");
    Ok(())
}
