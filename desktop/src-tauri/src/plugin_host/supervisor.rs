use super::state::{
    ObservedWorker, RuntimeState, StateError, StateProblem, StateStore, WorkerDefinition,
};
use crate::plugin_bridge::PluginRouter;
use serde_json::Value;
use std::{
    fs, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::{
    ExpectedPeer, IpcError, NamedPipeClient, PeerField, PluginPipeName, TimeoutStage,
};
use veyrix_plugin_protocol::{
    ErrorCode, MAX_DEADLINE_AHEAD_MS, PROTOCOL_VERSION, ProtocolError, Request, Response,
    ResponseResult,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, FILETIME, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NO_WINDOW, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject,
    },
};

const MAX_CONNECT_ATTEMPTS: u8 = 4;
const MAX_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStage {
    Startup,
    Connect,
    Request,
    Response,
}

impl std::fmt::Display for WorkerStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Startup => "startup",
            Self::Connect => "connect",
            Self::Request => "request",
            Self::Response => "response",
        })
    }
}

#[derive(Debug, Clone)]
pub struct WorkerLimits {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub startup_timeout: Duration,
    pub connect_attempts: u8,
    pub terminate_stale_worker: bool,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            startup_timeout: Duration::from_secs(5),
            connect_attempts: 2,
            terminate_stale_worker: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerResponse {
    pub plugin_id: String,
    pub command: String,
    pub result: Value,
}

#[derive(Debug)]
pub enum WorkerError {
    State(StateError),
    Spawn(io::Error),
    Timeout(WorkerStage),
    Connect(IpcError),
    Peer(IpcError),
    Request(IpcError),
    Response(IpcError),
    Protocol(IpcError),
    WorkerRpc { code: ErrorCode, message: String },
    Process(io::Error),
    RegistryUnavailable,
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::State(error) => write!(formatter, "worker state is unavailable: {error}"),
            Self::Spawn(error) => write!(formatter, "worker could not start: {error}"),
            Self::Timeout(stage) => write!(formatter, "worker {stage} timed out"),
            Self::Connect(error) => write!(formatter, "worker could not connect: {error}"),
            Self::Peer(error) => write!(formatter, "worker identity validation failed: {error}"),
            Self::Request(error) => write!(formatter, "worker request failed: {error}"),
            Self::Response(error) => write!(formatter, "worker response failed: {error}"),
            Self::Protocol(error) => write!(formatter, "worker protocol failed: {error}"),
            Self::WorkerRpc { code, message } => {
                write!(formatter, "worker returned {code:?}: {message}")
            }
            Self::Process(error) => write!(formatter, "worker process operation failed: {error}"),
            Self::RegistryUnavailable => formatter.write_str("worker supervisor is unavailable"),
        }
    }
}

impl std::error::Error for WorkerError {}

impl From<StateError> for WorkerError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

pub struct WorkerSupervisor {
    store: StateStore,
    limits: WorkerLimits,
    gate: Mutex<()>,
}

impl WorkerSupervisor {
    pub fn new(definition: WorkerDefinition, limits: WorkerLimits) -> Self {
        Self {
            store: StateStore::new(definition),
            limits,
            gate: Mutex::new(()),
        }
    }

