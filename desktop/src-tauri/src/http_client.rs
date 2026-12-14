use std::{
    ffi::c_void,
    fmt, io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use url::{Host, Position, Url};
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_HEADER_NOT_FOUND, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows_sys::w;

const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;

pub struct HttpPolicy<'a> {
    pub allowed_hosts: &'a [&'a str],
    pub max_bytes: usize,
    pub max_redirects: usize,
    pub timeout: Duration,
    pub allow_insecure_loopback: bool,
}

#[derive(Debug)]
pub enum HttpError {
    InvalidUrl,
    UnsupportedScheme,
    HostNotAllowed,
    PortNotAllowed,
    CredentialsNotAllowed,
    FragmentNotAllowed,
    TooManyRedirects,
    ResponseTooLarge,
    Timeout,
    HttpStatus(u16),
    Protocol(String),
    Io(io::Error),
}

impl fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl => formatter.write_str("http_url_invalid"),
            Self::UnsupportedScheme => formatter.write_str("http_scheme_rejected"),
            Self::HostNotAllowed => formatter.write_str("http_host_rejected"),
            Self::PortNotAllowed => formatter.write_str("http_port_rejected"),
            Self::CredentialsNotAllowed => formatter.write_str("http_credentials_rejected"),
            Self::FragmentNotAllowed => formatter.write_str("http_fragment_rejected"),
            Self::TooManyRedirects => formatter.write_str("http_redirect_limit"),
            Self::ResponseTooLarge => formatter.write_str("http_response_too_large"),
            Self::Timeout => formatter.write_str("http_timeout"),
            Self::HttpStatus(status) => write!(formatter, "http_status_{status}"),
            Self::Protocol(message) => write!(formatter, "http_protocol_error: {message}"),
            Self::Io(error) => write!(formatter, "http_io_error: {error}"),
        }
    }
}

impl std::error::Error for HttpError {}

impl From<io::Error> for HttpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn get_bytes(url: &str, policy: &HttpPolicy<'_>) -> Result<Vec<u8>, HttpError> {
    let mut bytes = Vec::new();
    get(url, policy, |chunk| {
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(bytes)
}

pub fn get(
    url: &str,
    policy: &HttpPolicy<'_>,
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), HttpError> {
    if policy.max_bytes == 0 {
        return Err(HttpError::Protocol("response limit is zero".into()));
    }
    let initial = validated_target(url, policy)?;
    let deadline = Instant::now()
        .checked_add(policy.timeout)
        .ok_or(HttpError::Timeout)?;
    let session = HttpHandle::new(unsafe {
        WinHttpOpen(
            w!("Veyrix Plugin Market"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    let milliseconds = policy.timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    check(unsafe {
        WinHttpSetTimeouts(
            session.0,
            milliseconds,
            milliseconds,
            milliseconds,
            milliseconds,
        )
    })?;

    let mut current = initial;
    let mut redirects = RedirectState::default();
    loop {
        let host_wide = wide(&current.host);
        let connection = HttpHandle::new(unsafe {
            WinHttpConnect(session.0, host_wide.as_ptr(), current.port, 0)
        })?;
        let target = wide(&current.url[Position::BeforePath..Position::AfterQuery]);
        let request = HttpHandle::new(unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                target.as_ptr(),
                null(),
                null(),
                null(),
                if current.secure {
                    WINHTTP_FLAG_SECURE
                } else {
                    0
                },
            )
        })?;
        let redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        check(unsafe {
            WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw const redirect).cast(),
                size_of::<u32>() as u32,
            )
        })?;
        check(unsafe { WinHttpSendRequest(request.0, std::ptr::null(), 0, null(), 0, 0, 0) })?;
        check(unsafe { WinHttpReceiveResponse(request.0, null_mut()) })?;

        let status = response_status(request.0)?;
        let location = if is_redirect_status(status) {
            response_header(request.0, WINHTTP_QUERY_LOCATION)?
        } else {
            None
        };
        if let Some(next) = redirects.next(status, location.as_deref(), &current, policy)? {
            current = next;
            continue;
        }
        if status != 200 {
            return Err(HttpError::HttpStatus(status));
        }
        enforce_content_length(response_content_length(request.0)?, policy.max_bytes)?;

        let mut budget = StreamBudget::new(policy.max_bytes);
        let mut buffer = [0u8; READ_BUFFER_BYTES];
        loop {
            if Instant::now() >= deadline {
                return Err(HttpError::Timeout);
            }
            let mut count = 0;
            check(unsafe {
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut count,
                )
            })?;
            if count == 0 {
                return Ok(());
            }
            let count = count as usize;
            if count > buffer.len() {
                return Err(HttpError::Protocol(
                    "WinHTTP returned more bytes than the read buffer".into(),
                ));
            }
            budget.account(count)?;
            consume(&buffer[..count])?;
        }
    }
}

fn validated_url(value: &str, policy: &HttpPolicy<'_>) -> Result<Url, HttpError> {
    validated_target(value, policy).map(|target| target.url)
}

fn validated_target(value: &str, policy: &HttpPolicy<'_>) -> Result<ValidatedTarget, HttpError> {
    let url = Url::parse(value).map_err(|_| HttpError::InvalidUrl)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HttpError::CredentialsNotAllowed);
    }
    if url.fragment().is_some() {
        return Err(HttpError::FragmentNotAllowed);
    }
    let raw_host = url.host().ok_or(HttpError::InvalidUrl)?;
    let is_loopback = match raw_host {
        Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(host) => host.is_loopback(),
        Host::Ipv6(host) => host.is_loopback(),
    };
    let secure = match url.scheme() {
        "https" => true,
        "http" if policy.allow_insecure_loopback && is_loopback => false,
        _ => return Err(HttpError::UnsupportedScheme),
    };
    let host = match raw_host {
        Host::Domain(host) => host.to_ascii_lowercase(),
        Host::Ipv4(host) if !secure && host.is_loopback() => host.to_string(),
        Host::Ipv6(host) if !secure && host.is_loopback() => host.to_string(),
        Host::Ipv4(_) | Host::Ipv6(_) => return Err(HttpError::HostNotAllowed),
    };
    if !policy
        .allowed_hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&host))
    {
        return Err(HttpError::HostNotAllowed);
    }
    let port = url.port_or_known_default().ok_or(HttpError::InvalidUrl)?;
    if secure
        && !https_port_allowed(
            port,
            is_loopback,
            policy.allow_insecure_loopback,
            cfg!(debug_assertions),
        )
    {
        return Err(HttpError::PortNotAllowed);
    }
    Ok(ValidatedTarget {
        url,
        host,
        port,
        secure,
    })
}

