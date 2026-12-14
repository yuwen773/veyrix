use std::{
    collections::HashMap,
    error::Error,
    fmt,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use super::{LeaseToken, PluginId, PluginIdError, WebviewLabel, is_plugin_webview_label};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseLifecycleState {
    Active,
    #[allow(dead_code)]
    Suspended,
    #[allow(dead_code)]
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseHandle {
    plugin_id: PluginId,
    webview_label: WebviewLabel,
    token: LeaseToken,
    expires_at: Instant,
}

impl LeaseHandle {
    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    pub fn webview_label(&self) -> &WebviewLabel {
        &self.webview_label
    }

    pub fn token(&self) -> &LeaseToken {
        &self.token
    }

    #[cfg(test)]
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPlugin {
    plugin_id: PluginId,
    webview_label: WebviewLabel,
    lease_deadline: Instant,
}

impl ResolvedPlugin {
    fn new(record: &LeaseRecord, now: Instant) -> Result<Self, LeaseResolutionError> {
        if record.state != LeaseLifecycleState::Active {
            return Err(LeaseResolutionError::Inactive(record.state));
        }
        if now >= record.expires_at {
            return Err(LeaseResolutionError::Expired);
        }
        Ok(Self {
            plugin_id: record.plugin_id.clone(),
            webview_label: record.webview_label.clone(),
            lease_deadline: record.expires_at,
        })
    }

    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    pub fn webview_label(&self) -> &WebviewLabel {
        &self.webview_label
    }

    #[cfg(test)]
    pub fn lease_deadline(&self) -> Instant {
        self.lease_deadline
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LeaseRecord {
    plugin_id: PluginId,
    webview_label: WebviewLabel,
    token: LeaseToken,
    state: LeaseLifecycleState,
    expires_at: Instant,
}

#[derive(Debug, Default)]
struct RegistryState {
    leases: HashMap<String, LeaseRecord>,
}

pub trait NonceSource: Send + Sync {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), NonceError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NonceError {
    code: i32,
}

impl NonceError {
    fn os(code: i32) -> Self {
        Self { code }
    }
}

impl fmt::Display for NonceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "secure nonce generation failed with code {}",
            self.code
        )
    }
}

impl Error for NonceError {}

#[derive(Clone, Copy, Debug, Default)]
pub struct OsNonceSource;

impl NonceSource for OsNonceSource {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), NonceError> {
        fill_os_random(bytes)
    }
}

pub struct PluginRegistry {
    state: Mutex<RegistryState>,
    nonce_source: Box<dyn NonceSource>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::with_nonce_source(Box::new(OsNonceSource))
    }

    pub fn with_nonce_source(nonce_source: Box<dyn NonceSource>) -> Self {
        Self {
            state: Mutex::new(RegistryState::default()),
            nonce_source,
        }
    }

    pub fn issue(
        &self,
        plugin_id: &str,
        lifetime: Duration,
    ) -> Result<LeaseHandle, LeaseIssueError> {
        self.issue_at(plugin_id, lifetime, Instant::now())
    }

    pub fn resolve(
        &self,
        webview_label: &str,
        token: &LeaseToken,
    ) -> Result<ResolvedPlugin, LeaseResolutionError> {
        self.resolve_at(webview_label, token, Instant::now())
    }

    /// The host must provide `webview_label` from Tauri, never from request JSON.
    ///
    /// `claimed_plugin_id` is checked only after identity has been derived from
    /// the host-owned label and lease token.
    pub fn resolve_claim(
        &self,
        webview_label: &str,
        token: &LeaseToken,
        claimed_plugin_id: &str,
    ) -> Result<ResolvedPlugin, LeaseResolutionError> {
        let resolved = self.resolve(webview_label, token)?;
        if resolved.plugin_id.as_str() != claimed_plugin_id {
            return Err(LeaseResolutionError::ClaimedPluginIdMismatch);
        }
        Ok(resolved)
    }

    #[cfg(test)]
    pub fn suspend(
        &self,
        webview_label: &str,
        token: &LeaseToken,
    ) -> Result<(), LeaseResolutionError> {
        self.transition(
            webview_label,
            token,
            Some(LeaseLifecycleState::Active),
            LeaseLifecycleState::Suspended,
        )
    }

    #[cfg(test)]
    pub fn resume(
        &self,
        webview_label: &str,
        token: &LeaseToken,
    ) -> Result<(), LeaseResolutionError> {
        self.transition(
            webview_label,
            token,
            Some(LeaseLifecycleState::Suspended),
            LeaseLifecycleState::Active,
        )
    }

    pub fn refresh(
        &self,
        webview_label: &str,
        token: &LeaseToken,
        lifetime: Duration,
    ) -> Result<Instant, LeaseResolutionError> {
        if lifetime.is_zero() {
            return Err(LeaseResolutionError::IdentityMismatch);
        }
        let expires_at = Instant::now()
            .checked_add(lifetime)
            .ok_or(LeaseResolutionError::IdentityMismatch)?;
        let mut state = self.lock_state()?;
        let key = matching_key(&state, webview_label, token)?;
        let record = state
            .leases
            .get_mut(&key)
            .ok_or(LeaseResolutionError::IdentityMismatch)?;
        if record.state != LeaseLifecycleState::Active {
            return Err(LeaseResolutionError::Inactive(record.state));
        }
        record.expires_at = expires_at;
        Ok(expires_at)
    }

    #[cfg(test)]
    pub fn revoke(
        &self,
        webview_label: &str,
        token: &LeaseToken,
    ) -> Result<(), LeaseResolutionError> {
        self.transition(webview_label, token, None, LeaseLifecycleState::Revoked)
    }

    #[cfg(test)]
    pub fn lifecycle_state(
        &self,
        webview_label: &str,
        token: &LeaseToken,
    ) -> Result<LeaseLifecycleState, LeaseResolutionError> {
        if !is_plugin_webview_label(webview_label) {
            return Err(LeaseResolutionError::HostLabel);
        }
        let state = self.lock_state()?;
        let record = find_matching(&state, webview_label, token)?;
        Ok(record.state)
    }

    #[cfg(test)]
    pub fn prune_expired(&self, now: Instant) -> Result<usize, LeaseResolutionError> {
        let mut state = self.lock_state()?;
        let before = state.leases.len();
        state.leases.retain(|_, record| now < record.expires_at);
        Ok(before - state.leases.len())
    }

    #[cfg(test)]
    pub fn len(&self) -> Result<usize, LeaseResolutionError> {
        Ok(self.lock_state()?.leases.len())
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> Result<bool, LeaseResolutionError> {
        Ok(self.len()? == 0)
    }

    fn issue_at(
        &self,
        plugin_id: &str,
        lifetime: Duration,
        now: Instant,
    ) -> Result<LeaseHandle, LeaseIssueError> {
        if lifetime.is_zero() {
            return Err(LeaseIssueError::InvalidLifetime);
        }
        let plugin_id = PluginId::parse(plugin_id).map_err(LeaseIssueError::InvalidPluginId)?;
        let expires_at = now
            .checked_add(lifetime)
            .ok_or(LeaseIssueError::DeadlineOverflow)?;
        let webview_label = plugin_id.webview_label();

        let mut lease_bytes = [0u8; 32];
        self.nonce_source
            .fill(&mut lease_bytes)
            .map_err(LeaseIssueError::Random)?;

        let record = LeaseRecord {
            plugin_id: plugin_id.clone(),
            webview_label: webview_label.clone(),
            token: LeaseToken::from_bytes(lease_bytes),
            state: LeaseLifecycleState::Active,
            expires_at,
        };
        let handle = LeaseHandle {
            plugin_id,
            webview_label,
            token: record.token.clone(),
            expires_at,
        };

        let mut state = self
            .state
            .lock()
            .map_err(|_| LeaseIssueError::RegistryUnavailable)?;
        state
            .leases
            .insert(handle.webview_label().as_str().to_owned(), record);
        Ok(handle)
    }

    fn resolve_at(
        &self,
        webview_label: &str,
        token: &LeaseToken,
        now: Instant,
    ) -> Result<ResolvedPlugin, LeaseResolutionError> {
        if !is_plugin_webview_label(webview_label) {
            return Err(LeaseResolutionError::HostLabel);
        }
        let state = self.lock_state()?;
        let record = find_matching(&state, webview_label, token)?;
        ResolvedPlugin::new(record, now)
    }

    #[cfg(test)]
    fn transition(
        &self,
        webview_label: &str,
        token: &LeaseToken,
        required: Option<LeaseLifecycleState>,
        next: LeaseLifecycleState,
    ) -> Result<(), LeaseResolutionError> {
        let mut state = self.lock_state()?;
        let key = matching_key(&state, webview_label, token)?;
        let record = state
            .leases
            .get_mut(&key)
            .ok_or(LeaseResolutionError::IdentityMismatch)?;
        if required.is_some_and(|expected| record.state != expected) {
            return Err(LeaseResolutionError::Inactive(record.state));
        }
        record.state = next;
        Ok(())
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, RegistryState>, LeaseResolutionError> {
        self.state
            .lock()
            .map_err(|_| LeaseResolutionError::RegistryUnavailable)
    }
}

fn find_matching<'a>(
    state: &'a RegistryState,
    webview_label: &str,
    token: &LeaseToken,
) -> Result<&'a LeaseRecord, LeaseResolutionError> {
    state
        .leases
        .get(webview_label)
        .filter(|record| {
            record.webview_label.as_str() == webview_label && record.token.constant_time_eq(token)
        })
        .ok_or(LeaseResolutionError::IdentityMismatch)
}