    pub fn invoke(
        &self,
        command: &str,
        payload: Value,
        deadline: Instant,
    ) -> Result<WorkerResponse, WorkerError> {
        let _gate = self
            .gate
            .lock()
            .map_err(|_| WorkerError::RegistryUnavailable)?;
        let deadline = capped_deadline(deadline, self.limits.request_timeout);
        let request = build_request(
            self.store.definition().plugin_id(),
            command,
            payload,
            deadline,
        )?;
        if Instant::now() >= deadline {
            return Err(WorkerError::Timeout(WorkerStage::Request));
        }

        match self.store.load() {
            Ok(state) => {
                let observed = observe_process(state.worker_pid())?;
                match state.validate_observed(self.store.definition(), &observed) {
                    Ok(verified) => {
                        match self.exchange(
                            &verified.pipe_name,
                            &verified.state,
                            &request,
                            deadline,
                        ) {
                            Ok(response) => return Ok(response),
                            Err(error) if is_restartable_connect_failure(&error) => {
                                if self.limits.terminate_stale_worker {
                                    terminate_verified(&verified.state)?;
                                }
                                self.clear_state()?;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(StateProblem::InvalidState | StateProblem::PluginMismatch) => {
                        self.clear_state()?;
                    }
                    Err(
                        StateProblem::ProcessExited
                        | StateProblem::ProcessIdMismatch
                        | StateProblem::ImageMismatch
                        | StateProblem::CreationTimeMismatch,
                    ) => {
                        self.clear_state()?;
                    }
                }
            }
            Err(error) if state_error_is_restartable(&error) => self.clear_state()?,
            Err(error) => return Err(WorkerError::State(error)),
        }

        self.start_and_exchange(&request, deadline)
    }

    fn start_and_exchange(
        &self,
        request: &Request,
        deadline: Instant,
    ) -> Result<WorkerResponse, WorkerError> {
        let definition = self.store.definition();
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|error| {
            WorkerError::Process(io::Error::other(format!(
                "secure worker nonce generation failed: {error}"
            )))
        })?;
        let pipe_name =
            PluginPipeName::new(definition.plugin_id(), nonce).map_err(WorkerError::Peer)?;
        let mut child = spawn_worker(definition, nonce)?;
        let startup_deadline = capped_deadline(deadline, self.limits.startup_timeout);
        let observed = loop {
            match observe_process(child.id()) {
                Ok(observed) if observed.alive && observed.start_time_100ns != 0 => break observed,
                Ok(_) if Instant::now() >= startup_deadline => {
                    stop_child(&mut child);
                    return Err(WorkerError::Timeout(WorkerStage::Startup));
                }
                Ok(_) => {}
                Err(error) => {
                    stop_child(&mut child);
                    return Err(error);
                }
            }
            let now = Instant::now();
            if now >= startup_deadline {
                stop_child(&mut child);
                return Err(WorkerError::Timeout(WorkerStage::Startup));
            }
            thread::sleep(Duration::from_millis(25).min(startup_deadline - now));
        };
        let state = match RuntimeState::new(
            definition,
            nonce,
            &pipe_name,
            observed.process_id,
            observed.start_time_100ns,
        ) {
            Ok(state) => state,
            Err(error) => {
                stop_child(&mut child);
                return Err(error.into());
            }
        };
        if let Err(error) = self.store.save(&state) {
            stop_child(&mut child);
            return Err(error.into());
        }
        match self.exchange(&pipe_name, &state, request, deadline) {
            Ok(response) => Ok(response),
            Err(error @ WorkerError::WorkerRpc { .. }) => Err(error),
            Err(error) => {
                let cleanup = self.store.remove();
                stop_child(&mut child);
                cleanup.map_err(WorkerError::State)?;
                Err(error)
            }
        }
    }

    fn exchange(
        &self,
        pipe_name: &PluginPipeName,
        state: &RuntimeState,
        request: &Request,
        deadline: Instant,
    ) -> Result<WorkerResponse, WorkerError> {
        let connect_deadline = capped_deadline(deadline, self.limits.connect_timeout);
        let expected = ExpectedPeer::new(state.worker_pid(), PathBuf::from(state.worker_image()))
            .map_err(WorkerError::Peer)?;
        let mut client = None;
        let attempts = usize::from(self.limits.connect_attempts.clamp(1, MAX_CONNECT_ATTEMPTS));
        for attempt in 0..attempts {
            let now = Instant::now();
            if now >= connect_deadline {
                return Err(WorkerError::Timeout(WorkerStage::Connect));
            }
            let remaining_attempts = attempts - attempt;
            let attempt_deadline = now + (connect_deadline - now) / remaining_attempts as u32;
            match NamedPipeClient::connect_verified(pipe_name, &expected, attempt_deadline)
                .map_err(map_connect_error)
            {
                Ok(connected) => {
                    client = Some(connected);
                    break;
                }
                Err(error)
                    if attempt + 1 < attempts
                        && Instant::now() < connect_deadline
                        && is_connect_retry(&error) => {}
                Err(error) => return Err(error),
            }
        }
        let client = client.ok_or(WorkerError::Timeout(WorkerStage::Connect))?;
        if Instant::now() >= deadline {
            return Err(WorkerError::Timeout(WorkerStage::Request));
        }
        client
            .write_request(request)
            .map_err(WorkerError::Request)?;
        let response = client
            .read_response_for(request, deadline)
            .map_err(map_response_error)?;
        response_result(response, &request.command)
    }

    fn clear_state(&self) -> Result<(), WorkerError> {
        self.store.remove().map_err(WorkerError::State)
    }
}

impl PluginRouter for WorkerSupervisor {
    fn invoke(
        &self,
        plugin_id: &str,
        command: &str,
        payload: Value,
        deadline: Instant,
    ) -> Result<Value, String> {
        if plugin_id != self.store.definition().plugin_id() {
            return Err("worker plugin identity does not match".into());
        }
        WorkerSupervisor::invoke(self, command, payload, deadline)
            .map(|response| response.result)
            .map_err(|error| error.to_string())
    }

    fn shutdown(&self) -> Result<(), String> {
        WorkerSupervisor::shutdown(self).map_err(|error| error.to_string())
    }
}

impl WorkerSupervisor {
    pub fn shutdown(&self) -> Result<(), WorkerError> {
        let _gate = self
            .gate
            .lock()
            .map_err(|_| WorkerError::RegistryUnavailable)?;
        let state = match self.store.load() {
            Ok(state) => state,
            Err(StateError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(StateError::InvalidState(_)) | Err(StateError::Json(_)) => {
                return self.clear_state();
            }
            Err(error) => return Err(error.into()),
        };
        let observed = observe_process(state.worker_pid())?;
        match state.validate_observed(self.store.definition(), &observed) {
            Ok(verified) => {
                if verified.state.worker_pid() != 0 {
                    terminate_verified(&verified.state)?;
                }
            }
            Err(StateProblem::ProcessExited) => {}
            Err(
                StateProblem::ProcessIdMismatch
                | StateProblem::ImageMismatch
                | StateProblem::CreationTimeMismatch,
            ) => {
                return Err(WorkerError::Process(io::Error::other(
                    "worker process identity changed during shutdown",
                )));
            }
            Err(StateProblem::InvalidState | StateProblem::PluginMismatch) => {
                return self.clear_state();
            }
        }
        self.clear_state()
    }
}

fn spawn_worker(definition: &WorkerDefinition, nonce: [u8; 16]) -> Result<Child, WorkerError> {
    ensure_runnable_image(definition.worker_image(), "worker image")?;
    ensure_runnable_image(definition.host_image(), "host image")?;
    let nonce = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut command = Command::new(definition.worker_image());
    command
        .arg("--data-root")
        .arg(definition.user_data_root())
        .arg("--ipc-plugin")
        .arg(definition.plugin_id())
        .arg("--ipc-nonce")
        .arg(nonce)
        .arg("--host-image")
        .arg(definition.host_image())
        .current_dir(
            definition
                .worker_image()
                .parent()
                .ok_or_else(|| WorkerError::Spawn(io::Error::other("worker path has no parent")))?,
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command.spawn().map_err(WorkerError::Spawn)
}

fn build_request(
    plugin_id: &str,
    command: &str,
    payload: Value,
    deadline: Instant,
) -> Result<Request, WorkerError> {
    let request = Request {
        protocol: PROTOCOL_VERSION,
        request_id: request_id()?,
        plugin_id: plugin_id.to_owned(),
        command: command.to_owned(),
        deadline_unix_ms: instant_to_unix_millis(deadline),
        payload,
    };
    request
        .validate(plugin_id, unix_millis())
        .map_err(|error| match error {
            ProtocolError::DeadlineExceeded | ProtocolError::DeadlineTooFar => {
                WorkerError::Timeout(WorkerStage::Request)
            }
            error => WorkerError::Protocol(IpcError::Protocol(error)),
        })?;
    Ok(request)
}

fn response_result(response: Response, command: &str) -> Result<WorkerResponse, WorkerError> {
    match response.result {
        ResponseResult::Ok(result) => Ok(WorkerResponse {
            plugin_id: response.plugin_id,
            command: command.to_owned(),
            result,
        }),
        ResponseResult::Err(error) => Err(WorkerError::WorkerRpc {
            code: error.code,
            message: error.message,
        }),
    }
}

fn is_connect_retry(error: &WorkerError) -> bool {
    matches!(
        error,
        WorkerError::Timeout(WorkerStage::Connect) | WorkerError::Connect(IpcError::Disconnected)
    )
}

fn is_restartable_connect_failure(error: &WorkerError) -> bool {
    matches!(error, WorkerError::Timeout(WorkerStage::Connect))
        || matches!(
            error,
            WorkerError::Connect(IpcError::Disconnected)
                | WorkerError::Peer(IpcError::PeerMismatch(PeerField::ProcessAlive))
        )
}

fn state_error_is_restartable(error: &StateError) -> bool {
    match error {
        StateError::Json(_) | StateError::InvalidState(_) => true,
        StateError::Io(error) => error.kind() == io::ErrorKind::NotFound,
        StateError::InvalidDefinition(_) => false,
    }
}

fn map_connect_error(error: IpcError) -> WorkerError {
    match error {
        IpcError::PeerMismatch(_) => WorkerError::Peer(error),
        IpcError::Timeout(TimeoutStage::Connect) => WorkerError::Timeout(WorkerStage::Connect),
        IpcError::Timeout(TimeoutStage::Read | TimeoutStage::Accept | TimeoutStage::Write) => {
            WorkerError::Timeout(WorkerStage::Response)
        }
        error => WorkerError::Connect(error),
    }
}

fn map_response_error(error: IpcError) -> WorkerError {
    match error {
        IpcError::Timeout(_) => WorkerError::Timeout(WorkerStage::Response),
        error => WorkerError::Response(error),
    }
}

fn capped_deadline(requested: Instant, maximum: Duration) -> Instant {
    requested.min(Instant::now() + bounded_timeout(maximum))
}

fn bounded_timeout(value: Duration) -> Duration {
    value.clamp(Duration::from_millis(1), MAX_OPERATION_TIMEOUT)
}

fn request_id() -> Result<String, WorkerError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        WorkerError::Process(io::Error::other(format!(
            "secure request ID generation failed: {error}"
        )))
    })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn instant_to_unix_millis(deadline: Instant) -> u64 {
    unix_millis()
        .saturating_add(
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64,
        )
        .min(unix_millis().saturating_add(MAX_DEADLINE_AHEAD_MS))
}

fn observe_process(process_id: u32) -> Result<ObservedWorker, WorkerError> {
    if process_id == 0 {
        return Err(WorkerError::Process(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker process ID is zero",
        )));
    }
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            process_id,
        )
    };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(ObservedWorker {
                process_id,
                alive: false,
                image: PathBuf::new(),
                start_time_100ns: 0,
            });
        }
        return Err(WorkerError::Process(error));
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let alive = match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => true,
        WAIT_OBJECT_0 => false,
        WAIT_FAILED => return Err(WorkerError::Process(io::Error::last_os_error())),
        _ => {
            return Err(WorkerError::Process(io::Error::other(
                "unexpected worker process wait result",
            )));
        }
    };
    let (creation, _, _, _) = process_times(process.as_raw_handle())?;
    let image = process_image(process.as_raw_handle())?;
    Ok(ObservedWorker {
        process_id,
        alive,
        image,
        start_time_100ns: creation,
    })
}

