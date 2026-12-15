//! Shared Windows private-storage primitives.
//!
//! Atomic replacement, bounded regular-file reads, reparse-point checks, and
//! per-user private ACLs live here once so the core service, plugin crates and
//! desktop host share the same filesystem invariants.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum FsError {
    Io(io::Error),
    UnsafePath,
    TooLarge,
}

impl fmt::Display for FsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::UnsafePath => formatter.write_str("path is not a regular file"),
            Self::TooLarge => formatter.write_str("file exceeds the size limit"),
        }
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::UnsafePath | Self::TooLarge => None,
        }
    }
}

impl From<io::Error> for FsError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// True when the metadata carries the Windows reparse-point attribute, or is a
/// symlink on non-Windows platforms.
pub fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// True when the path is a symlink or a reparse point.
pub fn is_unsafe_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse_point(metadata)
}

pub fn ensure_regular_file(metadata: &fs::Metadata) -> Result<(), FsError> {
    if !metadata.is_file() || is_unsafe_link(metadata) {
        Err(FsError::UnsafePath)
    } else {
        Ok(())
    }
}

pub fn ensure_normal_directory(metadata: &fs::Metadata) -> Result<(), FsError> {
    if !metadata.is_dir() || is_unsafe_link(metadata) {
        Err(FsError::UnsafePath)
    } else {
        Ok(())
    }
}

/// Replace `destination` with `source` with a durable rename.
pub fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };

        let source = source
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let destination = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let result = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, destination)
    }
}

/// Flush the directory entry after a rename.
pub fn sync_parent_directory(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        // MoveFileExW with MOVEFILE_WRITE_THROUGH flushes the rename.
        let _ = path;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        OpenOptions::new().read(true).open(path)?.sync_all()
    }
}

/// Atomically replace `path` with `bytes`.
///
/// The temporary file lives beside the destination, is opened with
/// write-through semantics, and inherits the destination directory's ACL.
pub fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    atomic_replace_inner(path, bytes, false)
}

/// Like [`atomic_replace`], but also hardens the temporary file to the current
/// user and SYSTEM before the rename.
pub fn atomic_replace_private(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    atomic_replace_inner(path, bytes, true)
}

fn atomic_replace_inner(path: &Path, bytes: &[u8], private: bool) -> Result<(), FsError> {
    let parent = path.parent().ok_or(FsError::UnsafePath)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure_regular_file(&metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = temporary_path(path);
    let result = (|| -> Result<(), FsError> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        set_open_reparse_write_through(&mut options);
        let mut file = options.open(&temporary)?;
        if private {
            ensure_private_path(&temporary)?;
        }
        ensure_regular_file(&file.metadata()?)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temporary, path)?;
        sync_parent_directory(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Read a regular, non-reparse file while enforcing a maximum byte count.
pub fn read_regular_bounded(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>, FsError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure_regular_file(&metadata)?;
    if metadata.len() > maximum {
        return Err(FsError::TooLarge);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    set_open_reparse_point(&mut options);
    let file = options.open(path)?;
    ensure_regular_file(&file.metadata()?)?;
    read_bounded(file, metadata.len(), maximum)
}

/// Reject when any existing ancestor component of `path` is a reparse point,
/// so `create_dir_all` cannot be redirected through a junction planted in a
/// parent directory. Missing components are skipped (checked after creation).
pub fn ensure_ancestors_not_reparse_points(path: &Path) -> Result<(), FsError> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if is_unsafe_link(&metadata) => return Err(FsError::UnsafePath),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Recursively reject any symlink, reparse point, or non-regular entry.
pub fn ensure_tree_has_no_reparse_points(path: &Path) -> Result<(), FsError> {
    ensure_tree_has_no_reparse_points_bounded(path, usize::MAX)
}

/// Bounded variant: `TooLarge` when the tree exceeds `max_entries` entries
/// (iterative walk shared by the purge guard in the root crate).
pub fn ensure_tree_has_no_reparse_points_bounded(
    path: &Path,
    max_entries: usize,
) -> Result<(), FsError> {
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(current) = stack.pop() {
        visited += 1;
        if visited > max_entries {
            return Err(FsError::TooLarge);
        }
        let metadata = fs::symlink_metadata(&current)?;
        if is_unsafe_link(&metadata) {
            return Err(FsError::UnsafePath);
        }
        if metadata.is_dir() {
            for entry in fs::read_dir(&current)? {
                stack.push(entry?.path());
            }
        } else if !metadata.is_file() {
            return Err(FsError::UnsafePath);
        }
    }
    Ok(())
}

/// Create `path` if needed, reject reparse points, and restrict it to the
/// current user and SYSTEM.
pub fn ensure_private_dir(path: &Path) -> Result<(), FsError> {
    ensure_ancestors_not_reparse_points(path)?;
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure_normal_directory(&metadata)?;
    ensure_private_path(path)
}

/// Set a protected DACL granting only the current user and SYSTEM full control.
pub fn ensure_private_path(path: &Path) -> Result<(), FsError> {
    #[cfg(windows)]
    {
        let sid = current_user_sid()?;
        apply_sddl(path, &private_acl_sddl(&sid))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// SDDL for a directory/file owned by `sid` and SYSTEM only.
pub fn private_acl_sddl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")
}

/// Current user's SID as an SDDL string.
pub fn current_user_sid() -> io::Result<String> {
    #[cfg(windows)]
    {
        use std::{
            os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
            ptr::null_mut,
        };
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY,
                TOKEN_USER, TokenUser,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };

        let mut raw = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut length = 0u32;
        unsafe {
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length);
        }
        if !(32..=64 * 1024).contains(&length) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "current user token is invalid",
            ));
        }
        let mut storage = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                storage.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = unsafe { (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut text = null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut count = 0;
        while unsafe { *text.add(count) } != 0 {
            count += 1;
        }
        let value = String::from_utf16(unsafe { std::slice::from_raw_parts(text, count) })
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "current user SID is invalid"));
        unsafe {
            LocalFree(text.cast());
        }
        value
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows SID is unavailable",
        ))
    }
}