fn https_port_allowed(
    port: u16,
    is_loopback: bool,
    allow_insecure_loopback: bool,
    debug_build: bool,
) -> bool {
    port == 443 || (debug_build && allow_insecure_loopback && is_loopback)
}

#[derive(Debug)]
struct ValidatedTarget {
    url: Url,
    host: String,
    port: u16,
    secure: bool,
}

#[derive(Default)]
struct RedirectState {
    followed: usize,
}

impl RedirectState {
    fn next(
        &mut self,
        status: u16,
        location: Option<&str>,
        current: &ValidatedTarget,
        policy: &HttpPolicy<'_>,
    ) -> Result<Option<ValidatedTarget>, HttpError> {
        if !is_redirect_status(status) {
            return Ok(None);
        }
        if self.followed >= policy.max_redirects {
            return Err(HttpError::TooManyRedirects);
        }
        let location = location
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                HttpError::Protocol("redirect response has no Location header".into())
            })?;
        let target = current
            .url
            .join(location)
            .map_err(|_| HttpError::InvalidUrl)?;
        let next = validated_target(target.as_str(), policy)?;
        self.followed += 1;
        Ok(Some(next))
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn enforce_content_length(length: Option<u64>, maximum: usize) -> Result<(), HttpError> {
    if length.is_some_and(|length| length > maximum as u64) {
        Err(HttpError::ResponseTooLarge)
    } else {
        Ok(())
    }
}

struct StreamBudget {
    received: usize,
    maximum: usize,
}

impl StreamBudget {
    fn new(maximum: usize) -> Self {
        Self {
            received: 0,
            maximum,
        }
    }

    fn account(&mut self, count: usize) -> Result<(), HttpError> {
        self.received = self
            .received
            .checked_add(count)
            .ok_or(HttpError::ResponseTooLarge)?;
        if self.received > self.maximum {
            Err(HttpError::ResponseTooLarge)
        } else {
            Ok(())
        }
    }
}

fn response_status(request: *mut c_void) -> Result<u16, HttpError> {
    let mut status = 0u32;
    let mut size = size_of::<u32>() as u32;
    check(unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut size,
            null_mut(),
        )
    })?;
    u16::try_from(status).map_err(|_| HttpError::Protocol("invalid status code".into()))
}

fn response_content_length(request: *mut c_void) -> Result<Option<u64>, HttpError> {
    let mut raw = [0u8; size_of::<u64>()];
    let mut size = raw.len() as u32;
    let found = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            raw.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
        )
    };
    if found == 0 {
        return match io::Error::last_os_error().raw_os_error() {
            Some(code) if code as u32 == ERROR_WINHTTP_HEADER_NOT_FOUND => Ok(None),
            _ => Err(HttpError::Io(io::Error::last_os_error())),
        };
    }
    match size as usize {
        4 => Ok(Some(u32::from_ne_bytes(raw[..4].try_into().unwrap()) as u64)),
        8 => Ok(Some(u64::from_ne_bytes(raw))),
        _ => Err(HttpError::Protocol(
            "Content-Length has an unsupported width".into(),
        )),
    }
}

