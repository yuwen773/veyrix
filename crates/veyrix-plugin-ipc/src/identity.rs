use std::{
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{LocalFree, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, PSID, TOKEN_GROUPS,
        TOKEN_QUERY, TOKEN_USER, TokenLogonSid, TokenUser,
    },
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            GetProcessId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

use crate::{
    IpcError, PeerField, VerifiedPeer,
    transport::{check, handle},
};

const MAX_TOKEN_INFORMATION_BYTES: u32 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFacts {
    pub process_id: u32,
    pub pipe_process_id: u32,
    pub session_id: u32,
    pub pipe_session_id: u32,
    pub alive: bool,
    pub image: PathBuf,
    pub user_sid: String,
    pub logon_sid: String,
}

#[derive(Debug, Clone)]
pub struct ExpectedPeer {
    pub(crate) process_id: Option<u32>,
    pub(crate) image: PathBuf,
    pub(crate) session_id: u32,
    pub(crate) user_sid: String,
    pub(crate) logon_sid: String,
}

impl ExpectedPeer {
    pub fn new(process_id: u32, image: impl Into<PathBuf>) -> Result<Self, IpcError> {
        if process_id == 0 {
            return Err(IpcError::InvalidArgument(
                "peer process ID must not be zero",
            ));
        }
        Self::from_parts(Some(process_id), image)
    }

    pub fn for_image(image: impl Into<PathBuf>) -> Result<Self, IpcError> {
        Self::from_parts(None, image)
    }

    fn from_parts(process_id: Option<u32>, image: impl Into<PathBuf>) -> Result<Self, IpcError> {
        let image = absolute_peer_image(image.into())?;
        let identity = current_identity()?;
        let session_id = process_session_id(std::process::id())?;
        Ok(Self {
            process_id,
            image,
            session_id,
            user_sid: identity.user_sid,
            logon_sid: identity.logon_sid,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub(crate) user_sid: String,
    pub(crate) logon_sid: String,
}

pub fn validate_peer(facts: &PeerFacts, expected: &ExpectedPeer) -> Result<VerifiedPeer, IpcError> {
    if facts.process_id == 0
        || expected
            .process_id
            .is_some_and(|process_id| process_id != facts.process_id)
    {
        return Err(IpcError::PeerMismatch(PeerField::ProcessId));
    }
    if facts.pipe_process_id != facts.process_id {
        return Err(IpcError::PeerMismatch(PeerField::PipeProcessId));
    }
    if facts.session_id == 0 || facts.session_id != expected.session_id {
        return Err(IpcError::PeerMismatch(PeerField::SessionId));
    }
    if facts.pipe_session_id == 0 || facts.pipe_session_id != facts.session_id {
        return Err(IpcError::PeerMismatch(PeerField::PipeSessionId));
    }
    if !facts.alive {
        return Err(IpcError::PeerMismatch(PeerField::ProcessAlive));
    }
    if !paths_equal_ignore_ascii_case(&facts.image, &expected.image) {
        return Err(IpcError::PeerMismatch(PeerField::Image));
    }
    if facts.user_sid != expected.user_sid {
        return Err(IpcError::PeerMismatch(PeerField::UserSid));
    }
    if facts.logon_sid != expected.logon_sid {
        return Err(IpcError::PeerMismatch(PeerField::LogonSid));
    }
    Ok(VerifiedPeer {
        process_id: facts.process_id,
        image: facts.image.clone(),
        session_id: facts.session_id,
        user_sid: facts.user_sid.clone(),
        logon_sid: facts.logon_sid.clone(),
    })
}

pub(crate) fn peer_facts(
    pipe_process_id: u32,
    pipe_session_id: u32,
) -> Result<PeerFacts, IpcError> {
    if pipe_process_id == 0 {
        return Err(IpcError::PeerMismatch(PeerField::PipeProcessId));
    }
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION
                | windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE,
            0,
            pipe_process_id,
        )
    };
    let process = handle(raw).map_err(|_| IpcError::IdentityUnavailable)?;
    let process_id = unsafe { GetProcessId(process.as_raw_handle()) };
    if process_id != pipe_process_id {
        return Err(IpcError::PeerMismatch(PeerField::ProcessId));
    }
    let alive = process_is_alive(process.as_raw_handle())?;
    let session_id = process_session_id(process_id)?;
    let image = process_image(process.as_raw_handle())?;
    let identity = process_identity(&process)?;
    Ok(PeerFacts {
        process_id,
        pipe_process_id,
        session_id,
        pipe_session_id,
        alive,
        image,
        user_sid: identity.user_sid,
        logon_sid: identity.logon_sid,
    })
}

pub(crate) fn current_identity() -> Result<ProcessIdentity, IpcError> {
    let mut raw = null_mut();
    check(unsafe {
        OpenProcessToken(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            TOKEN_QUERY,
            &mut raw,
        )
    })
    .map_err(|_| IpcError::IdentityUnavailable)?;
    let token = handle(raw).map_err(|_| IpcError::IdentityUnavailable)?;
    identity_from_token(&token)
}

fn process_identity(process: &OwnedHandle) -> Result<ProcessIdentity, IpcError> {
    let mut raw = null_mut();
    check(unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw) })
        .map_err(|_| IpcError::IdentityUnavailable)?;
    let token = handle(raw).map_err(|_| IpcError::IdentityUnavailable)?;
    identity_from_token(&token)
}