#[cfg(test)]
pub(crate) fn observed_process_for_test(process_id: u32) -> Result<(bool, PathBuf, u64), String> {
    observe_process(process_id)
        .map(|observed| (observed.alive, observed.image, observed.start_time_100ns))
        .map_err(|error| error.to_string())
}

fn process_times(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Result<(u64, u64, u64, u64), WorkerError> {
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
    );
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(WorkerError::Process(io::Error::last_os_error()));
    }
    Ok((
        filetime_ticks(creation),
        filetime_ticks(exit),
        filetime_ticks(kernel),
        filetime_ticks(user),
    ))
}

fn filetime_ticks(value: FILETIME) -> u64 {
    ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
}

fn process_image(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<PathBuf, WorkerError> {
    use std::os::windows::ffi::OsStringExt;

    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) } == 0 {
        return Err(WorkerError::Process(io::Error::last_os_error()));
    }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
}

fn terminate_verified(state: &RuntimeState) -> Result<(), WorkerError> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            state.worker_pid(),
        )
    };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(())
        } else {
            Err(WorkerError::Process(error))
        };
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => return Ok(()),
        WAIT_TIMEOUT => {}
        WAIT_FAILED => return Err(WorkerError::Process(io::Error::last_os_error())),
        _ => {
            return Err(WorkerError::Process(io::Error::other(
                "unexpected worker process wait result",
            )));
        }
    }
    let (creation, _, _, _) = process_times(process.as_raw_handle())?;
    let image = process_image(process.as_raw_handle())?;
    if creation != state.worker_start_time_100ns()
        || !same_path_ignore_ascii_case(&image, Path::new(state.worker_image()))
    {
        return Ok(());
    }
    if unsafe { TerminateProcess(process.as_raw_handle(), 1) } == 0 {
        return Err(WorkerError::Process(io::Error::last_os_error()));
    }
    let _ = unsafe { WaitForSingleObject(process.as_raw_handle(), 2_000) };
    Ok(())
}

