//! Local Named Pipe transport for the Veyrix plugin protocol.

mod error;
mod identity;
mod transport;

use std::{
    ffi::OsStr,
    fs::OpenOptions,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};
use veyrix_plugin_protocol::{
    MAX_FRAME_BYTES, PROTOCOL_VERSION, Request, Response, decode_frame, encode_frame,
    valid_plugin_id,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, ERROR_PIPE_NOT_CONNECTED,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES,
        FILE_WRITE_DATA, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SYNCHRONIZE,
        WriteFile,
    },
    System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
        GetNamedPipeClientSessionId, GetNamedPipeServerProcessId, GetNamedPipeServerSessionId,
        PIPE_NOWAIT, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
    },
};

pub use error::{IpcError, PeerField, ResponseField, TimeoutStage};
pub use identity::{ExpectedPeer, PeerFacts, validate_peer};

use identity::{current_identity, peer_facts, process_session_id};
use transport::{SecurityDescriptor, check, handle, wide};

const PIPE_PREFIX: &str = r"\\.\pipe\veyrix-plugin-v1";
const MAX_PIPE_MESSAGE_BYTES: usize = 4 + MAX_FRAME_BYTES;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct PluginPipeName {
    raw: String,
    plugin_id: String,
}

impl PluginPipeName {
    pub fn new(plugin_id: &str, nonce: [u8; 16]) -> Result<Self, IpcError> {
        if !valid_plugin_id(plugin_id) {
            return Err(IpcError::InvalidArgument("invalid plugin identifier"));
        }
        let nonce = nonce
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Ok(Self {
            raw: format!("{PIPE_PREFIX}-{plugin_id}-{nonce}"),
            plugin_id: plugin_id.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub process_id: u32,
    pub image: PathBuf,
    pub session_id: u32,
    pub user_sid: String,
    pub logon_sid: String,
}

pub struct NamedPipeServer {
    pipe: OwnedHandle,
    plugin_id: String,
}

impl NamedPipeServer {
    pub fn create(name: &PluginPipeName) -> Result<Self, IpcError> {
        let plugin_id = name.plugin_id.clone();
        let logon_sid = current_identity()?.logon_sid;
        let descriptor = SecurityDescriptor::new(&pipe_security_descriptor(&logon_sid))?;
        let name = wide(OsStr::new(name.as_str()));
        let pipe = handle(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_NOWAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                MAX_PIPE_MESSAGE_BYTES as u32,
                MAX_PIPE_MESSAGE_BYTES as u32,
                8_000,
                &descriptor.attributes(),
            )
        })?;
        Ok(Self { pipe, plugin_id })
    }

    pub fn accept(
        &self,
        expected: &ExpectedPeer,
        deadline: Instant,
    ) -> anyhow::Result<VerifiedPeer> {
        Ok(self.accept_typed(expected, deadline)?)
    }

    pub fn accept_typed(
        &self,
        expected: &ExpectedPeer,
        deadline: Instant,
    ) -> Result<VerifiedPeer, IpcError> {
        ensure_before(deadline, TimeoutStage::Accept)?;
        loop {
            if unsafe { ConnectNamedPipe(self.pipe.as_raw_handle(), null_mut()) } != 0 {
                break;
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|value| value as u32) {
                Some(ERROR_PIPE_CONNECTED) => break,
                Some(ERROR_PIPE_LISTENING) => {}
                _ => return Err(map_pipe_io(error)),
            }
            sleep_until(deadline, TimeoutStage::Accept)?;
        }

        let facts = pipe_peer_facts(&self.pipe, false)?;
        validate_peer(&facts, expected)
    }

    pub fn read_request(&self, deadline: Instant) -> Result<Request, IpcError> {
        read_json(&self.pipe, deadline)
    }

    pub fn write_response(&self, response: &Response) -> Result<(), IpcError> {
        write_json(&self.pipe, response)
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }
}

#[derive(Debug)]
pub struct NamedPipeClient {
    pipe: OwnedHandle,
    verified_peer: VerifiedPeer,
}

impl NamedPipeClient {
    /// Compatibility connection that verifies the pipe server is alive and
    /// belongs to the current user, interactive logon and session. Production
    /// hosts should use [`Self::connect_verified`] to bind the expected process
    /// ID and executable as well.
    pub fn connect(name: &PluginPipeName, deadline: Instant) -> Result<Self, IpcError> {
        let pipe = connect_pipe(name, deadline)?;
        let facts = pipe_peer_facts(&pipe, true)?;
        let identity = current_identity()?;
        let expected = ExpectedPeer {
            process_id: Some(facts.process_id),
            image: facts.image.clone(),
            session_id: process_session_id(std::process::id())?,
            user_sid: identity.user_sid,
            logon_sid: identity.logon_sid,
        };
        let verified_peer = validate_peer(&facts, &expected)?;
        Ok(Self {
            pipe,
            verified_peer,
        })
    }