fn identity_from_token(token: &OwnedHandle) -> Result<ProcessIdentity, IpcError> {
    let user_sid = token_user_sid(token)?;
    let logon_sid = token_logon_sid(token)?;
    if !logon_sid.starts_with("S-1-5-5-") {
        return Err(IpcError::IdentityUnavailable);
    }
    Ok(ProcessIdentity {
        user_sid,
        logon_sid,
    })
}

fn token_user_sid(token: &OwnedHandle) -> Result<String, IpcError> {
    let mut length = 0;
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length);
    }
    let mut storage = token_storage(length)?;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            (storage.len() * size_of::<usize>()) as u32,
            &mut length,
        )
    })
    .map_err(|_| IpcError::IdentityUnavailable)?;
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    sid_to_string(user.User.Sid)
}

fn token_logon_sid(token: &OwnedHandle) -> Result<String, IpcError> {
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenLogonSid,
            null_mut(),
            0,
            &mut length,
        );
    }
    let mut storage = token_storage(length)?;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenLogonSid,
            storage.as_mut_ptr().cast(),
            (storage.len() * size_of::<usize>()) as u32,
            &mut length,
        )
    })
    .map_err(|_| IpcError::IdentityUnavailable)?;
    let groups = unsafe { &*storage.as_ptr().cast::<TOKEN_GROUPS>() };
    if groups.GroupCount != 1 {
        return Err(IpcError::IdentityUnavailable);
    }
    sid_to_string(groups.Groups[0].Sid)
}

fn token_storage(length: u32) -> Result<Vec<usize>, IpcError> {
    if !(size_of::<usize>() as u32..=MAX_TOKEN_INFORMATION_BYTES).contains(&length) {
        return Err(IpcError::IdentityUnavailable);
    }
    Ok(vec![0usize; (length as usize).div_ceil(size_of::<usize>())])
}

fn sid_to_string(sid: PSID) -> Result<String, IpcError> {
    if sid.is_null() {
        return Err(IpcError::IdentityUnavailable);
    }
    let mut raw = null_mut();
    check(unsafe { ConvertSidToStringSidW(sid, &mut raw) })
        .map_err(|_| IpcError::IdentityUnavailable)?;
    let mut length = 0;
    while unsafe { *raw.add(length) } != 0 {
        length += 1;
    }
    let decoded = String::from_utf16(unsafe { std::slice::from_raw_parts(raw, length) });
    unsafe {
        LocalFree(raw.cast());
    }
    decoded.map_err(|_| IpcError::IdentityUnavailable)
}

fn process_is_alive(process: windows_sys::Win32::Foundation::HANDLE) -> Result<bool, IpcError> {
    match unsafe { WaitForSingleObject(process, 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        WAIT_FAILED => Err(IpcError::Io(io::Error::last_os_error())),
        _ => Err(IpcError::IdentityUnavailable),
    }
}

pub(crate) fn process_session_id(process_id: u32) -> Result<u32, IpcError> {
    let mut session_id = 0;
    check(unsafe { ProcessIdToSessionId(process_id, &mut session_id) })?;
    if session_id == 0 {
        return Err(IpcError::PeerMismatch(PeerField::SessionId));
    }
    Ok(session_id)
}

fn process_image(process: windows_sys::Win32::Foundation::HANDLE) -> Result<PathBuf, IpcError> {
    let mut name = vec![0u16; 32768];
    let mut length = name.len() as u32;
    check(unsafe { QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut length) })?;
    name.truncate(length as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&name)))
}

