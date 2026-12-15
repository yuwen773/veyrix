mod native;

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use veyrix_proto::{
    BOOTSTRAP_EXE, ELEVATED_PIPE_PREFIX, ElevatedHeader, ElevatedReply, ElevatedRequest,
    ElevatedResultCode,
};
use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_GROUPS, TOKEN_QUERY, TokenLogonSid};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_NOWAIT,
    PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
use zeroize::Zeroizing;

use native::{
    CORE_EXE, MAX_FRAME, SecurityDescriptor, check, handle, normalize_local_path, open_binary,
    read_message, verify_peer, wide, write_message,
};

pub fn submit(
    resource_directory: &Path,
    request: ElevatedRequest,
    report: impl Fn(ElevatedReply),
) -> ElevatedResultCode {
    match run(resource_directory, request, report) {
        Ok(result) => result,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
                == Some(ERROR_CANCELLED as i32) =>
        {
            ElevatedResultCode::AuthorizationCancelled
        }
        Err(_) => ElevatedResultCode::ComponentVerificationFailed,
    }
}

fn run(
    resource_directory: &Path,
    request: ElevatedRequest,
    report: impl Fn(ElevatedReply),
) -> Result<ElevatedResultCode> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("cannot generate elevation session"))?;
    let id = format!("{:032x}", u128::from_be_bytes(nonce));
    let resource_directory = normalize_local_path(resource_directory);
    let directory = resource_directory.join("payload");
    let bootstrap = directory.join(BOOTSTRAP_EXE);
    let bootstrap_pin = open_binary(&bootstrap, option_env!("VEYRIX_BOOTSTRAP_SHA256"))?;
    let core_pin = open_binary(&directory.join(CORE_EXE), option_env!("VEYRIX_CORE_SHA256"))?;
    ensure!(
        bootstrap_pin.bytes.starts_with(b"MZ") && core_pin.bytes.starts_with(b"MZ"),
        "payloads must be PE executables"
    );
    let pipe = create_pipe(&format!("{ELEVATED_PIPE_PREFIX}{id}"))?;
    let process = launch(&bootstrap, &id)?;
    let mut client_pid = 0;
    accept(&pipe, &process)?;
    check(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client_pid) })?;
    verify_peer(&process, client_pid, &bootstrap)?;

    let data = Zeroizing::new(serde_json::to_vec(&request)?);
    drop(request);
    let header = ElevatedHeader::encode(nonce, data.len()).context("elevation request size")?;
    let mut message = Zeroizing::new(Vec::with_capacity(header.len() + data.len()));
    message.extend_from_slice(&header);
    message.extend_from_slice(&data);
    drop(data);
    write_message(&pipe, &message)?;
    drop(message);

    let deadline = Instant::now() + Duration::from_secs(100);
    for _ in 0..4 {
        let response = match read_message(&pipe, 256, deadline) {
            Ok(response) => response,
            Err(_) => return Ok(ElevatedResultCode::NeedsAdministratorReview),
        };
        let reply = serde_json::from_slice(&response)?;
        report(reply);
        if let ElevatedReply::Result { code } = reply {
            return Ok(code);
        }
    }
    Ok(ElevatedResultCode::NeedsAdministratorReview)
}

fn accept(pipe: &OwnedHandle, process: &OwnedHandle) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let result = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) };
        if result != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error().map(|value| value as u32) {
            Some(ERROR_PIPE_CONNECTED) => return Ok(()),
            Some(ERROR_PIPE_LISTENING) => {}
            _ => return Err(err.into()),
        }
        if Instant::now() >= deadline
            || unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT
        {
            bail!("elevation worker did not connect");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn launch(path: &Path, id: &str) -> Result<OwnedHandle> {
    let verb = wide(OsStr::new("runas"));
    let file = wide(path.as_os_str());
    let params = wide(OsStr::new(&format!("{id} {}", std::process::id())));
    let directory = wide(
        path.parent()
            .context("missing bootstrap parent")?
            .as_os_str(),
    );
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = directory.as_ptr();
    info.nShow = SW_HIDE;
    check(unsafe { ShellExecuteExW(&mut info) })?;
    Ok(handle(info.hProcess)?)
}

fn create_pipe(name: &str) -> Result<OwnedHandle> {
    let sid = logon_sid()?;
    let acl = SecurityDescriptor::new(&format!(
        "D:P(A;;GA;;;SY)(A;;0x00100183;;;BA)(A;;0x00100183;;;{sid})"
    ))?;
    let name = wide(OsStr::new(name));
    Ok(handle(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            MAX_FRAME as u32,
            8000,
            &acl.attributes(),
        )
    })?)
}

fn logon_sid() -> Result<String> {
    let mut token = null_mut();
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    let token = handle(token)?;
    let mut length = 0u32;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenLogonSid,
            null_mut(),
            0,
            &mut length,
        );
    }
    ensure!(
        (size_of::<TOKEN_GROUPS>() as u32..=4096).contains(&length),
        "invalid token group data"
    );
    let mut storage = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenLogonSid,
            storage.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    })?;
    let group = unsafe { &*storage.as_ptr().cast::<TOKEN_GROUPS>() };
    ensure!(group.GroupCount == 1, "unexpected interactive SID count");
    let mut sid = null_mut();
    check(unsafe { ConvertSidToStringSidW(group.Groups[0].Sid, &mut sid) })?;
    let mut length = 0;
    while unsafe { *sid.add(length) } != 0 {
        length += 1;
    }
    let name = String::from_utf16(unsafe { std::slice::from_raw_parts(sid, length) });
    unsafe {
        LocalFree(sid.cast());
    }
    let name = name?;
    ensure!(
        name.starts_with("S-1-5-5-"),
        "missing interactive logon SID"
    );
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_MORE_DATA};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        SECURITY_IDENTIFICATION, SYNCHRONIZE,
    };

    #[test]
    fn elevation_pipe_bounds_messages_and_exits_on_timeout_or_disconnect() {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).unwrap();
        let name = format!("{ELEVATED_PIPE_PREFIX}{:032x}", u128::from_be_bytes(id));
        let server = create_pipe(&name).unwrap();
        let mut client = OpenOptions::new()
            .access_mode(
                FILE_READ_DATA
                    | FILE_WRITE_DATA
                    | FILE_READ_ATTRIBUTES
                    | FILE_WRITE_ATTRIBUTES
                    | SYNCHRONIZE,
            )
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
            .unwrap();
        let connected = unsafe { ConnectNamedPipe(server.as_raw_handle(), null_mut()) };
        if connected == 0 {
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(ERROR_PIPE_CONNECTED as i32)
            );
        }

        let timeout = read_message(&server, 8, Instant::now()).unwrap_err();
        assert_eq!(timeout.to_string(), "pipe deadline expired");
        client.write_all(b"oversized").unwrap();
        let oversized = read_message(&server, 8, Instant::now()).unwrap_err();
        assert_eq!(
            oversized
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error),
            Some(ERROR_MORE_DATA as i32),
        );
        drop(client);
        assert_eq!(&*read_message(&server, 8, Instant::now()).unwrap(), b"d");
        let closed = read_message(&server, 8, Instant::now()).unwrap_err();
        assert_eq!(
            closed
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error),
            Some(ERROR_BROKEN_PIPE as i32),
        );
    }
}