    pub fn connect_verified(
        name: &PluginPipeName,
        expected: &ExpectedPeer,
        deadline: Instant,
    ) -> Result<Self, IpcError> {
        let pipe = connect_pipe(name, deadline)?;
        let facts = pipe_peer_facts(&pipe, true)?;
        let verified_peer = validate_peer(&facts, expected)?;
        Ok(Self {
            pipe,
            verified_peer,
        })
    }

    pub fn verified_peer(&self) -> &VerifiedPeer {
        &self.verified_peer
    }

    pub fn write_request(&self, request: &Request) -> Result<(), IpcError> {
        write_json(&self.pipe, request)
    }

    pub fn read_response(&self, deadline: Instant) -> Result<Response, IpcError> {
        read_json(&self.pipe, deadline)
    }

    pub fn read_response_for(
        &self,
        request: &Request,
        deadline: Instant,
    ) -> Result<Response, IpcError> {
        let response = self.read_response(deadline)?;
        validate_response(&response, request)?;
        Ok(response)
    }
}

fn connect_pipe(name: &PluginPipeName, deadline: Instant) -> Result<OwnedHandle, IpcError> {
    ensure_before(deadline, TimeoutStage::Connect)?;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(
                FILE_READ_DATA
                    | FILE_WRITE_DATA
                    | FILE_READ_ATTRIBUTES
                    | FILE_WRITE_ATTRIBUTES
                    | SYNCHRONIZE,
            )
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name.as_str())
        {
            Ok(pipe) => return Ok(OwnedHandle::from(pipe)),
            Err(error)
                if matches!(
                    error.raw_os_error().map(|value| value as u32),
                    Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                ) => {}
            Err(error) => return Err(map_pipe_io(error)),
        }
        sleep_until(deadline, TimeoutStage::Connect)?;
    }
}

fn pipe_peer_facts(pipe: &OwnedHandle, server: bool) -> Result<PeerFacts, IpcError> {
    let mut process_id = 0;
    let mut session_id = 0;
    if server {
        check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut process_id) })
            .map_err(|_| IpcError::IdentityUnavailable)?;
        check(unsafe { GetNamedPipeServerSessionId(pipe.as_raw_handle(), &mut session_id) })
            .map_err(|_| IpcError::IdentityUnavailable)?;
    } else {
        check(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut process_id) })
            .map_err(|_| IpcError::IdentityUnavailable)?;
        check(unsafe { GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut session_id) })
            .map_err(|_| IpcError::IdentityUnavailable)?;
    }
    peer_facts(process_id, session_id)
}

fn read_json<T: DeserializeOwned>(pipe: &OwnedHandle, deadline: Instant) -> Result<T, IpcError> {
    let message = read_message(pipe, MAX_PIPE_MESSAGE_BYTES, deadline)?;
    let (value, consumed) = decode_frame(&message)?;
    if consumed != message.len() {
        return Err(IpcError::TrailingBytes);
    }
    Ok(value)
}

