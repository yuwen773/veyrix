#![windows_subsystem = "windows"]

#[cfg(not(target_env = "msvc"))]
compile_error!("The elevation bootstrap requires the MSVC dependent-load flag.");

#[path = "../elevation/native.rs"]
mod native;

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use native::{
    CORE_EXE, MAX_FRAME, SecurityDescriptor, check, handle, open_binary, pin_path, read_message,
    verify_peer, wide, write_message,
};
use veyrix_proto::{
    ELEVATED_PIPE_PREFIX, ElevatedHeader, ElevatedReply, ElevatedRequest, ElevatedResultCode,
    parse_elevation_id, worker_directory,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE,
};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeServerProcessId, PIPE_NOWAIT, PIPE_READMODE_MESSAGE, PeekNamedPipe,
    SetNamedPipeHandleState,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

fn main() {
    let success = launch().is_ok();
    std::process::exit(i32::from(!success));
}

fn launch() -> Result<()> {
    check(unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) })?;
    let mut args = std::env::args_os().skip(1);
    let id = args
        .next()
        .and_then(|id| id.into_string().ok())
        .context("missing handshake id")?;
    let nonce = parse_elevation_id(&id).context("invalid handshake id")?;
    let parent_pid = args
        .next()
        .and_then(|id| id.into_string().ok())
        .and_then(|id| id.parse::<u32>().ok())
        .filter(|id| *id != 0)
        .context("invalid parent process")?;
    ensure!(args.next().is_none(), "unexpected bootstrap arguments");

    let exe = std::env::current_exe()?;
    let directory = exe.parent().context("missing bootstrap directory")?;
    ensure!(
        directory.file_name() == Some(OsStr::new("payload")),
        "unexpected bootstrap directory"
    );
    let desktop = directory
        .parent()
        .context("missing desktop directory")?
        .join("veyrix-desktop.exe");
    let parent = handle(unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            0,
            parent_pid,
        )
    })?;
    let pipe = open_client(&format!("{ELEVATED_PIPE_PREFIX}{id}"))?;
    let mut server_pid = 0;
    check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) })?;
    verify_peer(&parent, server_pid, &desktop)?;
    let verified_core = open_binary(&directory.join(CORE_EXE), option_env!("VEYRIX_CORE_SHA256"))?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let message = read_message(&pipe, MAX_FRAME, deadline)?;
    ensure!(message.len() >= ElevatedHeader::SIZE, "incomplete header");
    let header = ElevatedHeader::decode(message[..ElevatedHeader::SIZE].try_into()?, nonce)
        .context("invalid header")?;
    ensure!(
        message.len() == ElevatedHeader::SIZE + header.payload_len,
        "unexpected frame length"
    );
    let request = serde_json::from_slice::<ElevatedRequest>(&message[ElevatedHeader::SIZE..]);
    if request.is_err() {
        return send(
            &pipe,
            ElevatedReply::Result {
                code: ElevatedResultCode::InvalidRequest,
            },
        );
    }
    drop(request);
    verify_peer(&parent, server_pid, &desktop)?;
    let mut pending = 0;
    check(unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut pending,
            null_mut(),
        )
    })?;
    ensure!(pending == 0, "more than one privileged request");

    let stage = Stage::create(&id, &verified_core.bytes)?;
    let mut child = Command::new(&stage.exe)
        .args(["__elevated-ipc", &id])
        .current_dir(&stage.directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let mut stdin = child.stdin.take().context("missing worker stdin")?;
    let wrote = stdin.write_all(&message);
    drop(stdin);
    drop(message);
    let mut replied = false;
    if wrote.is_ok()
        && let Some(stdout) = child.stdout.take()
    {
        let mut stdout = BufReader::new(stdout.take(4096));
        for _ in 0..4 {
            let mut line = Vec::new();
            if stdout.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let reply: ElevatedReply = serde_json::from_slice(&line)?;
            let _ = send(&pipe, reply);
            if matches!(reply, ElevatedReply::Result { .. }) {
                replied = true;
                break;
            }
        }
    }
    let status = child.wait()?;
    if !replied || !status.success() {
        let _ = send(
            &pipe,
            ElevatedReply::Result {
                code: ElevatedResultCode::NeedsAdministratorReview,
            },
        );
    }
    Ok(())
}

fn send(pipe: &OwnedHandle, reply: ElevatedReply) -> Result<()> {
    write_message(pipe, &serde_json::to_vec(&reply)?)
}

fn open_client(name: &str) -> Result<OwnedHandle> {
    let name = wide(OsStr::new(name));
    let access = FILE_READ_DATA
        | FILE_WRITE_DATA
        | FILE_READ_ATTRIBUTES
        | FILE_WRITE_ATTRIBUTES
        | SYNCHRONIZE;
    let pipe = handle(unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_IDENTIFICATION | SECURITY_SQOS_PRESENT,
            null_mut(),
        )
    })?;
    let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
    check(unsafe { SetNamedPipeHandleState(pipe.as_raw_handle(), &mode, null(), null()) })?;
    Ok(pipe)
}

struct Stage {
    directory: PathBuf,
    exe: PathBuf,
    _pin: Option<Vec<File>>,
}

impl Stage {
    fn create(id: &str, core: &[u8]) -> Result<Self> {
        let directory = worker_directory(id);
        let root: &Path = directory.parent().context("missing worker root")?;
        let _root_pins = pin_path(root)?;
        let acl = SecurityDescriptor::new("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        let path = wide(directory.as_os_str());
        check(unsafe { CreateDirectoryW(path.as_ptr(), &acl.attributes()) })?;
        let mut stage = Self {
            exe: directory.join(CORE_EXE),
            directory,
            _pin: None,
        };
        stage._pin = Some(pin_path(&stage.directory)?);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage.exe)?;
        file.write_all(core)?;
        file.sync_all()?;
        Ok(stage)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        drop(self._pin.take());
        let _ = fs::remove_file(&self.exe);
        let _ = fs::remove_dir(&self.directory);
    }
}