fn absolute_peer_image(image: PathBuf) -> Result<PathBuf, IpcError> {
    let image = std::path::absolute(image)
        .map_err(|_| IpcError::InvalidArgument("peer image path must be absolute"))?;
    if !image.is_file() {
        return Err(IpcError::InvalidArgument(
            "peer image must be a regular file",
        ));
    }
    Ok(image)
}

fn paths_equal_ignore_ascii_case(actual: &Path, expected: &Path) -> bool {
    actual
        .to_str()
        .zip(expected.to_str())
        .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> ExpectedPeer {
        ExpectedPeer {
            process_id: Some(42),
            image: PathBuf::from(r"C:\Veyrix\veyrix.exe"),
            session_id: 2,
            user_sid: "S-1-5-21-100".into(),
            logon_sid: "S-1-5-5-1-2".into(),
        }
    }

    fn facts() -> PeerFacts {
        PeerFacts {
            process_id: 42,
            pipe_process_id: 42,
            session_id: 2,
            pipe_session_id: 2,
            alive: true,
            image: PathBuf::from(r"c:\veyrix\VEYRIX.EXE"),
            user_sid: "S-1-5-21-100".into(),
            logon_sid: "S-1-5-5-1-2".into(),
        }
    }

    #[test]
    fn peer_policy_accepts_a_fully_matching_identity() {
        let peer = validate_peer(&facts(), &expected()).unwrap();
        assert_eq!(peer.process_id, 42);
        assert_eq!(peer.session_id, 2);
        assert_eq!(peer.user_sid, "S-1-5-21-100");
        assert_eq!(peer.logon_sid, "S-1-5-5-1-2");
    }

    #[test]
    fn peer_policy_distinguishes_every_identity_mismatch() {
        let cases = [
            (
                {
                    let mut value = facts();
                    value.process_id = 43;
                    value
                },
                PeerField::ProcessId,
            ),
            (
                {
                    let mut value = facts();
                    value.pipe_process_id = 41;
                    value
                },
                PeerField::PipeProcessId,
            ),
            (
                {
                    let mut value = facts();
                    value.session_id = 3;
                    value
                },
                PeerField::SessionId,
            ),
            (
                {
                    let mut value = facts();
                    value.pipe_session_id = 3;
                    value
                },
                PeerField::PipeSessionId,
            ),
            (
                {
                    let mut value = facts();
                    value.alive = false;
                    value
                },
                PeerField::ProcessAlive,
            ),
            (
                {
                    let mut value = facts();
                    value.image = PathBuf::from(r"C:\Windows\explorer.exe");
                    value
                },
                PeerField::Image,
            ),
            (
                {
                    let mut value = facts();
                    value.user_sid = "S-1-5-21-200".into();
                    value
                },
                PeerField::UserSid,
            ),
            (
                {
                    let mut value = facts();
                    value.logon_sid = "S-1-5-5-9-9".into();
                    value
                },
                PeerField::LogonSid,
            ),
        ];

        for (facts, field) in cases {
            assert_eq!(
                validate_peer(&facts, &expected()).unwrap_err().to_string(),
                format!("plugin Named Pipe peer mismatch: {field:?}")
            );
        }
    }

    #[test]
    fn peer_policy_rejects_zero_and_optional_pid_mismatches() {
        let mut value = facts();
        value.process_id = 0;
        assert!(validate_peer(&value, &expected()).is_err());

        let mut expected = expected();
        expected.process_id = None;
        assert!(validate_peer(&facts(), &expected).is_ok());
    }

    #[test]
    fn current_process_exposes_user_and_interactive_logon_sids() {
        let identity = current_identity().unwrap();
        assert!(identity.user_sid.starts_with("S-1-"));
        assert!(identity.logon_sid.starts_with("S-1-5-5-"));
    }
}