fn write_json<T: Serialize>(pipe: &OwnedHandle, value: &T) -> Result<(), IpcError> {
    let frame = encode_frame(value)?;
    write_message(pipe, &frame)
}

fn validate_response(response: &Response, request: &Request) -> Result<(), IpcError> {
    if response.protocol != PROTOCOL_VERSION {
        return Err(IpcError::ResponseMismatch(ResponseField::Protocol));
    }
    if response.request_id != request.request_id {
        return Err(IpcError::ResponseMismatch(ResponseField::RequestId));
    }
    if response.plugin_id != request.plugin_id {
        return Err(IpcError::ResponseMismatch(ResponseField::PluginId));
    }
    Ok(())
}

fn read_message(pipe: &OwnedHandle, limit: usize, deadline: Instant) -> Result<Vec<u8>, IpcError> {
    ensure_before(deadline, TimeoutStage::Read)?;
    let mut bytes = vec![0u8; limit];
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
            if count == 0 {
                return Err(IpcError::EmptyMessage);
            }
            bytes.truncate(count as usize);
            return Ok(bytes);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|value| value as u32) {
            Some(ERROR_NO_DATA) => {}
            Some(ERROR_MORE_DATA) => return Err(IpcError::FrameTooLarge),
            _ => return Err(map_pipe_io(error)),
        }
        sleep_until(deadline, TimeoutStage::Read)?;
    }
}

fn write_message(pipe: &OwnedHandle, bytes: &[u8]) -> Result<(), IpcError> {
    let mut written = 0;
    check(unsafe {
        WriteFile(
            pipe.as_raw_handle(),
            bytes.as_ptr(),
            bytes.len() as u32,
            &mut written,
            null_mut(),
        )
    })
    .map_err(map_pipe_io)?;
    if written == 0 {
        return Err(IpcError::Disconnected);
    }
    if written as usize != bytes.len() {
        return Err(IpcError::Io(io::Error::new(
            io::ErrorKind::WriteZero,
            "incomplete Named Pipe message",
        )));
    }
    Ok(())
}

fn ensure_before(deadline: Instant, stage: TimeoutStage) -> Result<(), IpcError> {
    if Instant::now() >= deadline {
        Err(IpcError::Timeout(stage))
    } else {
        Ok(())
    }
}

fn sleep_until(deadline: Instant, stage: TimeoutStage) -> Result<(), IpcError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(IpcError::Timeout(stage));
    }
    thread::sleep(POLL_INTERVAL.min(deadline.duration_since(now)));
    Ok(())
}

fn map_pipe_io(error: io::Error) -> IpcError {
    match error.raw_os_error().map(|value| value as u32) {
        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => {
            IpcError::Disconnected
        }
        _ => IpcError::Io(error),
    }
}

