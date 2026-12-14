use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::PluginPipeName;
use veyrix_plugin_protocol::valid_plugin_id;

const STATE_SCHEMA: u16 = 1;
const STATE_FILE_NAME: &str = "worker.json";
const RUNTIME_DIRECTORY_NAME: &str = "runtime";
const MAX_STATE_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone)]
pub struct WorkerDefinition {
    plugin_id: String,
    worker_image: PathBuf,
    host_image: PathBuf,
    user_data_root: PathBuf,
}

impl WorkerDefinition {
    pub fn new(
        plugin_id: impl Into<String>,
        worker_image: impl Into<PathBuf>,
        host_image: impl Into<PathBuf>,
        user_data_root: impl Into<PathBuf>,
    ) -> Result<Self, StateError> {
        let plugin_id = plugin_id.into();
        if !valid_plugin_id(&plugin_id) {
            return Err(StateError::InvalidDefinition("invalid plugin identifier"));
        }
        let worker_image = absolute_regular_file(worker_image.into())?;
        let host_image = absolute_regular_file(host_image.into())?;
        let user_data_root = std::path::absolute(user_data_root.into())
            .map_err(|_| StateError::InvalidDefinition("data root must be absolute"))?;
        Ok(Self {
            plugin_id,
            worker_image,
            host_image,
            user_data_root,
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn worker_image(&self) -> &Path {
        &self.worker_image
    }

    pub fn host_image(&self) -> &Path {
        &self.host_image
    }

    pub fn user_data_root(&self) -> &Path {
        &self.user_data_root
    }

    pub fn runtime_directory(&self) -> PathBuf {
        self.runtime_root()
            .join(encoded_plugin_component(&self.plugin_id))
    }

    fn runtime_root(&self) -> PathBuf {
        self.user_data_root.join(RUNTIME_DIRECTORY_NAME)
    }

    pub fn state_path(&self) -> PathBuf {
        self.runtime_directory().join(STATE_FILE_NAME)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeState {
    schema: u16,
    plugin_id: String,
    nonce: String,
    endpoint: String,
    worker_pid: u32,
    worker_image: String,
    worker_start_time_100ns: u64,
}

impl RuntimeState {
    pub fn new(
        definition: &WorkerDefinition,
        nonce: [u8; 16],
        endpoint: &PluginPipeName,
        worker_pid: u32,
        worker_start_time_100ns: u64,
    ) -> Result<Self, StateError> {
        if worker_pid == 0 || worker_start_time_100ns == 0 {
            return Err(StateError::InvalidState("worker identity is incomplete"));
        }
        let state = Self {
            schema: STATE_SCHEMA,
            plugin_id: definition.plugin_id().to_owned(),
            nonce: encode_hex(&nonce),
            endpoint: endpoint.as_str().to_owned(),
            worker_pid,
            worker_image: definition
                .worker_image()
                .to_str()
                .ok_or(StateError::InvalidDefinition("worker image is not Unicode"))?
                .to_owned(),
            worker_start_time_100ns,
        };
        state.validate_shape()?;
        Ok(state)
    }

    pub fn worker_pid(&self) -> u32 {
        self.worker_pid
    }

    pub fn worker_image(&self) -> &str {
        &self.worker_image
    }

    pub fn worker_start_time_100ns(&self) -> u64 {
        self.worker_start_time_100ns
    }

    pub fn pipe_name(&self) -> Result<PluginPipeName, StateError> {
        self.validate_shape()?;
        let nonce =
            decode_hex(&self.nonce).ok_or(StateError::InvalidState("worker nonce is invalid"))?;
        let name = PluginPipeName::new(&self.plugin_id, nonce)
            .map_err(|_| StateError::InvalidState("worker endpoint is invalid"))?;
        if name.as_str() != self.endpoint {
            return Err(StateError::InvalidState(
                "worker endpoint does not match its nonce",
            ));
        }
        Ok(name)
    }

    pub fn validate_observed(
        &self,
        definition: &WorkerDefinition,
        observed: &ObservedWorker,
    ) -> Result<VerifiedRuntime, StateProblem> {
        self.validate_shape()
            .map_err(|_| StateProblem::InvalidState)?;
        if self.plugin_id != definition.plugin_id() {
            return Err(StateProblem::PluginMismatch);
        }
        if !observed.alive {
            return Err(StateProblem::ProcessExited);
        }
        if observed.process_id != self.worker_pid {
            return Err(StateProblem::ProcessIdMismatch);
        }
        if !same_path_ignore_ascii_case(&observed.image, Path::new(&self.worker_image)) {
            return Err(StateProblem::ImageMismatch);
        }
        if !same_path_ignore_ascii_case(&observed.image, definition.worker_image()) {
            return Err(StateProblem::ImageMismatch);
        }
        if observed.start_time_100ns != self.worker_start_time_100ns {
            return Err(StateProblem::CreationTimeMismatch);
        }
        Ok(VerifiedRuntime {
            state: self.clone(),
            pipe_name: self.pipe_name().map_err(|_| StateProblem::InvalidState)?,
        })
    }

    fn validate_shape(&self) -> Result<(), StateError> {
        if self.schema != STATE_SCHEMA
            || !valid_plugin_id(&self.plugin_id)
            || decode_hex(&self.nonce).is_none()
            || self.worker_pid == 0
            || self.worker_start_time_100ns == 0
            || self.endpoint.is_empty()
            || self.endpoint.len() > 256
            || self.worker_image.is_empty()
            || self.worker_image.len() > 4096
            || !Path::new(&self.worker_image).is_absolute()
        {
            return Err(StateError::InvalidState("worker state schema is invalid"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedWorker {
    pub process_id: u32,
    pub alive: bool,
    pub image: PathBuf,
    pub start_time_100ns: u64,
}

#[derive(Debug, Clone)]
pub struct VerifiedRuntime {
    pub state: RuntimeState,
    pub pipe_name: PluginPipeName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateProblem {
    InvalidState,
    PluginMismatch,
    ProcessExited,
    ProcessIdMismatch,
    ImageMismatch,
    CreationTimeMismatch,
}

#[derive(Debug)]
pub enum StateError {
    InvalidDefinition(&'static str),
    InvalidState(&'static str),
    Io(io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDefinition(message) | Self::InvalidState(message) => {
                formatter.write_str(message)
            }
            Self::Io(error) => write!(formatter, "worker state I/O failed: {error}"),
            Self::Json(error) => write!(formatter, "worker state encoding failed: {error}"),
        }
    }
}

impl std::error::Error for StateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for StateError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StateError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub struct StateStore {
    definition: WorkerDefinition,
}

impl StateStore {
    pub fn new(definition: WorkerDefinition) -> Self {
        Self { definition }
    }

    pub fn load(&self) -> Result<RuntimeState, StateError> {
        ensure_runtime_directory(&self.definition)?;
        let path = self.definition.state_path();
        let mut file = open_state_file(&path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_STATE_BYTES || is_reparse_point(&metadata) {
            return Err(StateError::InvalidState("worker state path is unsafe"));
        }
        ensure_private_path(self.definition.state_path().as_path())?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        Read::by_ref(&mut file)
            .take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(StateError::InvalidState("worker state is too large"));
        }
        let state: RuntimeState = serde_json::from_slice(&bytes)?;
        state.validate_shape()?;
        self.validate_ownership(&state)?;
        state.pipe_name()?;
        Ok(state)
    }

    pub fn save(&self, state: &RuntimeState) -> Result<(), StateError> {
        state.validate_shape()?;
        self.validate_ownership(state)?;
        state.pipe_name()?;
        ensure_runtime_directory(&self.definition)?;
        let bytes = serde_json::to_vec(state)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(StateError::InvalidState("worker state is too large"));
        }
        let destination = self.definition.state_path();
        if fs::symlink_metadata(&destination).is_ok_and(|metadata| is_reparse_point(&metadata)) {
            return Err(StateError::InvalidState(
                "worker state path is a reparse point",
            ));
        }
        let temporary = destination.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let result = (|| {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            ensure_private_path(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            replace_file(&temporary, &destination)?;
            sync_parent_directory(&self.definition.runtime_directory())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    pub fn remove(&self) -> Result<(), StateError> {
        ensure_runtime_directory(&self.definition)?;
        let path = self.definition.state_path();
        match fs::symlink_metadata(&path) {
            Ok(metadata) if is_reparse_point(&metadata) => {
                return Err(StateError::InvalidState(
                    "worker state path is a reparse point",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn definition(&self) -> &WorkerDefinition {
        &self.definition
    }

    fn validate_ownership(&self, state: &RuntimeState) -> Result<(), StateError> {
        if state.plugin_id != self.definition.plugin_id()
            || !same_path_ignore_ascii_case(
                Path::new(&state.worker_image),
                self.definition.worker_image(),
            )
        {
            return Err(StateError::InvalidState(
                "worker state belongs to another plugin definition",
            ));
        }
        Ok(())
    }
}

fn absolute_regular_file(path: PathBuf) -> Result<PathBuf, StateError> {
    let path = std::path::absolute(path)
        .map_err(|_| StateError::InvalidDefinition("executable path must be absolute"))?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|_| StateError::InvalidDefinition("executable path is unavailable"))?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(StateError::InvalidDefinition(
            "executable must be a regular file",
        ));
    }
    Ok(path)
}

fn open_state_file(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

fn same_path_ignore_ascii_case(left: &Path, right: &Path) -> bool {
    left.to_str()
        .zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn encoded_plugin_component(plugin_id: &str) -> String {
    let mut output = String::with_capacity(7 + plugin_id.len() * 2);
    output.push_str("plugin-");
    for byte in plugin_id.bytes() {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn decode_hex(value: &str) -> Option<[u8; 16]> {
    let bytes = value.as_bytes();
    if bytes.len() != 32 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut nonce = [0u8; 16];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        nonce[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(nonce)
}

fn nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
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
    let ok = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn sync_parent_directory(path: &Path) -> io::Result<()> {
    let _ = path;
    Ok(())
}

#[cfg(not(windows))]
fn sync_parent_directory(path: &Path) -> io::Result<()> {
    OpenOptions::new().read(true).open(path)?.sync_all()
}

#[cfg(windows)]
fn ensure_private_directory(path: &Path) -> Result<(), StateError> {
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(StateError::InvalidState(
            "worker runtime directory is unsafe",
        ));
    }
    ensure_private_path(path)
}

fn ensure_runtime_directory(definition: &WorkerDefinition) -> Result<(), StateError> {
    fs::create_dir_all(definition.user_data_root())?;
    ensure_normal_directory(definition.user_data_root(), "data root")?;
    let runtime_root = definition.runtime_root();
    fs::create_dir_all(&runtime_root)?;
    ensure_normal_directory(&runtime_root, "runtime root")?;
    ensure_private_directory(&definition.runtime_directory())
}

fn ensure_normal_directory(path: &Path, label: &'static str) -> Result<(), StateError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(StateError::InvalidDefinition(label));
    }
    Ok(())
}

#[cfg(windows)]
fn ensure_private_path(path: &Path) -> Result<(), StateError> {
    use std::{
        ffi::OsStr,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
            SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut token_raw = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token_raw) };
    let mut token_length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            null_mut(),
            0,
            &mut token_length,
        );
    }
    if !(size_of::<TOKEN_USER>() as u32..=64 * 1024).contains(&token_length) {
        return Err(StateError::InvalidState(
            "current user token is unavailable",
        ));
    }
    let mut storage = vec![0usize; (token_length as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            token_length,
            &mut token_length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let sid = unsafe { (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut sid_text = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_text) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut sid_len = 0;
    while unsafe { *sid_text.add(sid_len) } != 0 {
        sid_len += 1;
    }
    let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(sid_text, sid_len) })
        .map_err(|_| StateError::InvalidState("current user SID is invalid"))?;
    unsafe {
        LocalFree(sid_text.cast());
    }

    let sddl = private_acl(&sid);
    let wide_sddl = OsStr::new(&sddl)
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
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        SetFileSecurityW(
            path.as_ptr(),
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

#[cfg(windows)]
fn private_acl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")
}

#[cfg(not(windows))]
fn ensure_private_directory(path: &Path) -> Result<(), StateError> {
    fs::create_dir_all(path)?;
    Ok(())
}

#[cfg(not(windows))]
fn ensure_private_path(_path: &Path) -> Result<(), StateError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn definition(root: &Path) -> WorkerDefinition {
        WorkerDefinition::new(
            "official.traffic-monitor",
            std::env::current_exe().unwrap(),
            std::env::current_exe().unwrap(),
            root,
        )
        .unwrap()
    }

    #[test]
    fn runtime_state_round_trips_and_binds_endpoint_to_nonce() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-worker-state-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let definition = definition(&root);
        let nonce = [7u8; 16];
        let pipe = PluginPipeName::new(definition.plugin_id(), nonce).unwrap();
        let state = RuntimeState::new(&definition, nonce, &pipe, 42, 99).unwrap();
        let store = StateStore::new(definition.clone());

        store.save(&state).unwrap();
        let loaded = store.load().unwrap();

        assert_eq!(loaded, state);
        assert_eq!(loaded.pipe_name().unwrap().as_str(), pipe.as_str());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn atomic_save_replaces_the_previous_state_without_leaving_temporary_files() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-worker-atomic-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let definition = definition(&root);
        let store = StateStore::new(definition.clone());
        let first_pipe = PluginPipeName::new(definition.plugin_id(), [5; 16]).unwrap();
        let first = RuntimeState::new(&definition, [5; 16], &first_pipe, 41, 90).unwrap();
        let second_pipe = PluginPipeName::new(definition.plugin_id(), [6; 16]).unwrap();
        let second = RuntimeState::new(&definition, [6; 16], &second_pipe, 42, 91).unwrap();

        store.save(&first).unwrap();
        store.save(&second).unwrap();

        assert_eq!(store.load().unwrap(), second);
        let names = fs::read_dir(definition.runtime_directory())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec![std::ffi::OsString::from("worker.json")]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn each_plugin_gets_a_distinct_runtime_directory_and_state_file() {
        let root = std::env::temp_dir();
        let current = std::env::current_exe().unwrap();
        let traffic = WorkerDefinition::new(
            "official.traffic-monitor",
            current.clone(),
            current.clone(),
            &root,
        )
        .unwrap();
        let other = WorkerDefinition::new("official.other-plugin", current.clone(), current, &root)
            .unwrap();

        assert_ne!(traffic.runtime_directory(), other.runtime_directory());
        assert_ne!(traffic.state_path(), other.state_path());
        assert_eq!(
            traffic.runtime_directory().file_name().unwrap(),
            "plugin-6f6666696369616c2e747261666669632d6d6f6e69746f72"
        );
        assert_eq!(
            other.runtime_directory().file_name().unwrap(),
            "plugin-6f6666696369616c2e6f746865722d706c7567696e"
        );
    }

    #[test]
    fn windows_device_names_are_encoded_out_of_runtime_paths() {
        let current = std::env::current_exe().unwrap();
        let definition =
            WorkerDefinition::new("con.plugin", current.clone(), current, std::env::temp_dir())
                .unwrap();

        assert_eq!(
            definition.runtime_directory().file_name().unwrap(),
            "plugin-636f6e2e706c7567696e"
        );
    }

    #[test]
    fn endpoint_tampering_is_rejected() {
        let root = std::env::temp_dir();
        let definition = definition(&root);
        let pipe = PluginPipeName::new(definition.plugin_id(), [1; 16]).unwrap();
        let mut state = RuntimeState::new(&definition, [1; 16], &pipe, 42, 99).unwrap();
        state.endpoint.push('x');

        assert!(matches!(
            state.pipe_name(),
            Err(StateError::InvalidState(
                "worker endpoint does not match its nonce"
            ))
        ));
    }

    #[test]
    fn observed_identity_distinguishes_each_stale_reason() {
        let root = std::env::temp_dir();
        let definition = definition(&root);
        let pipe = PluginPipeName::new(definition.plugin_id(), [2; 16]).unwrap();
        let state = RuntimeState::new(&definition, [2; 16], &pipe, 42, 99).unwrap();
        let current = std::env::current_exe().unwrap();
        let observed = ObservedWorker {
            process_id: 42,
            alive: true,
            image: current.clone(),
            start_time_100ns: 99,
        };
        assert!(state.validate_observed(&definition, &observed).is_ok());

        let mut exited = observed.clone();
        exited.alive = false;
        assert_eq!(
            state.validate_observed(&definition, &exited).unwrap_err(),
            StateProblem::ProcessExited
        );

        let mut wrong_pid = observed.clone();
        wrong_pid.process_id += 1;
        assert_eq!(
            state
                .validate_observed(&definition, &wrong_pid)
                .unwrap_err(),
            StateProblem::ProcessIdMismatch
        );

        let mut wrong_image = observed.clone();
        wrong_image.image = PathBuf::from(r"C:\Windows\explorer.exe");
        assert_eq!(
            state
                .validate_observed(&definition, &wrong_image)
                .unwrap_err(),
            StateProblem::ImageMismatch
        );

        let mut reused_pid = observed;
        reused_pid.start_time_100ns += 1;
        assert_eq!(
            state
                .validate_observed(&definition, &reused_pid)
                .unwrap_err(),
            StateProblem::CreationTimeMismatch
        );

        let current = std::env::current_exe().unwrap();
        let other_plugin =
            WorkerDefinition::new("official.other-plugin", current.clone(), current, &root)
                .unwrap();
        let observed = ObservedWorker {
            process_id: 42,
            alive: true,
            image: std::env::current_exe().unwrap(),
            start_time_100ns: 99,
        };
        assert_eq!(
            state
                .validate_observed(&other_plugin, &observed)
                .unwrap_err(),
            StateProblem::PluginMismatch
        );
    }

    #[test]
    fn state_rejects_missing_absolute_image_and_malformed_nonce() {
        let root = std::env::temp_dir();
        let definition = definition(&root);
        let pipe = PluginPipeName::new(definition.plugin_id(), [3; 16]).unwrap();
        let mut state = RuntimeState::new(&definition, [3; 16], &pipe, 42, 99).unwrap();

        state.worker_image = "relative-worker.exe".into();
        assert!(matches!(
            state.validate_shape(),
            Err(StateError::InvalidState("worker state schema is invalid"))
        ));

        state.worker_image = definition.worker_image().to_string_lossy().into_owned();
        state.nonce = "not-a-nonce".into();
        assert!(matches!(
            state.validate_shape(),
            Err(StateError::InvalidState("worker state schema is invalid"))
        ));
    }

    #[test]
    fn state_store_rejects_oversized_json_without_replacing_previous_state() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-worker-oversize-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let definition = definition(&root);
        let store = StateStore::new(definition.clone());
        ensure_runtime_directory(&definition).unwrap();
        fs::write(
            definition.state_path(),
            vec![b' '; MAX_STATE_BYTES as usize + 1],
        )
        .unwrap();

        assert!(matches!(
            store.load(),
            Err(StateError::InvalidState("worker state path is unsafe"))
        ));
        store.remove().unwrap();
        assert!(!definition.state_path().exists());
        std::thread::sleep(Duration::from_millis(10));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn state_store_binds_state_to_the_current_plugin_and_image() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-worker-ownership-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let current = std::env::current_exe().unwrap();
        let traffic = WorkerDefinition::new(
            "official.traffic-monitor",
            current.clone(),
            current.clone(),
            &root,
        )
        .unwrap();
        let other = WorkerDefinition::new("official.other-plugin", current.clone(), current, &root)
            .unwrap();
        let pipe = PluginPipeName::new(&traffic.plugin_id, [4; 16]).unwrap();
        let state = RuntimeState::new(&traffic, [4; 16], &pipe, 42, 99).unwrap();
        let other_store = StateStore::new(other);

        assert!(matches!(
            other_store.save(&state),
            Err(StateError::InvalidState(
                "worker state belongs to another plugin definition"
            ))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn private_acl_grants_only_current_user_and_system_full_control() {
        assert_eq!(
            private_acl("S-1-5-21-1-2-3-1001"),
            "D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;SY)"
        );
    }
}
