use std::io::{self, BufRead, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};

use anyhow::{Context, Result, ensure};
use veyrix_proto::{
    CredentialInput, ElevatedHeader, ElevatedPhase, ElevatedReply, ElevatedRequest,
    ElevatedResultCode, SettingsPatch, parse_elevation_id, worker_directory,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use zeroize::Zeroizing;

use crate::interlock::InstallLease;
use crate::portal::Credentials;
use crate::store::{
    Store, pin_directory, require_privileged_owner, verify_directory_acl, verify_object_acl,
    verify_regular_object,
};
use crate::{scm, store};

pub fn run(id: &str) -> Result<()> {
    ensure!(token_is_elevated()?, "worker requires an elevated token");
    let nonce = parse_elevation_id(id).context("invalid worker session")?;
    let exe = std::env::current_exe()?;
    let directory = worker_directory(id);
    ensure!(
        exe == directory.join(scm::EXE_NAME),
        "untrusted worker location"
    );
    let _pin = pin_directory(&directory)?;
    require_privileged_owner(&directory)?;
    verify_directory_acl(&directory, false)?;
    verify_regular_object(&exe)?;
    verify_object_acl(&exe, false, false)?;
    exchange(
        io::stdin().lock(),
        io::stdout().lock(),
        nonce,
        &Store::at(store::DEFAULT_DATA_DIR),
    )
}

fn token_is_elevated() -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevated = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0;
    let result = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevated as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(elevated.TokenIsElevated != 0)
}

fn exchange(
    mut input: impl BufRead,
    mut output: impl Write,
    nonce: [u8; 16],
    store: &Store,
) -> Result<()> {
    let mut raw = [0u8; ElevatedHeader::SIZE];
    input.read_exact(&mut raw)?;
    let header = ElevatedHeader::decode(raw, nonce).context("invalid worker request frame")?;
    let mut payload = Zeroizing::new(vec![0u8; header.payload_len]);
    input.read_exact(&mut payload)?;
    ensure!(
        input.fill_buf()?.is_empty(),
        "worker frame contains more than one request"
    );
    let request = serde_json::from_slice::<ElevatedRequest>(&payload);
    drop(payload);
    let code = match request {
        Ok(request) => execute(store, request, &mut |phase| {
            // Once a disk transaction starts it must settle even if the client disconnects.
            let _ = send(&mut output, ElevatedReply::Progress { phase });
        })
        .unwrap_or(ElevatedResultCode::NeedsAdministratorReview),
        Err(_) => ElevatedResultCode::InvalidRequest,
    };
    send(&mut output, ElevatedReply::Result { code })
}