fn ensure_runnable_image(path: &Path, label: &'static str) -> Result<(), WorkerError> {
    if !path.is_absolute() {
        return Err(WorkerError::Process(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} path must be absolute"),
        )));
    }
    let metadata = fs::symlink_metadata(path).map_err(WorkerError::Process)?;
    #[cfg(windows)]
    let is_reparse = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let is_reparse = metadata.file_type().is_symlink();
    if !metadata.is_file() || is_reparse {
        return Err(WorkerError::Process(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must be a regular file"),
        )));
    }
    Ok(())
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn same_path_ignore_ascii_case(left: &Path, right: &Path) -> bool {
    left.to_str()
        .zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyrix_plugin_ipc::ResponseField;
    use veyrix_plugin_protocol::MAX_DEADLINE_AHEAD_MS;

    #[test]
    fn request_deadlines_are_host_owned_and_capped() {
        let far = Instant::now() + Duration::from_secs(300);
        let capped = capped_deadline(far, Duration::from_secs(5));
        assert!(capped <= Instant::now() + Duration::from_secs(5));
        let milliseconds = instant_to_unix_millis(far);
        assert!(milliseconds <= unix_millis() + MAX_DEADLINE_AHEAD_MS);
    }

    #[test]
    fn worker_response_preserves_plugin_identity() {
        let request = Request {
            protocol: PROTOCOL_VERSION,
            request_id: "request-1".into(),
            plugin_id: "official.traffic-monitor".into(),
            command: "traffic.snapshot".into(),
            deadline_unix_ms: unix_millis() + 1_000,
            payload: Value::Null,
        };
        let response = Response::ok(&request, serde_json::json!({"ok": true}));
        let mapped = response_result(response, "traffic.snapshot").unwrap();
        assert_eq!(mapped.plugin_id, "official.traffic-monitor");
        assert_eq!(mapped.command, "traffic.snapshot");
        assert_eq!(mapped.result["ok"], true);
    }

    #[test]
    fn peer_and_timeout_errors_have_stable_categories() {
        assert!(matches!(
            map_connect_error(IpcError::Timeout(TimeoutStage::Connect)),
            WorkerError::Timeout(WorkerStage::Connect)
        ));
        assert!(matches!(
            map_connect_error(IpcError::PeerMismatch(PeerField::Image)),
            WorkerError::Peer(IpcError::PeerMismatch(PeerField::Image))
        ));
        assert!(matches!(
            map_response_error(IpcError::Timeout(TimeoutStage::Read)),
            WorkerError::Timeout(WorkerStage::Response)
        ));
        assert!(is_restartable_connect_failure(&WorkerError::Timeout(
            WorkerStage::Connect
        )));
        assert!(!is_restartable_connect_failure(&WorkerError::Response(
            IpcError::Timeout(TimeoutStage::Read)
        )));
        assert!(!is_restartable_connect_failure(&WorkerError::Request(
            IpcError::Disconnected
        )));
    }

    #[test]
    fn request_validation_maps_deadline_and_protocol_failures() {
        let now = Instant::now();
        assert!(matches!(
            build_request(
                "official.traffic-monitor",
                "traffic.snapshot",
                Value::Null,
                now - Duration::from_secs(1),
            ),
            Err(WorkerError::Timeout(WorkerStage::Request))
        ));
        assert!(matches!(
            build_request(
                "official.traffic-monitor",
                "invalid command",
                Value::Null,
                now + Duration::from_secs(1),
            ),
            Err(WorkerError::Protocol(IpcError::Protocol(
                ProtocolError::InvalidRequest
            )))
        ));
    }

    #[test]
    fn only_restartable_pre_request_failures_trigger_a_worker_restart() {
        assert!(is_restartable_connect_failure(&WorkerError::Connect(
            IpcError::Disconnected
        )));
        assert!(is_restartable_connect_failure(&WorkerError::Peer(
            IpcError::PeerMismatch(PeerField::ProcessAlive)
        )));
        assert!(!is_restartable_connect_failure(&WorkerError::Peer(
            IpcError::PeerMismatch(PeerField::Image)
        )));
        assert!(!is_restartable_connect_failure(&WorkerError::Protocol(
            IpcError::ResponseMismatch(ResponseField::PluginId)
        )));
    }

    #[test]
    fn only_missing_or_corrupt_state_is_restartable() {
        assert!(state_error_is_restartable(&StateError::Io(
            io::Error::from(io::ErrorKind::NotFound)
        )));
        assert!(state_error_is_restartable(&StateError::InvalidState(
            "worker state schema is invalid"
        )));
        let json = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        assert!(state_error_is_restartable(&StateError::Json(json)));
        assert!(!state_error_is_restartable(&StateError::Io(
            io::Error::from(io::ErrorKind::PermissionDenied)
        )));
        assert!(!state_error_is_restartable(&StateError::InvalidDefinition(
            "runtime root"
        )));
    }

    #[test]
    fn configured_timeouts_are_bounded_and_never_zero() {
        assert_eq!(bounded_timeout(Duration::ZERO), Duration::from_millis(1));
        assert_eq!(
            bounded_timeout(MAX_OPERATION_TIMEOUT * 2),
            MAX_OPERATION_TIMEOUT
        );

        let requested = Instant::now() + Duration::from_secs(300);
        let capped = capped_deadline(requested, Duration::ZERO);
        assert!(capped <= Instant::now() + Duration::from_millis(1));
    }

    #[test]
    fn plugin_router_rejects_a_different_plugin_before_worker_access() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-worker-router-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let current = std::env::current_exe().unwrap();
        let definition =
            WorkerDefinition::new("official.traffic-monitor", current.clone(), current, root)
                .unwrap();
        let supervisor = WorkerSupervisor::new(definition, WorkerLimits::default());

        let error = PluginRouter::invoke(
            &supervisor,
            "official.other-plugin",
            "traffic.snapshot",
            Value::Null,
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(error, "worker plugin identity does not match");
    }
}
