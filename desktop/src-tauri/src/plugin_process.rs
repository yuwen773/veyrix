//! Shared process primitives for on-demand and background plugin Workers.

use std::{
    path::Path,
    process::{Command, Stdio},
};

pub(crate) fn ensure_runnable_image(path: &Path, label: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{label} path must be absolute"));
    }
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("{label} unavailable: {error}"))?;
    if veyrix_fs::ensure_regular_file(&metadata).is_err() {
        return Err(format!("{label} must be a regular file"));
    }
    Ok(())
}

/// Hidden command that also detaches from the parent console (supervisor entry).
pub(crate) fn detached_hidden_command(program: &Path) -> Command {
    let mut command = hidden_command(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};

        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    command
}

pub(crate) fn hidden_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