fn send(output: &mut impl Write, message: ElevatedReply) -> Result<()> {
    serde_json::to_writer(&mut *output, &message)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

fn execute(
    store: &Store,
    request: ElevatedRequest,
    progress: &mut impl FnMut(ElevatedPhase),
) -> Result<ElevatedResultCode> {
    if let ElevatedRequest::EnableGuard {
        target,
        credentials,
    } = request
    {
        let credentials = match credentials {
            Some(data) => match valid_credentials(data) {
                Some(data) => Some(data),
                None => return Ok(ElevatedResultCode::InvalidRequest),
            },
            None => None,
        };
        return scm::enable_guard(store, &target, credentials, progress);
    }

    let Ok(_maintenance) = InstallLease::acquire() else {
        return Ok(ElevatedResultCode::Busy);
    };
    if store.has_install_journal()? {
        return Ok(ElevatedResultCode::NeedsAdministratorReview);
    }
    let _pins = store.pin_storage()?;
    store.verify_runtime_storage()?;
    scm::verify_current_install(store)?;
    let _state = store.wait_for_guard_state_lock()?;
    let mut cfg = store.load_config()?.context("missing configuration")?;
    let result = match request {
        ElevatedRequest::UpdateCredentials {
            credentials,
            unblock_after_save,
        } => {
            let Some(credentials) = valid_credentials(credentials) else {
                return Ok(ElevatedResultCode::InvalidRequest);
            };
            if store.save_credentials(&credentials).is_err() {
                return Ok(ElevatedResultCode::ConfigurationSaveFailed);
            }
            if unblock_after_save && store.unblock_auth().is_err() {
                return Ok(ElevatedResultCode::SavedButUnblockFailed);
            }
            ElevatedResultCode::Applied
        }
        ElevatedRequest::UpdateSettings { settings } => apply_settings(store, &mut cfg, settings)?,
        ElevatedRequest::SetEnabled { enabled } => {
            cfg.enabled = enabled;
            store.save_config(&cfg)?;
            ElevatedResultCode::Applied
        }
        ElevatedRequest::Unblock {} => {
            store.unblock_auth()?;
            ElevatedResultCode::Applied
        }
        ElevatedRequest::EnableGuard { .. } => unreachable!("handled before registered operations"),
    };
    Ok(result)
}

fn valid_credentials(mut input: CredentialInput) -> Option<Credentials> {
    if input.username.trim().is_empty()
        || input.username.len() > 256
        || input.password.is_empty()
        || input.password.len() > 1024
    {
        return None;
    }
    Some(Credentials {
        username: std::mem::take(&mut *input.username),
        password: std::mem::take(&mut *input.password),
    })
}

fn apply_settings(
    store: &Store,
    cfg: &mut store::Config,
    patch: SettingsPatch,
) -> Result<ElevatedResultCode> {
    if let Some(target) = patch.target {
        let Some(profile) = scm::resolve_target(&target)? else {
            return Ok(ElevatedResultCode::WifiChanged);
        };
        cfg.interface_id = profile.interface_id;
        cfg.wifi_profile = profile.name;
    }
    if let Some(value) = patch.reclaim_other_profiles {
        cfg.reclaim_other_profiles = value;
    }
    if let Some(value) = patch.keep_awake_on_ac {
        cfg.keep_awake_on_ac = value;
    }
    if let Some(value) = patch.allow_active_disconnect {
        cfg.allow_active_disconnect = value;
    }
    let valid = |names: &[String]| {
        names.len() <= 64
            && names
                .iter()
                .all(|name| !name.trim().is_empty() && name.len() <= 256)
    };
    if patch
        .ignore_profiles
        .as_ref()
        .is_some_and(|names| !valid(names))
        || !valid(&patch.add_ignored_profiles)
        || !valid(&patch.remove_ignored_profiles)
        || patch.add_ignored_profiles.iter().any(|name| {
            patch
                .remove_ignored_profiles
                .iter()
                .any(|old| name.trim().eq_ignore_ascii_case(old.trim()))
        })
    {
        return Ok(ElevatedResultCode::InvalidRequest);
    }
    let additions = if let Some(all) = patch.ignore_profiles {
        if !patch.add_ignored_profiles.is_empty() || !patch.remove_ignored_profiles.is_empty() {
            return Ok(ElevatedResultCode::InvalidRequest);
        }
        cfg.ignore_profiles.clear();
        all
    } else {
        cfg.ignore_profiles.retain(|current| {
            !patch
                .remove_ignored_profiles
                .iter()
                .any(|removed| current.eq_ignore_ascii_case(removed.trim()))
        });
        patch.add_ignored_profiles
    };
    for name in additions {
        let name = name.trim();
        if !cfg
            .ignore_profiles
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            cfg.ignore_profiles.push(name.to_owned());
        }
    }
    if cfg.ignore_profiles.len() > 64 {
        return Ok(ElevatedResultCode::InvalidRequest);
    }
    store.save_config(cfg)?;
    Ok(ElevatedResultCode::Applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsolicited_bytes_after_privileged_request_never_enter_the_worker() {
        let id = [0x42; 16];
        let payload = br#"{"type":"set_enabled","enabled":false}"#;
        let mut wire = ElevatedHeader::encode(id, payload.len()).unwrap().to_vec();
        wire.extend_from_slice(payload);
        wire.extend_from_slice(b"extra");
        let mut reply = Vec::new();
        let store = Store::at("worker-test-unused");
        assert!(exchange(io::Cursor::new(wire), &mut reply, id, &store).is_err());
        assert!(reply.is_empty());
        assert!(!store.root().exists());
    }
}
