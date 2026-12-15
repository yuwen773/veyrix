use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    ERROR_NO_DATA, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, ReadFile, WriteFile,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetProcessId, QueryFullProcessImageNameW, WaitForSingleObject,
};

pub(crate) const CORE_EXE: &str = "veyrix.exe";
pub(crate) const MAX_FRAME: usize =
    veyrix_proto::ElevatedHeader::SIZE + veyrix_proto::MAX_ELEVATED_REQUEST_BYTES;
const MAX_PAYLOAD_BINARY: usize = 32 * 1024 * 1024;

pub(crate) struct LockedBinary {
    _pins: Vec<File>,
    _file: File,
    pub bytes: Vec<u8>,
}

pub(crate) fn open_binary(path: &Path, expected: Option<&str>) -> Result<LockedBinary> {
    let expected = expected.context("missing build-time executable checksum")?;
    ensure!(expected.len() == 64, "invalid executable checksum");
    let pins = pin_path(path.parent().context("missing executable directory")?)?;
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "executable must be a regular file"
    );
    let mut bytes = Vec::new();
    (&mut file)
        .take((MAX_PAYLOAD_BINARY + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_PAYLOAD_BINARY,
        "executable exceeds payload limit"
    );
    let checksum: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(checksum == expected, "executable checksum mismatch");
    Ok(LockedBinary {
        _pins: pins,
        _file: file,
        bytes,
    })
}

pub(crate) fn pin_path(path: &Path) -> Result<Vec<File>> {
    ensure!(path.is_absolute(), "path must be absolute");
    let components = path
        .ancestors()
        .filter(|path| path.is_absolute())
        .collect::<Vec<_>>();
    let mut pins = Vec::with_capacity(components.len());
    for part in components.into_iter().rev() {
        let handle = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(part)?;
        let metadata = handle.metadata()?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "directory is not a regular directory"
        );
        pins.push(handle);
    }
    Ok(pins)
}

pub(crate) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

pub(crate) struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    pub(crate) fn new(sddl: &str) -> Result<Self> {
        let sddl = wide(OsStr::new(sddl));
        let mut descriptor = null_mut();
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }

    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(crate) fn normalize_local_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub(crate) fn verify_peer(
    process: &OwnedHandle,
    pipe_pid: u32,
    expected_path: &Path,
) -> Result<()> {
    let pid = unsafe { GetProcessId(process.as_raw_handle()) };
    let mut expected_session = 0;
    let mut peer_session = 0;
    check(unsafe { ProcessIdToSessionId(std::process::id(), &mut expected_session) })?;
    check(unsafe { ProcessIdToSessionId(pid, &mut peer_session) })?;
    let alive = unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_TIMEOUT;
    ensure!(
        peer_is_valid(pid, pipe_pid, expected_session, peer_session, alive),
        "process and pipe do not bind to the same live interactive peer"
    );
    let actual = normalize_local_path(&process_image(process)?);
    let expected = normalize_local_path(expected_path);
    let actual = actual.to_str().context("invalid Unicode peer image path")?;
    let expected = expected
        .to_str()
        .context("invalid Unicode expected image path")?;
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "unexpected peer executable path"
    );
    Ok(())
}

pub(crate) fn process_image(process: &OwnedHandle) -> Result<PathBuf> {
    let mut name = vec![0u16; 32768];
    let mut length = name.len() as u32;
    check(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, name.as_mut_ptr(), &mut length)
    })?;
    name.truncate(length as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&name)))
}

fn peer_is_valid(
    pid: u32,
    pipe_pid: u32,
    current_session: u32,
    peer_session: u32,
    alive: bool,
) -> bool {
    pid != 0 && pid == pipe_pid && current_session != 0 && current_session == peer_session && alive
}

pub(crate) fn read_message(
    pipe: &OwnedHandle,
    limit: usize,
    deadline: Instant,
) -> Result<ZeroMessage> {
    let mut bytes = zeroize::Zeroizing::new(vec![0u8; limit]);
    loop {
        let mut count = 0;
        let ok = unsafe {
            ReadFile(
                pipe.as_raw_handle(),
                bytes.as_mut_ptr(),
                limit as u32,
                &mut count,
                null_mut(),
            )
        };
        if ok != 0 {
            ensure!(count != 0, "empty pipe message");
            bytes.truncate(count as usize);
            return Ok(bytes);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_DATA as i32) {
            return Err(error.into());
        }
        if Instant::now() >= deadline {
            bail!("pipe deadline expired");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

type ZeroMessage = zeroize::Zeroizing<Vec<u8>>;

pub(crate) fn write_message(pipe: &OwnedHandle, bytes: &[u8]) -> Result<()> {
    let mut written = 0;
    check(unsafe {
        WriteFile(
            pipe.as_raw_handle(),
            bytes.as_ptr(),
            bytes.len() as u32,
            &mut written,
            null_mut(),
        )
    })?;
    ensure!(written as usize == bytes.len(), "incomplete pipe message");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{handle, normalize_local_path, peer_is_valid, verify_peer};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    #[test]
    fn elevation_binds_a_live_matching_process_in_the_interactive_session() {
        assert!(peer_is_valid(7, 7, 2, 2, true));
        assert!(!peer_is_valid(7, 8, 2, 2, true));
        assert!(!peer_is_valid(7, 7, 2, 3, true));
        assert!(!peer_is_valid(7, 7, 0, 0, true));
        assert!(!peer_is_valid(7, 7, 2, 2, false));
    }

    #[test]
    fn normalize_local_path_strips_only_verbatim_local_drive_prefix() {
        assert_eq!(
            normalize_local_path(Path::new(
                r"\\?\D:\programe\Veyrix\payload\veyrix-bootstrap.exe"
            )),
            Path::new(r"D:\programe\Veyrix\payload\veyrix-bootstrap.exe")
        );
        assert_eq!(
            normalize_local_path(Path::new(r"\\?\C:\")),
            Path::new(r"C:\")
        );
        assert_eq!(
            normalize_local_path(Path::new(r"D:\programe\Veyrix")),
            Path::new(r"D:\programe\Veyrix")
        );
        assert_eq!(
            normalize_local_path(Path::new(r"\\?\UNC\server\share\veyrix.exe")),
            Path::new(r"\\?\UNC\server\share\veyrix.exe")
        );
        assert_eq!(
            normalize_local_path(Path::new(r"\\?\Volume{01234567}\veyrix.exe")),
            Path::new(r"\\?\Volume{01234567}\veyrix.exe")
        );
    }

    #[test]
    fn verify_peer_matches_canonicalized_verbatim_path_for_live_process() {
        let pid = std::process::id();
        let current =
            handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) })
                .unwrap();
        let canonical = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(canonical.to_string_lossy().starts_with(r"\\?\"));
        verify_peer(&current, pid, &canonical).unwrap();
    }
}