#[cfg(windows)]
fn apply_sddl(path: &Path, sddl: &str) -> Result<(), FsError> {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        },
    };

    let wide_sddl = OsStr::new(sddl)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let wide_path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        SetFileSecurityW(
            wide_path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe {
        LocalFree(descriptor);
    }
    if result == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn temporary_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".veyrix-tmp-{}-{stamp:x}-{sequence:x}",
        std::process::id()
    ))
}

fn read_bounded(mut file: File, expected: u64, maximum: u64) -> Result<Option<Vec<u8>>, FsError> {
    let mut bytes = Vec::with_capacity(expected.min(maximum) as usize);
    Read::by_ref(&mut file)
        .take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(FsError::TooLarge);
    }
    Ok(Some(bytes))
}

/// Open a regular file without following a final reparse point.
pub fn open_regular(path: &Path) -> Result<File, FsError> {
    let mut options = OpenOptions::new();
    options.read(true);
    set_open_reparse_point(&mut options);
    let file = options.open(path)?;
    ensure_regular_file(&file.metadata()?)?;
    Ok(file)
}

/// Open options for create-new files that must be durable and must not follow
/// a final reparse point.
pub fn set_open_reparse_write_through(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
        };

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH);
    }
    #[cfg(not(windows))]
    {
        let _ = options;
    }
}

fn set_open_reparse_point(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    {
        let _ = options;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "veyrix-fs-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn atomic_replace_replaces_existing_file_and_leaves_no_temporary() {
        let directory = test_dir("atomic");
        let path = directory.join("state.json");
        atomic_replace(&path, b"first").unwrap();
        atomic_replace(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        let entries = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, vec![std::ffi::OsString::from("state.json")]);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn read_regular_bounded_distinguishes_missing_too_large_and_regular() {
        let directory = test_dir("bounded");
        let path = directory.join("payload");
        assert!(read_regular_bounded(&path, 8).unwrap().is_none());
        fs::write(&path, b"123456789").unwrap();
        assert!(matches!(
            read_regular_bounded(&path, 8),
            Err(FsError::TooLarge)
        ));
        fs::write(&path, b"12345678").unwrap();
        assert_eq!(
            read_regular_bounded(&path, 8).unwrap().unwrap(),
            b"12345678"
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    fn try_symlink_dir(original: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(original, link).is_ok()
    }

    #[cfg(windows)]
    fn try_symlink_file(original: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(original, link).is_ok()
    }

    #[cfg(not(windows))]
    fn try_symlink_dir(original: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(original, link).is_ok()
    }

    #[cfg(not(windows))]
    fn try_symlink_file(original: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(original, link).is_ok()
    }

    #[test]
    fn ancestors_reject_a_symlinked_parent_component() {
        let directory = test_dir("ancestors");
        let real = directory.join("real");
        fs::create_dir_all(&real).unwrap();
        let link = directory.join("link");
        if !try_symlink_dir(&real, &link) {
            eprintln!("symlink creation unavailable, skipping");
            let _ = fs::remove_dir_all(directory);
            return;
        }
        assert!(matches!(
            ensure_ancestors_not_reparse_points(&link.join("child")),
            Err(FsError::UnsafePath)
        ));
        assert!(matches!(
            ensure_private_dir(&link.join("child")),
            Err(FsError::UnsafePath)
        ));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn atomic_replace_rejects_a_symlink_destination() {
        let directory = test_dir("atomic-symlink");
        let target = directory.join("target.txt");
        fs::write(&target, b"original").unwrap();
        let link = directory.join("link.txt");
        if !try_symlink_file(&target, &link) {
            eprintln!("symlink creation unavailable, skipping");
            let _ = fs::remove_dir_all(directory);
            return;
        }
        assert!(matches!(
            atomic_replace(&link, b"replaced"),
            Err(FsError::UnsafePath)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(matches!(
            read_regular_bounded(&link, 64),
            Err(FsError::UnsafePath)
        ));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn tree_check_enforces_its_entry_bound() {
        let directory = test_dir("tree-bound");
        for index in 0..5 {
            fs::write(directory.join(format!("f{index}")), b"x").unwrap();
        }
        assert!(matches!(
            ensure_tree_has_no_reparse_points_bounded(&directory, 3),
            Err(FsError::TooLarge)
        ));
        ensure_tree_has_no_reparse_points_bounded(&directory, 100).unwrap();
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn ensure_private_dir_creates_a_regular_directory() {
        let directory = test_dir("private");
        let target = directory.join("nested");
        ensure_private_dir(&target).unwrap();
        let metadata = fs::symlink_metadata(&target).unwrap();
        assert!(metadata.is_dir());
        assert!(!is_unsafe_link(&metadata));
        let _ = fs::remove_dir_all(directory);
    }
}