fn pipe_security_descriptor(logon_sid: &str) -> String {
    debug_assert!(logon_sid.starts_with("S-1-5-5-"));
    format!("D:P(A;;GA;;;SY)(A;;0x00100183;;;BA)(A;;0x00100183;;;{logon_sid})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::mpsc;

    fn request() -> Request {
        Request {
            protocol: PROTOCOL_VERSION,
            request_id: "request-1".into(),
            plugin_id: "official.traffic-monitor".into(),
            command: "traffic.snapshot".into(),
            deadline_unix_ms: u64::MAX,
            payload: json!({"source": "named-pipe-test"}),
        }
    }

    fn expected_current_process() -> ExpectedPeer {
        ExpectedPeer::new(
            std::process::id(),
            std::env::current_exe().expect("current test image"),
        )
        .unwrap()
    }

    #[test]
    fn stable_errors_expose_timeout_disconnect_peer_and_response_classes() {
        let accept = IpcError::Timeout(TimeoutStage::Accept);
        let read = IpcError::Timeout(TimeoutStage::Read);
        let disconnect = IpcError::Disconnected;
        let peer = IpcError::PeerMismatch(PeerField::LogonSid);
        let response = IpcError::ResponseMismatch(ResponseField::RequestId);

        assert!(accept.is_timeout());
        assert_eq!(
            accept.to_string(),
            "plugin Named Pipe accept deadline expired"
        );
        assert_eq!(format!("{read}"), "plugin Named Pipe read deadline expired");
        assert!(disconnect.is_disconnected());
        assert!(peer.is_peer_mismatch());
        assert!(format!("{response}").contains("response mismatch"));
    }

    #[test]
    fn named_pipe_round_trips_a_bounded_plugin_request() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [1; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let expected = expected_current_process();
        let deadline = Instant::now() + Duration::from_secs(5);
        let request = request();
        let server_request = request.clone();
        let worker = thread::spawn(move || -> Result<VerifiedPeer, IpcError> {
            let peer = server.accept_typed(&expected, deadline)?;
            let received = server.read_request(deadline)?;
            assert_eq!(received, server_request);
            server.write_response(&Response::ok(
                &received,
                json!({"workerPid": std::process::id()}),
            ))?;
            Ok(peer)
        });

        let client = NamedPipeClient::connect(&name, deadline).expect("connect pipe");
        client.write_request(&request).expect("write request");
        let response = client
            .read_response_for(&request, deadline)
            .expect("read response");
        let peer = worker
            .join()
            .expect("server thread")
            .expect("server result");

        assert_eq!(peer.process_id, std::process::id());
        assert_eq!(peer.user_sid, client.verified_peer().user_sid);
        assert_eq!(peer.logon_sid, client.verified_peer().logon_sid);
        assert!(matches!(
            response.result,
            veyrix_plugin_protocol::ResponseResult::Ok(_)
        ));
    }

    #[test]
    fn verified_client_connection_accepts_the_expected_server_process() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [2; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let expected = expected_current_process();
        let server_expected = expected.clone();
        let deadline = Instant::now() + Duration::from_secs(5);
        let worker = thread::spawn(move || server.accept_typed(&server_expected, deadline));

        let client = NamedPipeClient::connect_verified(&name, &expected, deadline)
            .expect("verify pipe server");
        assert_eq!(client.verified_peer().process_id, std::process::id());
        worker.join().unwrap().unwrap();
    }

    #[test]
    fn verified_client_rejects_a_wrong_server_image_before_protocol_data() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [3; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let expected = expected_current_process();
        let deadline = Instant::now() + Duration::from_secs(5);
        let worker = thread::spawn(move || server.accept_typed(&expected, deadline));
        let wrong = ExpectedPeer::new(
            std::process::id(),
            PathBuf::from(r"C:\Windows\explorer.exe"),
        )
        .expect("expected wrong image");

        let error = NamedPipeClient::connect_verified(&name, &wrong, deadline).unwrap_err();
        assert!(matches!(error, IpcError::PeerMismatch(PeerField::Image)));
        let _ = worker.join().unwrap();
    }

    #[test]
    fn verified_client_rejects_a_wrong_server_process_id() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [8; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let server_expected = expected_current_process();
        let deadline = Instant::now() + Duration::from_secs(5);
        let worker = thread::spawn(move || server.accept_typed(&server_expected, deadline));
        let wrong_pid = std::process::id().wrapping_add(1);
        let wrong = ExpectedPeer::new(
            wrong_pid,
            std::env::current_exe().expect("current test image"),
        )
        .expect("expected wrong process");

        let error = NamedPipeClient::connect_verified(&name, &wrong, deadline).unwrap_err();
        assert!(matches!(
            error,
            IpcError::PeerMismatch(PeerField::ProcessId)
        ));
        let _ = worker.join().unwrap();
    }

    #[test]
    fn server_rejects_a_non_matching_peer_image() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [4; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let wrong = ExpectedPeer::new(
            std::process::id(),
            PathBuf::from(r"C:\Windows\explorer.exe"),
        )
        .expect("expected peer");
        let deadline = Instant::now() + Duration::from_secs(5);
        let (send, receive) = mpsc::channel();
        let server_thread = thread::spawn(move || {
            let _ = send.send(server.accept_typed(&wrong, deadline));
        });

        let client = NamedPipeClient::connect(&name, deadline).expect("connect pipe");
        let error = receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, IpcError::PeerMismatch(PeerField::Image)));
        drop(client);
        server_thread.join().unwrap();
    }

    #[test]
    fn accept_and_read_use_matchable_timeout_errors() {
        let accept_name =
            PluginPipeName::new("official.traffic-monitor", [5; 16]).expect("valid pipe name");
        let accept_server = NamedPipeServer::create(&accept_name).expect("create pipe");
        let expected = expected_current_process();
        let accept_error = accept_server
            .accept_typed(&expected, Instant::now() + Duration::from_millis(50))
            .unwrap_err();
        assert!(matches!(
            accept_error,
            IpcError::Timeout(TimeoutStage::Accept)
        ));

        let read_name =
            PluginPipeName::new("official.traffic-monitor", [6; 16]).expect("valid pipe name");
        let read_server = NamedPipeServer::create(&read_name).expect("create pipe");
        let read_expected = expected_current_process();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (send, receive) = mpsc::channel();
        let server_thread = thread::spawn(move || {
            read_server.accept_typed(&read_expected, deadline).unwrap();
            let _ = send.send(read_server.read_request(Instant::now() + Duration::from_millis(50)));
        });
        let client = NamedPipeClient::connect(&read_name, deadline).expect("connect pipe");
        let read_error = receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap_err();
        assert!(matches!(read_error, IpcError::Timeout(TimeoutStage::Read)));
        drop(client);
        server_thread.join().unwrap();
    }

    #[test]
    fn connect_without_a_server_returns_a_matchable_timeout() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [9; 16]).expect("valid pipe name");
        let error = NamedPipeClient::connect(&name, Instant::now() + Duration::from_millis(50))
            .unwrap_err();
        assert!(matches!(error, IpcError::Timeout(TimeoutStage::Connect)));
    }

    #[test]
    fn client_disconnect_is_reported_as_a_stable_error() {
        let name =
            PluginPipeName::new("official.traffic-monitor", [7; 16]).expect("valid pipe name");
        let server = NamedPipeServer::create(&name).expect("create pipe");
        let expected = expected_current_process();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (accepted, accepted_rx) = mpsc::channel();
        let server_thread = thread::spawn(move || {
            server.accept_typed(&expected, deadline).unwrap();
            accepted.send(()).unwrap();
            server.read_request(deadline)
        });

        let client = NamedPipeClient::connect(&name, deadline).expect("connect pipe");
        accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(client);
        let error = server_thread.join().unwrap().unwrap_err();
        assert!(error.is_disconnected());
    }

    #[test]
    fn response_identity_mismatches_are_classified() {
        let request = request();
        let mut response = Response::ok(&request, json!({}));
        response.request_id = "other".into();
        assert!(matches!(
            validate_response(&response, &request),
            Err(IpcError::ResponseMismatch(ResponseField::RequestId))
        ));

        response = Response::ok(&request, json!({}));
        response.plugin_id = "official.other-plugin".into();
        assert!(matches!(
            validate_response(&response, &request),
            Err(IpcError::ResponseMismatch(ResponseField::PluginId))
        ));

        response = Response::ok(&request, json!({}));
        response.protocol = PROTOCOL_VERSION + 1;
        assert!(matches!(
            validate_response(&response, &request),
            Err(IpcError::ResponseMismatch(ResponseField::Protocol))
        ));
    }

    #[test]
    fn pipe_acl_is_bound_to_one_interactive_logon_sid() {
        assert_eq!(
            pipe_security_descriptor("S-1-5-5-1-2"),
            "D:P(A;;GA;;;SY)(A;;0x00100183;;;BA)(A;;0x00100183;;;S-1-5-5-1-2)"
        );
    }
}