fn response_header(request: *mut c_void, header: u32) -> Result<Option<String>, HttpError> {
    let mut size = 0u32;
    let first =
        unsafe { WinHttpQueryHeaders(request, header, null(), null_mut(), &mut size, null_mut()) };
    if first == 0 {
        match io::Error::last_os_error().raw_os_error() {
            Some(code) if code as u32 == ERROR_WINHTTP_HEADER_NOT_FOUND => return Ok(None),
            Some(code) if code as u32 == ERROR_INSUFFICIENT_BUFFER && size > 0 => {}
            _ => return Err(HttpError::Io(io::Error::last_os_error())),
        }
    }
    if size as usize > MAX_HEADER_BYTES || !size.is_multiple_of(2) {
        return Err(HttpError::Protocol("response header is too large".into()));
    }
    let mut value = vec![0u16; size as usize / 2];
    check(unsafe {
        WinHttpQueryHeaders(
            request,
            header,
            null(),
            value.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
        )
    })?;
    let length = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16(&value[..length])
        .map(Some)
        .map_err(|_| HttpError::Protocol("response header is not UTF-16".into()))
}

struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy<'a>(allowed_hosts: &'a [&'a str]) -> HttpPolicy<'a> {
        HttpPolicy {
            allowed_hosts,
            max_bytes: 1024,
            max_redirects: 3,
            timeout: Duration::from_secs(5),
            allow_insecure_loopback: false,
        }
    }

    #[test]
    fn only_allowed_https_hosts_without_credentials_or_fragments_are_accepted() {
        let policy = policy(&["example.com", "uPper.example"]);
        assert!(validated_url("https://example.com/catalog.sig", &policy).is_ok());
        assert!(validated_url("https://example.com:443/catalog.sig", &policy).is_ok());
        assert!(validated_url("https://UPPER.EXAMPLE/catalog.sig?channel=stable", &policy).is_ok());
        assert!(matches!(
            validated_url("https://example.com:444/catalog.sig", &policy),
            Err(HttpError::PortNotAllowed)
        ));
        assert!(matches!(
            validated_url("http://example.com/catalog.sig", &policy),
            Err(HttpError::UnsupportedScheme)
        ));
        assert!(matches!(
            validated_url("https://other.example/catalog.sig", &policy),
            Err(HttpError::HostNotAllowed)
        ));
        assert!(matches!(
            validated_url("https://user@example.com/catalog.sig", &policy),
            Err(HttpError::CredentialsNotAllowed)
        ));
        assert!(matches!(
            validated_url("https://user:password@example.com/catalog.sig", &policy),
            Err(HttpError::CredentialsNotAllowed)
        ));
        assert!(matches!(
            validated_url("https://example.com/catalog.sig#fragment", &policy),
            Err(HttpError::FragmentNotAllowed)
        ));
        assert!(matches!(
            validated_url("not a URL", &policy),
            Err(HttpError::InvalidUrl)
        ));
    }

    #[test]
    fn loopback_http_is_only_available_to_explicit_test_configuration() {
        let hosts = ["127.0.0.1"];
        let mut loopback_policy = policy(&hosts);
        assert!(matches!(
            validated_url("http://127.0.0.1:8080/catalog.sig", &loopback_policy),
            Err(HttpError::UnsupportedScheme)
        ));
        loopback_policy.allow_insecure_loopback = true;
        assert!(validated_url("http://127.0.0.1:8080/catalog.sig", &loopback_policy).is_ok());
        assert!(matches!(
            validated_url("https://127.0.0.1/catalog.sig", &loopback_policy),
            Err(HttpError::HostNotAllowed)
        ));
        let no_hosts = [];
        let mut no_host_policy = policy(&no_hosts);
        no_host_policy.allow_insecure_loopback = true;
        assert!(matches!(
            validated_url("http://127.0.0.1:8080/catalog.sig", &no_host_policy),
            Err(HttpError::HostNotAllowed)
        ));
    }

    #[test]
    fn ip_literals_are_rejected_even_when_listed() {
        let policy = policy(&["127.0.0.1", "::1"]);
        assert!(matches!(
            validated_url("https://127.0.0.1/catalog.sig", &policy),
            Err(HttpError::HostNotAllowed)
        ));
        assert!(matches!(
            validated_url("https://[::1]/catalog.sig", &policy),
            Err(HttpError::HostNotAllowed)
        ));
    }

    #[test]
    fn debug_loopback_accepts_only_explicit_http_loopback_hosts() {
        let hosts = ["localhost", "::1"];
        let mut http_policy = policy(&hosts);
        assert!(matches!(
            validated_url("http://localhost:8080/catalog.sig", &http_policy),
            Err(HttpError::UnsupportedScheme)
        ));
        http_policy.allow_insecure_loopback = true;
        assert!(validated_url("http://localhost:8080/catalog.sig", &http_policy).is_ok());
        assert!(validated_url("http://[::1]:8080/catalog.sig", &http_policy).is_ok());
        assert!(matches!(
            validated_url("http://example.com/catalog.sig", &http_policy),
            Err(HttpError::UnsupportedScheme)
        ));
    }

    #[test]
    fn all_supported_redirect_statuses_use_get_target_validation() {
        let policy = policy(&["example.com"]);
        let current = validated_target("https://example.com/start", &policy).unwrap();

        for status in [301, 302, 303, 307, 308] {
            let mut redirects = RedirectState::default();
            let next = redirects
                .next(status, Some("/next?channel=stable"), &current, &policy)
                .unwrap()
                .unwrap();
            assert_eq!(next.url.as_str(), "https://example.com/next?channel=stable");
            assert!(next.secure);
        }
    }

    #[test]
    fn redirect_limit_and_missing_location_are_enforced() {
        let mut policy = policy(&["example.com"]);
        policy.max_redirects = 2;
        let mut current = validated_target("https://example.com/start", &policy).unwrap();
        let mut redirects = RedirectState::default();

        for _ in 0..2 {
            current = redirects
                .next(302, Some("/next"), &current, &policy)
                .unwrap()
                .unwrap();
        }
        assert!(matches!(
            redirects.next(302, Some("/next"), &current, &policy),
            Err(HttpError::TooManyRedirects)
        ));

        let mut redirects = RedirectState::default();
        assert!(matches!(
            redirects.next(301, None, &current, &policy),
            Err(HttpError::Protocol(message)) if message.contains("Location")
        ));
    }

    #[test]
    fn redirects_cannot_escape_url_policy_or_include_credentials_and_fragments() {
        let policy = policy(&["example.com"]);
        let current = validated_target("https://example.com/start", &policy).unwrap();
        let mut redirects = RedirectState::default();

        assert!(matches!(
            redirects.next(307, Some("https://other.example/file"), &current, &policy),
            Err(HttpError::HostNotAllowed)
        ));
        assert!(matches!(
            redirects.next(307, Some("https://example.com:444/file"), &current, &policy),
            Err(HttpError::PortNotAllowed)
        ));
        assert!(matches!(
            redirects.next(
                308,
                Some("https://user@example.com/catalog.sig"),
                &current,
                &policy
            ),
            Err(HttpError::CredentialsNotAllowed)
        ));
        let error = redirects
            .next(
                301,
                Some("/catalog.sig?token=secret#fragment"),
                &current,
                &policy,
            )
            .unwrap_err();
        assert!(matches!(&error, HttpError::FragmentNotAllowed));
        assert!(!error.to_string().contains("catalog.sig"));
        assert!(!error.to_string().contains("token"));
    }

    #[test]
    fn only_debug_loopback_policy_can_use_a_non_default_https_port() {
        let hosts = ["localhost"];
        let mut loopback_policy = policy(&hosts);
        assert!(matches!(
            validated_url("https://localhost:8443/catalog.sig", &loopback_policy),
            Err(HttpError::PortNotAllowed)
        ));
        loopback_policy.allow_insecure_loopback = true;
        assert!(validated_url("https://localhost:8443/catalog.sig", &loopback_policy).is_ok());
        assert!(validated_url("https://localhost/catalog.sig", &loopback_policy).is_ok());
        assert!(!https_port_allowed(8443, true, true, false));
        assert!(https_port_allowed(8443, true, true, true));
        assert!(!https_port_allowed(8443, false, true, true));
        assert!(https_port_allowed(443, false, false, false));
        assert_eq!(HttpError::PortNotAllowed.to_string(), "http_port_rejected");
    }

    #[test]
    fn content_length_above_the_hard_limit_is_rejected_before_body_reads() {
        assert!(enforce_content_length(None, 1024).is_ok());
        assert!(enforce_content_length(Some(1024), 1024).is_ok());
        assert!(matches!(
            enforce_content_length(Some(1025), 1024),
            Err(HttpError::ResponseTooLarge)
        ));
    }

    #[test]
    fn streaming_budget_allows_the_exact_limit_and_rejects_the_next_byte() {
        let mut budget = StreamBudget::new(8);
        assert!(budget.account(5).is_ok());
        assert!(budget.account(3).is_ok());
        assert!(matches!(
            budget.account(1),
            Err(HttpError::ResponseTooLarge)
        ));

        let mut overflow = StreamBudget::new(usize::MAX);
        assert!(overflow.account(usize::MAX).is_ok());
        assert!(matches!(
            overflow.account(1),
            Err(HttpError::ResponseTooLarge)
        ));
    }
}