fn matching_key(
    state: &RegistryState,
    webview_label: &str,
    token: &LeaseToken,
) -> Result<String, LeaseResolutionError> {
    if !is_plugin_webview_label(webview_label) {
        return Err(LeaseResolutionError::HostLabel);
    }
    state
        .leases
        .get(webview_label)
        .filter(|record| {
            record.webview_label.as_str() == webview_label && record.token.constant_time_eq(token)
        })
        .map(|record| record.webview_label.as_str().to_owned())
        .ok_or(LeaseResolutionError::IdentityMismatch)
}

#[derive(Debug)]
pub enum LeaseIssueError {
    InvalidPluginId(PluginIdError),
    InvalidLifetime,
    DeadlineOverflow,
    Random(NonceError),
    RegistryUnavailable,
}

impl fmt::Display for LeaseIssueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPluginId(error) => write!(formatter, "invalid plugin id: {error:?}"),
            Self::InvalidLifetime => formatter.write_str("lease lifetime must be positive"),
            Self::DeadlineOverflow => formatter.write_str("lease deadline overflowed"),
            Self::Random(error) => error.fmt(formatter),
            Self::RegistryUnavailable => {
                formatter.write_str("plugin lease registry is unavailable")
            }
        }
    }
}

impl Error for LeaseIssueError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Random(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseResolutionError {
    HostLabel,
    IdentityMismatch,
    Inactive(LeaseLifecycleState),
    Expired,
    ClaimedPluginIdMismatch,
    RegistryUnavailable,
}

impl fmt::Display for LeaseResolutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostLabel => formatter.write_str("webview is not a plugin webview"),
            Self::IdentityMismatch => formatter.write_str("plugin lease identity does not match"),
            Self::Inactive(state) => write!(formatter, "plugin lease is {state:?}"),
            Self::Expired => formatter.write_str("plugin lease has expired"),
            Self::ClaimedPluginIdMismatch => {
                formatter.write_str("page-provided plugin id does not match the lease")
            }
            Self::RegistryUnavailable => {
                formatter.write_str("plugin lease registry is unavailable")
            }
        }
    }
}

impl Error for LeaseResolutionError {}

#[cfg(windows)]
fn fill_os_random(bytes: &mut [u8]) -> Result<(), NonceError> {
    use std::ffi::c_void;

    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32)
        -> i32;
    }

    if bytes.is_empty() {
        return Ok(());
    }
    let length = u32::try_from(bytes.len()).map_err(|_| NonceError::os(i32::MAX))?;
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            length,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(NonceError::os(status))
    }
}

#[cfg(not(windows))]
fn fill_os_random(bytes: &mut [u8]) -> Result<(), NonceError> {
    use std::io::Read;

    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(bytes))
        .map_err(|error| NonceError::os(error.raw_os_error().unwrap_or(i32::MAX)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    struct SequenceNonceSource {
        next: AtomicU8,
    }

    impl SequenceNonceSource {
        fn new() -> Self {
            Self {
                next: AtomicU8::new(1),
            }
        }
    }

    impl NonceSource for SequenceNonceSource {
        fn fill(&self, bytes: &mut [u8]) -> Result<(), NonceError> {
            let value = self.next.fetch_add(1, Ordering::Relaxed);
            bytes.fill(value);
            Ok(())
        }
    }

    fn registry() -> PluginRegistry {
        PluginRegistry::with_nonce_source(Box::new(SequenceNonceSource::new()))
    }

    #[test]
    fn lease_derives_identity_from_host_label_and_token() {
        let registry = registry();
        let lease = registry
            .issue("official.traffic-monitor", Duration::from_secs(30))
            .unwrap();

        let resolved = registry
            .resolve("veyrix-plugin-official:traffic-monitor", lease.token())
            .unwrap();

        assert_eq!(resolved.plugin_id().as_str(), "official.traffic-monitor");
        assert_eq!(
            resolved.webview_label().as_str(),
            "veyrix-plugin-official:traffic-monitor"
        );
        assert_eq!(resolved.lease_deadline(), lease.expires_at());
    }

    #[test]
    fn host_labels_are_rejected() {
        let registry = registry();
        let lease = registry
            .issue("official.traffic-monitor", Duration::from_secs(30))
            .unwrap();

        for label in ["main", "tray-menu", "veyrix-plugin-", "other"] {
            assert_eq!(
                registry.resolve(label, lease.token()),
                Err(LeaseResolutionError::HostLabel)
            );
        }
    }

    #[test]
    fn a_valid_token_cannot_cross_to_another_plugin_label() {
        let registry = registry();
        let lease = registry
            .issue("official.traffic-monitor", Duration::from_secs(30))
            .unwrap();

        assert_eq!(
            registry.resolve("veyrix-plugin-official.network-speed", lease.token()),
            Err(LeaseResolutionError::IdentityMismatch)
        );
    }

    #[test]
    fn expired_and_revoked_leases_are_rejected() {
        let registry = registry();
        let now = Instant::now();
        let lease = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(5), now)
            .unwrap();
        assert_eq!(
            registry.resolve_at(
                lease.webview_label().as_str(),
                lease.token(),
                now + Duration::from_secs(5)
            ),
            Err(LeaseResolutionError::Expired)
        );

        let lease = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(30), now)
            .unwrap();
        registry
            .revoke(lease.webview_label().as_str(), lease.token())
            .unwrap();
        assert_eq!(
            registry.resolve_at(lease.webview_label().as_str(), lease.token(), now),
            Err(LeaseResolutionError::Inactive(LeaseLifecycleState::Revoked))
        );
    }

    #[test]
    fn suspended_lease_is_not_usable_and_can_resume() {
        let registry = registry();
        let now = Instant::now();
        let lease = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(30), now)
            .unwrap();
        registry
            .suspend(lease.webview_label().as_str(), lease.token())
            .unwrap();
        assert_eq!(
            registry.resolve_at(lease.webview_label().as_str(), lease.token(), now),
            Err(LeaseResolutionError::Inactive(
                LeaseLifecycleState::Suspended
            ))
        );
        registry
            .resume(lease.webview_label().as_str(), lease.token())
            .unwrap();
        assert!(
            registry
                .resolve_at(lease.webview_label().as_str(), lease.token(), now)
                .is_ok()
        );
    }

    #[test]
    fn an_active_lease_can_be_refreshed_before_expiry() {
        let registry = registry();
        let now = Instant::now();
        let lease = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(5), now)
            .unwrap();
        let label = lease.webview_label().as_str();

        let expires_at = registry
            .refresh(label, lease.token(), Duration::from_secs(30))
            .unwrap();
        assert!(expires_at > now + Duration::from_secs(20));
        assert!(
            registry
                .resolve_at(label, lease.token(), now + Duration::from_secs(10))
                .is_ok()
        );

        registry.suspend(label, lease.token()).unwrap();
        assert_eq!(
            registry.refresh(label, lease.token(), Duration::from_secs(30)),
            Err(LeaseResolutionError::Inactive(
                LeaseLifecycleState::Suspended
            ))
        );
    }

    #[test]
    fn page_claimed_plugin_id_is_checked_after_lease_resolution() {
        let registry = registry();
        let lease = registry
            .issue("official.traffic-monitor", Duration::from_secs(30))
            .unwrap();
        let label = lease.webview_label().as_str();

        assert_eq!(
            registry.resolve_claim(label, lease.token(), "official.fake-plugin"),
            Err(LeaseResolutionError::ClaimedPluginIdMismatch)
        );
        assert_eq!(
            registry
                .resolve_claim(label, lease.token(), "official.traffic-monitor")
                .unwrap()
                .plugin_id()
                .as_str(),
            "official.traffic-monitor"
        );
    }

    #[test]
    fn reissuing_a_label_invalidates_the_previous_token() {
        let registry = registry();
        let now = Instant::now();
        let first = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(30), now)
            .unwrap();
        let second = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(30), now)
            .unwrap();

        assert_eq!(
            registry.resolve_at(first.webview_label().as_str(), first.token(), now),
            Err(LeaseResolutionError::IdentityMismatch)
        );
        assert!(
            registry
                .resolve_at(second.webview_label().as_str(), second.token(), now)
                .is_ok()
        );
    }

    #[test]
    fn invalid_plugin_ids_and_zero_lifetimes_are_rejected() {
        let registry = registry();
        assert!(matches!(
            registry.issue("main", Duration::from_secs(1)),
            Err(LeaseIssueError::InvalidPluginId(_))
        ));
        assert!(matches!(
            registry.issue("official.traffic-monitor/evil", Duration::from_secs(1)),
            Err(LeaseIssueError::InvalidPluginId(_))
        ));
        assert!(matches!(
            registry.issue("official.traffic-monitor", Duration::ZERO),
            Err(LeaseIssueError::InvalidLifetime)
        ));
    }

    #[test]
    fn lease_lifecycle_and_pruning_are_observable() {
        let registry = registry();
        let now = Instant::now();
        let lease = registry
            .issue_at("official.traffic-monitor", Duration::from_secs(5), now)
            .unwrap();
        let label = lease.webview_label().as_str();

        assert_eq!(
            registry.lifecycle_state(label, lease.token()),
            Ok(LeaseLifecycleState::Active)
        );
        assert_eq!(registry.len(), Ok(1));
        assert_eq!(registry.is_empty(), Ok(false));
        assert_eq!(registry.prune_expired(now + Duration::from_secs(6)), Ok(1));
        assert_eq!(registry.is_empty(), Ok(true));
    }
}
