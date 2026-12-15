use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use encoding_rs::Encoding;
use schannel::schannel_cred::{Direction, SchannelCred};
use schannel::tls_stream::{Builder as TlsBuilder, HandshakeError, TlsStream};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use url::Url;
use windows_sys::Win32::Networking::WinSock::{IP_UNICAST_IF, IPPROTO_IP, setsockopt};
use zeroize::Zeroizing;

use crate::portal::{PORTAL_HOST, VerifiedPortalAddress};
use crate::store::PortalAddressHistory;
use crate::wifi::WifiLink;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 512 * 1024;
const DNS_CACHE_TTL: Duration = Duration::from_secs(120);
const DNS_QUERY_TIMEOUT: Duration = Duration::from_millis(450);
const UDP_DNS_BLOCK_BACKOFF: Duration = Duration::from_secs(30);
const CAMPUS_DNS_BUDGET: Duration = Duration::from_millis(900);
const CAMPUS_DEFAULT_ROUTE_PREFERENCE: Duration = Duration::from_secs(180);
/// 跨厂商公共 DoH IPv4 端点（均由 SChannel 验证指定服务身份，绝不关闭 TLS 校验）。
pub const DOH_SERVER_IPS: [Ipv4Addr; 2] = [
    Ipv4Addr::new(223, 5, 5, 5), // AliDNS
    Ipv4Addr::new(1, 1, 1, 1),   // Cloudflare
];

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn decode_text(&self) -> String {
        let charset = self
            .header("content-type")
            .and_then(extract_charset)
            .unwrap_or("utf-8");
        let encoding = Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        let (cow, _, _) = encoding.decode(&self.body);
        cow.into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    InvalidUrl(String),
    Dns(String),
    Timeout(String),
    Tls(String),
    Connect(String),
    TcpUnreachable(String),
    BeforeSubmit(String),
    SubmitAborted(String),
    Io(String),
    InvalidResponse(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(m) => write!(f, "URL 无效：{m}"),
            Self::Dns(m) => write!(f, "DNS 解析失败：{m}"),
            Self::Timeout(m) => write!(f, "请求超时：{m}"),
            Self::Tls(m) => write!(f, "TLS 校验失败：{m}"),
            Self::BeforeSubmit(m) | Self::SubmitAborted(m) => write!(f, "{m}"),
            Self::TcpUnreachable(m) => write!(f, "TCP 目的地不可达：{m}"),
            Self::Connect(m) => write!(f, "TCP 连接失败：{m}"),
            Self::Io(m) => write!(f, "网络 I/O 失败：{m}"),
            Self::InvalidResponse(m) => write!(f, "HTTP 响应格式无效：{m}"),
        }
    }
}

impl std::error::Error for TransportError {}

#[derive(Debug, Clone, Copy, Default)]
pub enum HttpStage {
    #[default]
    Unknown,
    Setup,
    Dns,
    CampusDns(CampusDnsDiagnostic),
    Tcp,
    Tls,
    BeforeWrite,
    Http,
    PortalDnsHttp(Ipv4Addr),
    PortalSameLinkHttp,
    PortalHistoryHttp(Ipv4Addr),
    PortalHistoryFailed(CampusDnsDiagnostic),
}

impl std::fmt::Display for HttpStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::Unknown => "未知",
            Self::Setup => "准备请求",
            Self::Dns => "DNS",
            Self::CampusDns(diagnostic) => return write!(f, "DNS（{diagnostic}）"),
            Self::Tcp => "TCP",
            Self::Tls => "TLS",
            Self::BeforeWrite => "发送前",
            Self::Http | Self::PortalDnsHttp(_) | Self::PortalSameLinkHttp => "HTTP",
            Self::PortalHistoryHttp(_) => "HTTP（历史门户地址）",
            Self::PortalHistoryFailed(diagnostic) => {
                return write!(f, "DNS（{diagnostic} 历史门户地址未通过 TCP/TLS）");
            }
        };
        f.write_str(label)
    }
}

impl HttpStage {
    pub(crate) fn portal_address_source(self) -> &'static str {
        match self {
            Self::PortalDnsHttp(_) => "校园DNS",
            Self::PortalSameLinkHttp => "本次连接缓存",
            Self::PortalHistoryHttp(_) => "历史IP",
            Self::PortalHistoryFailed(_) => "历史IP连接失败",
            _ => "未确认",
        }
    }
}

pub trait HttpTransport: Send + Sync {
    fn get(&self, url: &str, timeout: Duration) -> Result<HttpResponse, TransportError>;

    fn portal_history(&self) -> Option<&PortalAddressHistory> {
        None
    }

    fn portal_history_mut(&mut self) -> Option<&mut PortalAddressHistory> {
        None
    }

    fn remember_portal_address(
        &mut self,
        verified: VerifiedPortalAddress,
        now: DateTime<Utc>,
    ) -> bool {
        let Some(history) = self.portal_history_mut() else {
            return false;
        };
        match verified {
            VerifiedPortalAddress::Dns(ip) => history.remember(ip, now),
            VerifiedPortalAddress::History(ip) => history.revalidate(ip, now),
        }
    }
    fn get_with_stage(
        &self,
        url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
    ) -> Result<HttpResponse, TransportError> {
        let result = self.get(url, timeout);
        *stage = match &result {
            Ok(_) | Err(TransportError::InvalidResponse(_)) => HttpStage::Http,
            Err(TransportError::Dns(_)) => HttpStage::Dns,
            Err(TransportError::Connect(_) | TransportError::TcpUnreachable(_)) => HttpStage::Tcp,
            Err(TransportError::Tls(_)) => HttpStage::Tls,
            _ => HttpStage::Unknown,
        };
        result
    }

    #[cfg(not(test))]
    fn submit(
        &self,
        url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
        before_write: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<HttpResponse, TransportError>;

    #[cfg(test)]
    fn submit(
        &self,
        url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
        before_write: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<HttpResponse, TransportError> {
        *stage = HttpStage::BeforeWrite;
        before_write().map_err(TransportError::SubmitAborted)?;
        self.get_with_stage(url, timeout, stage)
    }
}

/// 强制绑定到目标 Wi-Fi 网卡的 HTTP/HTTPS 客户端（绕过 Mihomo/TUN 与系统代理）。
pub struct DirectHttpClient {
    local_ip: Ipv4Addr,
    if_index: u32,
    dns_servers: Vec<Ipv4Addr>,
    dns_cache: Mutex<HashMap<String, (Instant, Vec<Ipv4Addr>)>>,
    dns_backoff: Mutex<DnsBackoff>,
    campus_dns_preference: Mutex<CampusDnsPreference>,
    pub(crate) portal_history: Option<PortalAddressHistory>,
}

#[derive(Debug, PartialEq, Eq)]
enum AddressSource {
    Dns,
    SameLinkCache,
    PortalHistory(CampusDnsDiagnostic),
}

/// UDP:53 直连失败后的退避窗口（常见于 TUN 的 WFP 拦截），避免每轮探测都白等超时。
#[derive(Debug, Default)]
pub(crate) struct DnsBackoff {
    blocked_until: Option<Instant>,
}

impl DnsBackoff {
    pub fn active(&self, now: Instant) -> bool {
        self.blocked_until.is_some_and(|until| until > now)
    }

    pub fn note_udp_failure(&mut self, now: Instant) {
        self.blocked_until = Some(now + UDP_DNS_BLOCK_BACKOFF);
    }
}

/// 三级 DNS 的后端抽象：真实实现走绑定网卡的 UDP/系统解析/DoH，测试可用假实现。
pub(crate) trait DnsBackends {
    fn udp(&self, host: &str, server: Ipv4Addr, timeout: Duration) -> io::Result<Vec<Ipv4Addr>>;
    /// 仅用于校园域名在绑定网卡 UDP:53 被 TUN/WFP 拦截时的受限回退（仍只查询网卡配置的校园 DNS）。
    fn udp_unbound(
        &self,
        _host: &str,
        _server: Ipv4Addr,
        _timeout: Duration,
    ) -> Option<io::Result<Vec<Ipv4Addr>>> {
        None
    }
    fn system(&self, host: &str, budget: Duration) -> Option<Vec<Ipv4Addr>>;
    fn doh(&self, host: &str, timeout: Duration) -> Result<Vec<Ipv4Addr>, TransportError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CampusDnsPath {
    Wifi,
    DefaultRoute,
}

#[derive(Default)]
struct CampusDnsPreference {
    default_route_until: Option<Instant>,
}

impl CampusDnsPreference {
    fn first_path(&self, now: Instant) -> CampusDnsPath {
        if self.default_route_until.is_some_and(|until| now < until) {
            CampusDnsPath::DefaultRoute
        } else {
            CampusDnsPath::Wifi
        }
    }

    fn record_success(&mut self, first: CampusDnsPath, used: CampusDnsPath, now: Instant) {
        match (first, used) {
            (_, CampusDnsPath::Wifi) => self.default_route_until = None,
            (CampusDnsPath::Wifi, CampusDnsPath::DefaultRoute) => {
                self.default_route_until = Some(now + CAMPUS_DEFAULT_ROUTE_PREFERENCE);
            }
            (CampusDnsPath::DefaultRoute, CampusDnsPath::DefaultRoute) => {}
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CampusDnsFailure {
    #[default]
    NotAttempted,
    NoServers,
    Timeout,
    AccessDenied,
    NoAddress,
    InvalidReply,
    Io,
    Mixed,
}

impl CampusDnsFailure {
    fn label(self) -> &'static str {
        match self {
            Self::NotAttempted => "未尝试",
            Self::NoServers => "无校园 DNS 服务器",
            Self::Timeout => "超时",
            Self::AccessDenied => "访问被拒绝",
            Self::NoAddress => "无可用地址",
            Self::InvalidReply => "DNS 响应异常",
            Self::Io => "网络 I/O 失败",
            Self::Mixed => "各服务器失败原因不同",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CampusDnsDiagnostic {
    wifi: CampusDnsFailure,
    default_route: CampusDnsFailure,
}

impl std::fmt::Display for CampusDnsDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Wi-Fi直查={} 默认路由={}",
            self.wifi.label(),
            self.default_route.label(),
        )
    }
}

fn resolve_campus_dns(
    backends: &dyn DnsBackends,
    host: &str,
    request_deadline: Instant,
    first_path: CampusDnsPath,
    servers: &[Ipv4Addr],
) -> Result<(CampusDnsPath, Vec<Ipv4Addr>), CampusDnsDiagnostic> {
    let now = Instant::now();
    let budget = (request_deadline.saturating_duration_since(now) / 2).min(CAMPUS_DNS_BUDGET);
    let deadline = now + budget;
    let wifi = CampusDnsPath::Wifi;
    let default = CampusDnsPath::DefaultRoute;
    let paths = if first_path == wifi {
        [wifi, default]
    } else {
        [default, wifi]
    };
    let servers = &servers[..servers.len().min(2)];
    let mut diagnostic = CampusDnsDiagnostic::default();
    for (index, path) in paths.into_iter().enumerate() {
        // Reserve half the DNS budget for the other path, and leave time for TCP/TLS.
        let path_deadline = if index == 0 {
            now + budget / 2
        } else {
            deadline
        };
        match query_campus_dns_path(backends, host, path, path_deadline, servers) {
            Ok(addrs) => return Ok((path, addrs)),
            Err(failure) => match path {
                CampusDnsPath::Wifi => diagnostic.wifi = failure,
                CampusDnsPath::DefaultRoute => diagnostic.default_route = failure,
            },
        }
    }
    Err(diagnostic)
}

fn query_campus_dns_path(
    backends: &dyn DnsBackends,
    host: &str,
    path: CampusDnsPath,
    deadline: Instant,
    servers: &[Ipv4Addr],
) -> Result<Vec<Ipv4Addr>, CampusDnsFailure> {
    if servers.is_empty() {
        return Err(CampusDnsFailure::NoServers);
    }
    let mut path_failure = CampusDnsFailure::NotAttempted;
    for (index, &server) in servers.iter().enumerate() {
        let Ok(remaining) = remaining_until(deadline) else {
            break;
        };
        let timeout = (remaining / (servers.len() - index) as u32).min(DNS_QUERY_TIMEOUT);
        let result = match path {
            CampusDnsPath::Wifi => Some(backends.udp(host, server, timeout)),
            CampusDnsPath::DefaultRoute => backends.udp_unbound(host, server, timeout),
        };
        let failure = match result {
            None => break,
            Some(Ok(_)) if Instant::now() >= deadline => CampusDnsFailure::Timeout,
            Some(Ok(addrs)) if !addrs.is_empty() => return Ok(addrs),
            Some(Ok(_)) => CampusDnsFailure::NoAddress,
            Some(Err(err)) if is_timeout_io(&err) => CampusDnsFailure::Timeout,
            Some(Err(err)) => match err.kind() {
                io::ErrorKind::PermissionDenied => CampusDnsFailure::AccessDenied,
                io::ErrorKind::InvalidData => CampusDnsFailure::InvalidReply,
                _ => CampusDnsFailure::Io,
            },
        };
        path_failure = if path_failure == CampusDnsFailure::NotAttempted || path_failure == failure
        {
            failure
        } else {
            CampusDnsFailure::Mixed
        };
    }
    Err(path_failure)
}

pub(crate) struct TierOutcome {
    pub result: Result<Vec<Ipv4Addr>, TransportError>,
    /// 本轮真的尝试过 UDP:53 且全部失败（用于设置退避）。
    pub udp_failed: bool,
}

pub(crate) fn is_campus_local_host(host: &str) -> bool {
    let normalized = host.trim_end_matches('.');
    normalized.to_ascii_lowercase().ends_with(".csust.edu.cn")
        || normalized.eq_ignore_ascii_case("csust.edu.cn")
}

/// 公网 DNS：绑定网卡 UDP:53 → 系统解析（剔除 Fake-IP）→ 绑定网卡 DoH。
/// 解析阶段的任何失败都归为 `TransportError::Dns`，绝不冒充“链路/门户故障”，
/// 这样策略层才能把纯 DNS 故障与真实断网区分开。
pub(crate) fn resolve_with_tiers(
    backends: &dyn DnsBackends,
    host: &str,
    deadline: Instant,
    skip_udp: bool,
    udp_servers: &[Ipv4Addr],
) -> TierOutcome {
    let mut last_err = String::from("无可用 DNS 响应");
    let mut udp_attempted = false;

    if !skip_udp {
        for &dns in udp_servers.iter().take(2) {
            let Ok(remaining) = remaining_until(deadline) else {
                break;
            };
            udp_attempted = true;
            let query_timeout = remaining.min(DNS_QUERY_TIMEOUT);
            match backends.udp(host, dns, query_timeout) {
                Ok(addrs) if !addrs.is_empty() && Instant::now() < deadline => {
                    return TierOutcome {
                        result: Ok(addrs),
                        udp_failed: false,
                    };
                }
                Ok(_) => last_err = format!("DNS {dns} 返回空地址列表"),
                Err(e) => last_err = format!("DNS {dns}: {e}"),
            }
        }
    }

    if let Ok(remaining) = remaining_until(deadline)
        && let Some(addrs) = backends.system(host, (remaining / 2).min(DNS_QUERY_TIMEOUT))
        && Instant::now() < deadline
    {
        return TierOutcome {
            result: Ok(addrs),
            udp_failed: udp_attempted,
        };
    }

    if let Ok(remaining) = remaining_until(deadline)
        && let Ok(doh_addrs) = backends.doh(host, remaining.min(Duration::from_secs(1)))
        && !doh_addrs.is_empty()
        && Instant::now() < deadline
    {
        return TierOutcome {
            result: Ok(doh_addrs),
            udp_failed: udp_attempted,
        };
    }

    if Instant::now() >= deadline {
        last_err.push_str("（解析阶段超出时间预算）");
    }
    TierOutcome {
        result: Err(TransportError::Dns(last_err)),
        udp_failed: udp_attempted,
    }
}

impl DnsBackends for DirectHttpClient {
    fn udp(&self, host: &str, server: Ipv4Addr, timeout: Duration) -> io::Result<Vec<Ipv4Addr>> {
        self.query_dns_server(host, server, timeout, true)
    }

    fn udp_unbound(
        &self,
        host: &str,
        server: Ipv4Addr,
        timeout: Duration,
    ) -> Option<io::Result<Vec<Ipv4Addr>>> {
        Some(self.query_dns_server(host, server, timeout, false))
    }

    fn system(&self, host: &str, budget: Duration) -> Option<Vec<Ipv4Addr>> {
        system_dns_with_budget(host, budget)
    }

    fn doh(&self, host: &str, timeout: Duration) -> Result<Vec<Ipv4Addr>, TransportError> {
        self.query_pinned_doh(host, timeout)
    }
}

impl DirectHttpClient {
    pub fn from_link(link: &WifiLink) -> Result<Self, TransportError> {
        let Some(local_ip) = link.address else {
            return Err(TransportError::Connect("Wi-Fi 尚未获得 IPv4 地址".into()));
        };
        if link.if_index == 0 {
            return Err(TransportError::Connect("Wi-Fi 网卡索引无效".into()));
        }
        Ok(Self {
            local_ip,
            if_index: link.if_index,
            dns_servers: link.dns_servers.clone(),
            dns_cache: Mutex::new(HashMap::new()),
            dns_backoff: Mutex::new(DnsBackoff::default()),
            campus_dns_preference: Mutex::new(CampusDnsPreference::default()),
            portal_history: None,
        })
    }

    fn resolve_host(
        &self,
        resolver: &dyn DnsBackends,
        host: &str,
        deadline: Instant,
        stage: &mut HttpStage,
        allow_portal_history: bool,
    ) -> Result<(Vec<Ipv4Addr>, AddressSource), TransportError> {
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            return Ok((vec![ip], AddressSource::Dns));
        }
        let key = host.to_ascii_lowercase();
        let mut stale_campus_addrs = None;
        if let Ok(cache) = self.dns_cache.lock()
            && let Some((until, addrs)) = cache.get(&key)
        {
            if *until > Instant::now() {
                return Ok((addrs.clone(), AddressSource::Dns));
            }
            if is_campus_local_host(host) && !addrs.is_empty() {
                stale_campus_addrs = Some(addrs.clone());
            }
        }

        let now = Instant::now();
        if is_campus_local_host(host) {
            let first = self
                .campus_dns_preference
                .lock()
                .map_or(CampusDnsPath::Wifi, |preference| preference.first_path(now));
            return match resolve_campus_dns(resolver, host, deadline, first, &self.dns_servers) {
                Ok((path, addrs)) => {
                    if let Ok(mut preference) = self.campus_dns_preference.lock() {
                        preference.record_success(first, path, Instant::now());
                    }
                    Ok((self.cache_dns(key, addrs), AddressSource::Dns))
                }
                Err(diagnostic) => {
                    if allow_portal_history && let Some(history) = &self.portal_history {
                        let addrs = history.candidates(Utc::now());
                        if !addrs.is_empty() {
                            return Ok((addrs, AddressSource::PortalHistory(diagnostic)));
                        }
                    }
                    // Keep the same-association cache available for the TLS-verified portal request.
                    if let Some(addrs) = stale_campus_addrs {
                        return Ok((addrs, AddressSource::SameLinkCache));
                    }
                    *stage = HttpStage::CampusDns(diagnostic);
                    Err(TransportError::Dns(diagnostic.to_string()))
                }
            };
        }
        let skip_udp = self
            .dns_backoff
            .lock()
            .map(|backoff| backoff.active(now))
            .unwrap_or(false);
        let outcome = resolve_with_tiers(resolver, host, deadline, skip_udp, &self.dns_servers);
        if outcome.udp_failed
            && let Ok(mut backoff) = self.dns_backoff.lock()
        {
            backoff.note_udp_failure(Instant::now());
        }
        outcome
            .result
            .map(|addrs| (self.cache_dns(key, addrs), AddressSource::Dns))
    }

    fn cache_dns(&self, key: String, addrs: Vec<Ipv4Addr>) -> Vec<Ipv4Addr> {
        if let Ok(mut cache) = self.dns_cache.lock() {
            cache.insert(key, (Instant::now() + DNS_CACHE_TTL, addrs.clone()));
        }
        addrs
    }

    /// 经绑定 Wi-Fi 网卡的 443 端口依次请求多个公共 DoH 端点（绕过 WFP 53 端口拦截与单点故障）。
    fn query_pinned_doh(
        &self,
        host: &str,
        timeout: Duration,
    ) -> Result<Vec<Ipv4Addr>, TransportError> {
        let deadline = Instant::now() + timeout;
        resolve_doh_with_servers(&DOH_SERVER_IPS, deadline, |server_ip, step_deadline| {
            self.query_pinned_doh_server(server_ip, host, step_deadline)
        })
    }

    fn query_pinned_doh_server(
        &self,
        doh_ip: Ipv4Addr,
        host: &str,
        deadline: Instant,
    ) -> Result<Vec<Ipv4Addr>, TransportError> {
        let tcp = self.connect_tcp(&[doh_ip], 443, deadline)?;
        let ip_str = doh_ip.to_string();
        let (host_header, path) = if doh_ip == DOH_SERVER_IPS[1] {
            ("cloudflare-dns.com", "/dns-query")
        } else {
            (ip_str.as_str(), "/resolve")
        };
        let mut tls = connect_tls(tcp, host_header, deadline)?;
        let req = doh_request(host_header, path, host);
        let resp = send_and_read_http(&mut tls, req.as_bytes(), deadline)?;
        if resp.status != 200 {
            return Err(TransportError::Dns(format!(
                "DoH({ip_str}) HTTP {}",
                resp.status
            )));
        }
        parse_doh_json_a_records(&resp.decode_text()).map_err(TransportError::Dns)
    }

    fn query_dns_server(
        &self,
        host: &str,
        dns_server: Ipv4Addr,
        timeout: Duration,
        pinned: bool,
    ) -> io::Result<Vec<Ipv4Addr>> {
        let deadline = Instant::now() + timeout;
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        if pinned {
            pin_socket_v4(&sock, self.if_index, self.local_ip)?;
        }
        let udp: UdpSocket = sock.into();
        udp.set_write_timeout(Some(timeout))?;
        udp.connect(SocketAddr::V4(SocketAddrV4::new(dns_server, 53)))?;

        let tx_id = pseudo_rand_u16();
        let query = build_dns_a_query(host, tx_id)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        udp.send(&query)?;

        let remaining = remaining_until(deadline)
            .map_err(|err| io::Error::new(io::ErrorKind::TimedOut, err))?;
        udp.set_read_timeout(Some(remaining))?;
        let mut buf = [0u8; 4096];
        let n = udp.recv(&mut buf)?;
        remaining_until(deadline).map_err(|err| io::Error::new(io::ErrorKind::TimedOut, err))?;
        parse_dns_a_response(&buf[..n], tx_id, host)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    fn connect_tcp(
        &self,
        addrs: &[Ipv4Addr],
        port: u16,
        deadline: Instant,
    ) -> Result<TcpStream, TransportError> {
        let mut last_err = None;
        let mut all_unreachable = true;
        for &ip in addrs {
            let remaining = remaining_until(deadline)?;
            let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
                .map_err(|e| TransportError::Connect(e.to_string()))?;
            pin_socket_v4(&sock, self.if_index, self.local_ip)
                .map_err(|e| TransportError::Connect(e.to_string()))?;
            let remote = SockAddr::from(SocketAddrV4::new(ip, port));
            match sock.connect_timeout(&remote, remaining) {
                Ok(()) => {
                    let stream: TcpStream = sock.into();
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(e) => {
                    all_unreachable &= e.kind() == io::ErrorKind::TimedOut
                        || matches!(e.raw_os_error(), Some(10051 | 10060 | 10065));
                    last_err = Some(e);
                }
            }
        }
        match last_err {
            Some(e) if all_unreachable => Err(TransportError::TcpUnreachable(e.to_string())),
            Some(e) => Err(TransportError::Connect(e.to_string())),
            None => Err(TransportError::Connect("没有可连接的 IPv4 地址".into())),
        }
    }
}

impl HttpTransport for DirectHttpClient {
    fn get(&self, url: &str, timeout: Duration) -> Result<HttpResponse, TransportError> {
        self.get_with_stage(url, timeout, &mut HttpStage::Unknown)
    }

    fn portal_history(&self) -> Option<&PortalAddressHistory> {
        self.portal_history.as_ref()
    }

    fn portal_history_mut(&mut self) -> Option<&mut PortalAddressHistory> {
        self.portal_history.as_mut()
    }

    fn get_with_stage(
        &self,
        url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
    ) -> Result<HttpResponse, TransportError> {
        self.request(url, timeout, stage, &mut || Ok(()))
    }

    fn submit(
        &self,
        url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
        before_write: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<HttpResponse, TransportError> {
        let mut submitted = false;
        let result = self.request(url, timeout, stage, &mut || {
            before_write()?;
            submitted = true;
            Ok(())
        });
        match result {
            Err(e) if !submitted && !matches!(e, TransportError::SubmitAborted(_)) => {
                Err(TransportError::BeforeSubmit(e.to_string()))
            }
            other => other,
        }
    }
}

impl DirectHttpClient {
    fn request(
        &self,
        raw_url: &str,
        timeout: Duration,
        stage: &mut HttpStage,
        before_write: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<HttpResponse, TransportError> {
        let deadline = Instant::now() + timeout;
        *stage = HttpStage::Setup;
        // Callers supply an encoded query. Keep it out of Url's unzeroized allocation.
        let (base_url, query) = raw_url
            .split_once('?')
            .map_or((raw_url, None), |(base, q)| (base, Some(q)));
        let parsed = Url::parse(base_url).map_err(|e| TransportError::InvalidUrl(e.to_string()))?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(TransportError::InvalidUrl("不支持的协议".into()));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| TransportError::InvalidUrl("缺少主机名".into()))?;
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| TransportError::InvalidUrl("缺少端口".into()))?;
        let host_header = parsed
            .port()
            .map_or_else(|| host.to_string(), |port| format!("{host}:{port}"));
        let raw_query = query.unwrap_or_default();
        if raw_query
            .bytes()
            .any(|b| b.is_ascii_control() || b == b' ' || b == b'#')
        {
            return Err(TransportError::InvalidUrl("请求查询参数未编码".into()));
        }

        *stage = HttpStage::Dns;
        let is_portal = scheme == "https" && host == PORTAL_HOST && matches!(port, 443 | 802);
        let (addrs, source) = self.resolve_host(self, host, deadline, stage, is_portal)?;
        let (mut stream, http_stage): (Box<dyn HttpStream>, _) = match source {
            AddressSource::PortalHistory(diagnostic) => {
                *stage = HttpStage::PortalHistoryFailed(diagnostic);
                let (ip, tls) = self
                    .connect_portal_history(&addrs, host, port, deadline)
                    .ok_or_else(|| TransportError::Dns(stage.to_string()))?;
                (Box::new(tls), HttpStage::PortalHistoryHttp(ip))
            }
            _ => {
                *stage = HttpStage::Tcp;
                let tcp = self.connect_tcp(&addrs, port, deadline)?;
                let observed_peer = match tcp.peer_addr() {
                    Ok(SocketAddr::V4(peer)) if is_portal && source == AddressSource::Dns => {
                        HttpStage::PortalDnsHttp(*peer.ip())
                    }
                    _ if is_portal && source == AddressSource::SameLinkCache => {
                        HttpStage::PortalSameLinkHttp
                    }
                    _ => HttpStage::Http,
                };
                if scheme == "https" {
                    *stage = HttpStage::Tls;
                    (Box::new(connect_tls(tcp, host, deadline)?), observed_peer)
                } else {
                    (Box::new(DeadlineStream { tcp, deadline }), observed_peer)
                }
            }
        };
        let path = parsed.path();
        let query_separator = if query.is_some() { "?" } else { "" };
        let request = Zeroizing::new(format!(
            "GET {path}{query_separator}{raw_query} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: Veyrix/0.1\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
        ));
        *stage = HttpStage::BeforeWrite;
        remaining_until(deadline)?;
        before_write().map_err(TransportError::SubmitAborted)?;
        *stage = http_stage;
        send_and_read_http(&mut stream, request.as_bytes(), deadline)
    }

    fn connect_portal_history(
        &self,
        addrs: &[Ipv4Addr],
        host: &str,
        port: u16,
        deadline: Instant,
    ) -> Option<(Ipv4Addr, TlsStream<DeadlineStream>)> {
        let (ip, mut tls) = try_portal_addresses(addrs, deadline, |addr, attempt_deadline| {
            let tcp = self.connect_tcp(&[addr], port, attempt_deadline)?;
            Ok((addr, connect_tls(tcp, host, attempt_deadline)?))
        })?;
        tls.get_mut().deadline = deadline;
        Some((ip, tls))
    }
}

fn try_portal_addresses<T>(
    addrs: &[Ipv4Addr],
    deadline: Instant,
    mut connect: impl FnMut(Ipv4Addr, Instant) -> Result<T, TransportError>,
) -> Option<T> {
    for (index, &addr) in addrs.iter().enumerate() {
        let remaining = remaining_until(deadline).ok()?;
        let attempt_deadline = deadline - remaining + remaining / (addrs.len() - index) as u32;
        if let Ok(connection) = connect(addr, attempt_deadline) {
            return Some(connection);
        }
    }
    None
}

trait HttpStream: Read + Write {}
impl<T: Read + Write> HttpStream for T {}

struct DeadlineStream {
    tcp: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        remaining_until(self.deadline)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "I/O deadline elapsed"))
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.tcp
            .set_read_timeout(Some(self.remaining()?.max(Duration::from_millis(1))))?;
        self.tcp.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp
            .set_write_timeout(Some(self.remaining()?.max(Duration::from_millis(1))))?;
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.remaining()?;
        self.tcp.flush()
    }
}

fn connect_tls(
    tcp: TcpStream,
    host: &str,
    deadline: Instant,
) -> Result<TlsStream<DeadlineStream>, TransportError> {
    let cred = SchannelCred::builder()
        .acquire(Direction::Outbound)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    let tls = TlsBuilder::new()
        .domain(host)
        .connect(cred, DeadlineStream { tcp, deadline })
        .map_err(|err| match err {
            HandshakeError::Failure(e) => TransportError::Tls(e.to_string()),
            HandshakeError::Interrupted(_) => TransportError::Tls("TLS 握手意外中断".into()),
        })?;
    remaining_until(deadline)?;
    Ok(tls)
}

fn doh_request(host_header: &str, path: &str, host: &str) -> String {
    let encoded_host: String = url::form_urlencoded::byte_serialize(host.as_bytes()).collect();
    format!(
        "GET {path}?name={encoded_host}&type=1 HTTP/1.1\r\nHost: {host_header}\r\nAccept: application/dns-json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    )
}

/// 在总时间预算内依次尝试多个 DoH 服务器，任一返回非空有效 IPv4 即成功。
pub(crate) fn resolve_doh_with_servers<F>(
    servers: &[Ipv4Addr],
    deadline: Instant,
    mut query_one: F,
) -> Result<Vec<Ipv4Addr>, TransportError>
where
    F: FnMut(Ipv4Addr, Instant) -> Result<Vec<Ipv4Addr>, TransportError>,
{
    let mut last_err = TransportError::Dns("未配置可用的 DoH 服务器".into());
    for (idx, &server) in servers.iter().enumerate() {
        let Ok(remaining) = remaining_until(deadline) else {
            break;
        };
        let left_count = (servers.len() - idx) as u32;
        let share = remaining / left_count;
        let step_deadline = deadline - (remaining - share);
        match query_one(server, step_deadline) {
            Ok(addrs) if !addrs.is_empty() && Instant::now() < step_deadline => return Ok(addrs),
            Ok(_) if Instant::now() >= step_deadline => {
                last_err = TransportError::Dns(format!("DoH({server}) 超出时间预算"));
            }
            Ok(_) => last_err = TransportError::Dns(format!("DoH({server}) 返回空地址列表")),
            Err(err) => last_err = TransportError::Dns(format!("DoH({server}): {err}")),
        }
    }
    Err(last_err)
}

fn send_and_read_http<S: Read + Write>(
    stream: &mut S,
    req_bytes: &[u8],
    deadline: Instant,
) -> Result<HttpResponse, TransportError> {
    remaining_until(deadline)?;
    stream.write_all(req_bytes).map_err(classify_io_err)?;
    stream.flush().map_err(classify_io_err)?;

    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        remaining_until(deadline)?;
        let n = stream.read(&mut chunk).map_err(classify_io_err)?;
        if n == 0 {
            return Err(TransportError::InvalidResponse(
                "对端在返回响应头前关闭连接".into(),
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err(TransportError::InvalidResponse(
                "HTTP 响应头超出上限".into(),
            ));
        }
    };

    let (status, headers) = parse_response_head(&raw[..header_end])?;
    let initial_body = raw[header_end + 4..].to_vec();
    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let content_length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| {
            v.trim()
                .parse::<usize>()
                .map_err(|_| TransportError::InvalidResponse("Content-Length 无效".into()))
        })
        .transpose()?;

    if let Some(len) = content_length
        && len > MAX_BODY_BYTES
    {
        return Err(TransportError::InvalidResponse(
            "HTTP 响应体超过 512KB 上限".into(),
        ));
    }

    let body = if is_chunked {
        read_chunked_body(stream, initial_body, deadline)?
    } else if let Some(expected_len) = content_length {
        read_exact_body(stream, initial_body, expected_len, deadline)?
    } else if (300..400).contains(&status) || status == 204 || status == 304 {
        // 校园网关 302 重定向经常不带 Content-Length 且不立刻发 FIN，拿到头部即可返回。
        initial_body
    } else {
        read_until_eof(stream, initial_body, deadline)?
    };

    remaining_until(deadline)?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn read_exact_body<S: Read>(
    stream: &mut S,
    mut buf: Vec<u8>,
    expected: usize,
    deadline: Instant,
) -> Result<Vec<u8>, TransportError> {
    if buf.len() >= expected {
        buf.truncate(expected);
        return Ok(buf);
    }
    let mut tmp = [0u8; 4096];
    while buf.len() < expected {
        remaining_until(deadline)?;
        let need = (expected - buf.len()).min(tmp.len());
        let n = stream.read(&mut tmp[..need]).map_err(classify_io_err)?;
        if n == 0 {
            return Err(TransportError::InvalidResponse(
                "HTTP 响应体被提前截断".into(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(buf)
}

fn read_until_eof<S: Read>(
    stream: &mut S,
    mut buf: Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, TransportError> {
    if buf.len() > MAX_BODY_BYTES {
        return Err(TransportError::InvalidResponse(
            "HTTP 响应体超过 512KB 上限".into(),
        ));
    }
    let mut tmp = [0u8; 4096];
    loop {
        remaining_until(deadline)?;
        let n = match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset && !buf.is_empty() => break,
            Err(e) => return Err(classify_io_err(e)),
        };
        if buf.len() + n > MAX_BODY_BYTES {
            return Err(TransportError::InvalidResponse(
                "HTTP 响应体超过 512KB 上限".into(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(buf)
}

fn read_chunked_body<S: Read>(
    stream: &mut S,
    mut raw: Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, TransportError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut tmp = [0u8; 4096];

    loop {
        // 读取块长度行（直到 \r\n）
        let line_end = loop {
            if let Some(rel) = find_crlf(&raw[cursor..]) {
                break cursor + rel;
            }
            remaining_until(deadline)?;
            let n = stream.read(&mut tmp).map_err(classify_io_err)?;
            if n == 0 {
                return Err(TransportError::InvalidResponse(
                    "分块响应在块头处截断".into(),
                ));
            }
            raw.extend_from_slice(&tmp[..n]);
            if raw.len() > MAX_BODY_BYTES * 2 {
                return Err(TransportError::InvalidResponse("分块响应超过上限".into()));
            }
        };

        let size_line = std::str::from_utf8(&raw[cursor..line_end])
            .map_err(|_| TransportError::InvalidResponse("分块大小不是有效 ASCII".into()))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| TransportError::InvalidResponse("分块大小不是有效十六进制数".into()))?;
        cursor = line_end + 2;

        if chunk_size == 0 {
            break;
        }
        if out.len() + chunk_size > MAX_BODY_BYTES {
            return Err(TransportError::InvalidResponse(
                "分块响应体超过 512KB 上限".into(),
            ));
        }

        let needed = cursor + chunk_size + 2;
        while raw.len() < needed {
            remaining_until(deadline)?;
            let n = stream.read(&mut tmp).map_err(classify_io_err)?;
            if n == 0 {
                return Err(TransportError::InvalidResponse("分块数据被提前截断".into()));
            }
            raw.extend_from_slice(&tmp[..n]);
        }

        out.extend_from_slice(&raw[cursor..cursor + chunk_size]);
        if &raw[cursor + chunk_size..cursor + chunk_size + 2] != b"\r\n" {
            return Err(TransportError::InvalidResponse("分块结尾缺少 CRLF".into()));
        }
        cursor += chunk_size + 2;
    }
    Ok(out)
}

pub fn parse_response_head(head: &[u8]) -> Result<(u16, Vec<(String, String)>), TransportError> {
    let text = std::str::from_utf8(head)
        .map_err(|_| TransportError::InvalidResponse("HTTP 响应头编码无效".into()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| TransportError::InvalidResponse("缺少 HTTP 状态行".into()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(TransportError::InvalidResponse("非 HTTP/1.x 响应".into()));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| TransportError::InvalidResponse("无法解析 HTTP 状态码".into()))?;

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((status, headers))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn extract_charset(content_type: &str) -> Option<&str> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            return Some(v.trim().trim_matches('"').trim_matches('\''));
        }
    }
    None
}

fn pin_socket_v4(sock: &Socket, if_index: u32, local_ip: Ipv4Addr) -> io::Result<()> {
    // Windows IP_UNICAST_IF 接收网络字节序（大端）的 DWORD 接口索引。
    let be_index = if_index.to_be();
    let rc = unsafe {
        setsockopt(
            sock.as_raw_socket() as usize,
            IPPROTO_IP,
            IP_UNICAST_IF,
            (&be_index as *const u32).cast::<u8>(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    sock.bind(&SockAddr::from(SocketAddrV4::new(local_ip, 0)))?;
    Ok(())
}

fn remaining_until(deadline: Instant) -> Result<Duration, TransportError> {
    let now = Instant::now();
    if now >= deadline {
        Err(TransportError::Timeout("超出阶段时间预算".into()))
    } else {
        Ok(deadline - now)
    }
}

fn is_timeout_io(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn classify_io_err(err: io::Error) -> TransportError {
    if is_timeout_io(&err) {
        TransportError::Timeout(err.to_string())
    } else {
        TransportError::Io(err.to_string())
    }
}

fn pseudo_rand_u16() -> u16 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let v = (RandomState::new().build_hasher().finish() & 0xffff) as u16;
    if v == 0 { 1 } else { v }
}

pub fn is_usable_resolved_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_fake_ip = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    !is_fake_ip
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
}

// Winsock's synchronous system resolver has no caller deadline. Bound the
// wait and the total number of system lookups still outstanding after timeout.
fn system_dns_with_budget(host: &str, budget: Duration) -> Option<Vec<Ipv4Addr>> {
    static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    let deadline = Instant::now() + budget;
    IN_FLIGHT
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < 4).then_some(n + 1)
        })
        .ok()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let host = host.to_owned();
    if std::thread::Builder::new()
        .spawn(move || {
            let result = resolve_system_real_ipv4(&host);
            IN_FLIGHT.fetch_sub(1, Ordering::Release);
            let _ = tx.send(result);
        })
        .is_err()
    {
        IN_FLIGHT.fetch_sub(1, Ordering::Release);
        return None;
    }
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

fn resolve_system_real_ipv4(host: &str) -> Option<Vec<Ipv4Addr>> {
    use std::net::ToSocketAddrs;
    let iter = (host, 0u16).to_socket_addrs().ok()?;
    let mut out = Vec::new();
    for sa in iter {
        if let SocketAddr::V4(v4) = sa {
            let ip = *v4.ip();
            if is_usable_resolved_ipv4(ip) && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn parse_doh_json_a_records(body: &str) -> Result<Vec<Ipv4Addr>, String> {
    let val: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("DoH JSON 解析失败：{e}"))?;
    let Some(answers) = val.get("Answer").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut ips = Vec::new();
    for ans in answers {
        if ans.get("type").and_then(|v| v.as_u64()) == Some(1)
            && let Some(data) = ans.get("data").and_then(|v| v.as_str())
            && let Ok(ip) = data.parse::<Ipv4Addr>()
            && is_usable_resolved_ipv4(ip)
            && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    }
    Ok(ips)
}

// ---------------------------------------------------------------------------
// 精简 RFC 1035 DNS A 记录查询与解析（确保 DNS 不走系统默认路由/TUN）
// ---------------------------------------------------------------------------

pub fn build_dns_a_query(host: &str, id: u16) -> Result<Vec<u8>, String> {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return Err("DNS 域名无效".into());
    }
    let mut packet = Vec::with_capacity(64);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&[0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in trimmed.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err("DNS 标签长度非法".into());
        }
        packet.push(bytes.len() as u8);
        packet.extend_from_slice(bytes);
    }
    packet.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x01]);
    Ok(packet)
}

pub fn parse_dns_a_response(
    data: &[u8],
    expected_id: u16,
    expected_host: &str,
) -> Result<Vec<Ipv4Addr>, String> {
    if data.len() < 12 {
        return Err("DNS 响应过短".into());
    }
    let id = u16::from_be_bytes([data[0], data[1]]);
    if id != expected_id {
        return Err("DNS 事务 ID 不匹配".into());
    }
    // QR=1, Opcode=0, TC=0, RCODE=0
    if (data[2] & 0xf8) != 0x80 || (data[2] & 0x02) != 0 || (data[3] & 0x0f) != 0 {
        return Err("DNS 响应标志异常".into());
    }
    let qdcount = u16::from_be_bytes([data[4], data[5]]);
    let ancount = u16::from_be_bytes([data[6], data[7]]);
    if qdcount != 1 {
        return Err("DNS 问题数不为 1".into());
    }

    let mut offset = 12usize;
    let question = read_dns_name(data, &mut offset)?;
    if offset + 4 > data.len() {
        return Err("DNS 问题段截断".into());
    }
    let qtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
    let qclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
    if qtype != 1 || qclass != 1 {
        return Err("DNS 问题不是 IN A".into());
    }
    if !question.eq_ignore_ascii_case(expected_host.trim_end_matches('.')) {
        return Err("DNS 响应域名与请求不匹配".into());
    }
    offset += 4;

    let mut a_records: Vec<(String, Ipv4Addr)> = Vec::new();
    let mut cnames: Vec<(String, String)> = Vec::new();
    for _ in 0..ancount {
        let owner = read_dns_name(data, &mut offset)?;
        if offset + 10 > data.len() {
            return Err("DNS 回答头截断".into());
        }
        let rtype = u16::from_be_bytes([data[offset], data[offset + 1]]);
        let rclass = u16::from_be_bytes([data[offset + 2], data[offset + 3]]);
        let rdlen = u16::from_be_bytes([data[offset + 8], data[offset + 9]]) as usize;
        offset += 10;
        if offset + rdlen > data.len() {
            return Err("DNS 回答载荷截断".into());
        }
        if rtype == 1 && rclass == 1 && rdlen == 4 {
            a_records.push((
                owner.to_ascii_lowercase(),
                Ipv4Addr::new(
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ),
            ));
        } else if rtype == 5 && rclass == 1 {
            let mut cname_off = offset;
            let target = read_dns_name(data, &mut cname_off)?;
            if cname_off != offset + rdlen {
                return Err("DNS CNAME 长度不一致".into());
            }
            cnames.push((owner.to_ascii_lowercase(), target.to_ascii_lowercase()));
        }
        offset += rdlen;
    }

    let mut allowed = HashSet::new();
    allowed.insert(question.to_ascii_lowercase());
    for _ in 0..cnames.len() {
        for (owner, target) in &cnames {
            if allowed.contains(owner) {
                allowed.insert(target.clone());
            }
        }
    }

    let mut result = Vec::new();
    for (owner, ip) in a_records {
        if allowed.contains(&owner) && is_usable_resolved_ipv4(ip) && !result.contains(&ip) {
            result.push(ip);
        }
    }
    Ok(result)
}

fn read_dns_name(data: &[u8], offset: &mut usize) -> Result<String, String> {
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = *offset;
    let mut jumped = false;

    for _ in 0..128 {
        if cursor >= data.len() || !seen.insert(cursor) {
            return Err("DNS 域名指针越界或循环".into());
        }
        let len = data[cursor] as usize;
        cursor += 1;
        if !jumped {
            *offset = cursor;
        }
        if len == 0 {
            return Ok(labels.join("."));
        }
        if (len & 0xc0) == 0xc0 {
            if cursor >= data.len() {
                return Err("DNS 压缩指针截断".into());
            }
            let ptr_target = ((len & 0x3f) << 8) | (data[cursor] as usize);
            cursor += 1;
            if !jumped {
                *offset = cursor;
            }
            jumped = true;
            cursor = ptr_target;
            continue;
        }
        if len > 63 || cursor + len > data.len() {
            return Err("DNS 标签越界".into());
        }
        let label = std::str::from_utf8(&data[cursor..cursor + len])
            .map_err(|_| "DNS 标签编码无效".to_string())?;
        labels.push(label.to_string());
        cursor += len;
        if !jumped {
            *offset = cursor;
        }
    }
    Err("DNS 域名过长".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn dns_query_and_cname_response_roundtrip() {
        let q = build_dns_a_query("www.baidu.com", 0x1234).unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]);

        // 构造包含 CNAME + 指针压缩 + A 记录的 DNS 响应
        let mut resp = Vec::new();
        resp.extend_from_slice(&[
            0x12, 0x34, 0x81, 0x80, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
        ]);
        // Question: www.baidu.com IN A (offset 12)
        resp.extend_from_slice(&[3]);
        resp.extend_from_slice(b"www");
        resp.extend_from_slice(&[5]);
        resp.extend_from_slice(b"baidu");
        resp.extend_from_slice(&[3]);
        resp.extend_from_slice(b"com");
        resp.extend_from_slice(&[0, 0, 1, 0, 1]);
        // Answer 1: ptr 12 -> CNAME a.shifen.com
        resp.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60]);
        let cname_start = resp.len() + 2;
        let cname_rdata = [
            1, b'a', 6, b's', b'h', b'i', b'f', b'e', b'n', 3, b'c', b'o', b'm', 0,
        ];
        resp.extend_from_slice(&(cname_rdata.len() as u16).to_be_bytes());
        resp.extend_from_slice(&cname_rdata);
        // Answer 2: ptr cname_start -> A 110.242.68.3
        resp.extend_from_slice(&[
            0xc0,
            cname_start as u8,
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            60,
            0,
            4,
            110,
            242,
            68,
            3,
        ]);

        let addrs = parse_dns_a_response(&resp, 0x1234, "www.baidu.com").unwrap();
        assert_eq!(addrs, vec![Ipv4Addr::new(110, 242, 68, 3)]);
    }

    #[test]
    fn http_chunked_and_gbk_decoding() {
        let gbk_bytes = encoding_rs::GBK
            .encode("只能绑定指定的VLAN设备")
            .0
            .into_owned();
        let hex_len = format!("{:x}", gbk_bytes.len());
        let mut wire = Vec::new();
        wire.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: text/javascript; charset=gb2312\r\nTransfer-Encoding: chunked\r\n\r\n");
        wire.extend_from_slice(hex_len.as_bytes());
        wire.extend_from_slice(b"\r\n");
        wire.extend_from_slice(&gbk_bytes);
        wire.extend_from_slice(b"\r\n0\r\n\r\n");

        struct MockStream(Cursor<Vec<u8>>);
        impl Read for MockStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl Write for MockStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut s = MockStream(Cursor::new(wire));
        let resp = send_and_read_http(
            &mut s,
            b"GET / HTTP/1.1\r\n\r\n",
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.decode_text(), "只能绑定指定的VLAN设备");
    }

    #[test]
    fn filters_fake_ip_and_parses_doh_json() {
        assert!(!is_usable_resolved_ipv4(Ipv4Addr::new(198, 18, 0, 3)));
        assert!(!is_usable_resolved_ipv4(Ipv4Addr::new(198, 19, 255, 1)));
        assert!(!is_usable_resolved_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(is_usable_resolved_ipv4(Ipv4Addr::new(192, 168, 7, 221)));
        assert!(is_usable_resolved_ipv4(Ipv4Addr::new(183, 2, 172, 177)));

        let sample = r#"{"Status":0,"Answer":[{"name":"www.microsoft.com.","type":5,"data":"www.microsoft.com-c-3.edgekey.net."},{"name":"e13678.dscb.akamaiedge.net.","type":1,"data":"23.48.202.98"}]}"#;
        let ips = parse_doh_json_a_records(sample).unwrap();
        assert_eq!(ips, vec![Ipv4Addr::new(23, 48, 202, 98)]);
    }

    struct FakeDns {
        udp: Result<Vec<Ipv4Addr>, String>,
        udp_unbound: Option<Result<Vec<Ipv4Addr>, String>>,
        system: Option<Vec<Ipv4Addr>>,
        doh: Result<Vec<Ipv4Addr>, TransportError>,
        udp_calls: std::sync::atomic::AtomicU32,
        udp_unbound_calls: std::sync::atomic::AtomicU32,
        system_calls: std::sync::atomic::AtomicU32,
        doh_calls: std::sync::atomic::AtomicU32,
        udp_budgets: Mutex<Vec<Duration>>,
    }

    impl FakeDns {
        fn new(
            udp: Result<Vec<Ipv4Addr>, String>,
            system: Option<Vec<Ipv4Addr>>,
            doh: Result<Vec<Ipv4Addr>, TransportError>,
        ) -> Self {
            Self {
                udp,
                udp_unbound: None,
                system,
                doh,
                udp_calls: std::sync::atomic::AtomicU32::new(0),
                udp_unbound_calls: std::sync::atomic::AtomicU32::new(0),
                system_calls: std::sync::atomic::AtomicU32::new(0),
                doh_calls: std::sync::atomic::AtomicU32::new(0),
                udp_budgets: Mutex::new(Vec::new()),
            }
        }

        fn with_udp_unbound(mut self, result: Result<Vec<Ipv4Addr>, String>) -> Self {
            self.udp_unbound = Some(result);
            self
        }

        fn calls(&self) -> (u32, u32, u32) {
            (
                self.udp_calls.load(std::sync::atomic::Ordering::SeqCst),
                self.system_calls.load(std::sync::atomic::Ordering::SeqCst),
                self.doh_calls.load(std::sync::atomic::Ordering::SeqCst),
            )
        }

        fn unbound_calls(&self) -> u32 {
            self.udp_unbound_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl DnsBackends for FakeDns {
        fn udp(
            &self,
            _host: &str,
            _server: Ipv4Addr,
            timeout: Duration,
        ) -> io::Result<Vec<Ipv4Addr>> {
            self.udp_budgets.lock().unwrap().push(timeout);
            self.udp_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.udp.clone().map_err(io::Error::other)
        }

        fn udp_unbound(
            &self,
            _host: &str,
            _server: Ipv4Addr,
            _timeout: Duration,
        ) -> Option<io::Result<Vec<Ipv4Addr>>> {
            self.udp_unbound.as_ref().map(|res| {
                self.udp_unbound_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                res.clone().map_err(io::Error::other)
            })
        }

        fn system(&self, _host: &str, _budget: Duration) -> Option<Vec<Ipv4Addr>> {
            self.system_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.system.clone()
        }

        fn doh(&self, _host: &str, _timeout: Duration) -> Result<Vec<Ipv4Addr>, TransportError> {
            self.doh_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.doh.clone()
        }
    }

    fn tier_deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    fn real_ip() -> Vec<Ipv4Addr> {
        vec![Ipv4Addr::new(183, 2, 172, 177)]
    }

    #[test]
    fn dns_tier1_udp_success_skips_later_tiers() {
        let fake = FakeDns::new(
            Ok(real_ip()),
            Some(vec![Ipv4Addr::new(1, 1, 1, 1)]),
            Ok(vec![]),
        );
        let out = resolve_with_tiers(
            &fake,
            "www.baidu.com",
            tier_deadline(),
            false,
            &[Ipv4Addr::new(8, 8, 8, 8)],
        );
        assert_eq!(out.result.unwrap(), real_ip());
        assert!(!out.udp_failed);
        assert_eq!(fake.calls(), (1, 0, 0));
    }

    #[test]
    fn dns_tier2_system_resolution_used_when_udp_blocked_and_backoff_flag_set() {
        let fake = FakeDns::new(
            Err("WSAEACCES".into()),
            Some(vec![Ipv4Addr::new(192, 168, 7, 221)]),
            Ok(vec![]),
        );
        let out = resolve_with_tiers(
            &fake,
            "example.org",
            tier_deadline(),
            false,
            &[Ipv4Addr::new(192, 168, 1, 1)],
        );
        assert_eq!(out.result.unwrap(), vec![Ipv4Addr::new(192, 168, 7, 221)]);
        assert!(out.udp_failed, "UDP 全失败后必须标记退避");
        assert_eq!(fake.calls().2, 0, "系统解析成功时不应再走 DoH");
    }

    #[test]
    fn dns_tier3_doh_used_when_system_only_returns_fake_ip() {
        // 系统解析只拿到 Fake-IP 时由 resolve_system_real_ipv4 过滤成 None，进而触发 DoH。
        let fake = FakeDns::new(
            Err("blocked".into()),
            None,
            Ok(vec![Ipv4Addr::new(23, 48, 202, 98)]),
        );
        let out = resolve_with_tiers(
            &fake,
            "www.microsoft.com",
            tier_deadline(),
            false,
            &[Ipv4Addr::new(8, 8, 8, 8)],
        );
        assert_eq!(out.result.unwrap(), vec![Ipv4Addr::new(23, 48, 202, 98)]);
        assert_eq!(fake.calls(), (1, 1, 1));
    }

    #[test]
    fn dns_all_tiers_failure_is_classified_as_dns_not_timeout() {
        let fake = FakeDns::new(
            Err("timeout".into()),
            None,
            Err(TransportError::Dns("doh".into())),
        );
        let out = resolve_with_tiers(
            &fake,
            "www.baidu.com",
            tier_deadline(),
            false,
            &[Ipv4Addr::new(8, 8, 8, 8)],
        );
        assert!(matches!(out.result, Err(TransportError::Dns(_))));
        assert!(out.udp_failed);
    }

    #[test]
    fn dns_backoff_suppresses_udp_until_window_passes() {
        let mut backoff = DnsBackoff::default();
        let t0 = Instant::now();
        assert!(!backoff.active(t0));
        backoff.note_udp_failure(t0);
        assert!(backoff.active(t0 + Duration::from_secs(1)));
        assert!(!backoff.active(t0 + UDP_DNS_BLOCK_BACKOFF + Duration::from_secs(1)));

        let fake = FakeDns::new(Ok(real_ip()), None, Ok(vec![]));
        let out = resolve_with_tiers(
            &fake,
            "www.baidu.com",
            tier_deadline(),
            true,
            &[Ipv4Addr::new(8, 8, 8, 8)],
        );
        assert!(out.result.is_err());
        assert_eq!(fake.calls().0, 0, "退避期间不得再尝试 UDP");
    }

    #[test]
    fn doh_falls_back_to_secondary_server_when_primary_fails() {
        let mut tried = Vec::new();
        let res = resolve_doh_with_servers(
            &DOH_SERVER_IPS,
            Instant::now() + Duration::from_secs(2),
            |ip, _| {
                tried.push(ip);
                if ip == DOH_SERVER_IPS[0] {
                    Err(TransportError::Connect("primary blocked".into()))
                } else {
                    Ok(vec![Ipv4Addr::new(183, 2, 172, 177)])
                }
            },
        );
        assert_eq!(res.unwrap(), vec![Ipv4Addr::new(183, 2, 172, 177)]);
        assert_eq!(tried, DOH_SERVER_IPS.to_vec());
    }

    #[test]
    fn campus_failure_reports_both_paths_without_public_fallback() {
        let backend = FakeDns::new(
            Err("campus DNS unavailable".into()),
            Some(vec![Ipv4Addr::new(10, 0, 0, 4)]),
            Ok(vec![Ipv4Addr::new(10, 0, 0, 5)]),
        )
        .with_udp_unbound(Ok(vec![]));
        let nameserver = Ipv4Addr::new(192, 168, 1, 1);
        let failure = resolve_campus_dns(
            &backend,
            "LOGIN.CSUST.EDU.CN.",
            Instant::now() + Duration::from_secs(1),
            CampusDnsPath::Wifi,
            &[nameserver],
        )
        .unwrap_err();
        assert_eq!(backend.calls(), (1, 0, 0));
        assert_eq!(backend.unbound_calls(), 1);
        assert_eq!(failure.wifi, CampusDnsFailure::Io);
        assert_eq!(failure.default_route, CampusDnsFailure::NoAddress);
        assert_eq!(
            HttpStage::CampusDns(failure).to_string(),
            "DNS（Wi-Fi直查=网络 I/O 失败 默认路由=无可用地址）"
        );
    }

    #[test]
    fn campus_lookup_falls_back_to_unbound_wifi_dns_without_system_or_doh() {
        let campus_ip = vec![Ipv4Addr::new(192, 168, 7, 221)];
        let backend = FakeDns::new(
            Err("WFP blocked pinned UDP:53".into()),
            Some(vec![Ipv4Addr::new(10, 0, 0, 4)]),
            Ok(vec![Ipv4Addr::new(10, 0, 0, 5)]),
        )
        .with_udp_unbound(Ok(campus_ip.clone()));
        let (path, addresses) = resolve_campus_dns(
            &backend,
            "login.csust.edu.cn",
            tier_deadline(),
            CampusDnsPath::Wifi,
            &[
                Ipv4Addr::new(10, 255, 255, 25),
                Ipv4Addr::new(10, 255, 255, 26),
            ],
        )
        .unwrap();
        assert_eq!(path, CampusDnsPath::DefaultRoute);
        assert_eq!(addresses, campus_ip);
        assert_eq!(backend.calls(), (2, 0, 0));
        assert_eq!(backend.unbound_calls(), 1);
        let budgets = backend.udp_budgets.lock().unwrap();
        assert!(budgets[0] <= CAMPUS_DNS_BUDGET / 4);
        assert!(budgets[1] <= CAMPUS_DNS_BUDGET / 2);
    }

    #[test]
    fn campus_lookup_skips_unbound_fallback_when_pinned_udp_succeeds() {
        let campus_ip = vec![Ipv4Addr::new(192, 168, 7, 221)];
        let backend = FakeDns::new(
            Ok(campus_ip.clone()),
            Some(vec![Ipv4Addr::new(10, 0, 0, 4)]),
            Ok(vec![Ipv4Addr::new(10, 0, 0, 5)]),
        )
        .with_udp_unbound(Ok(vec![Ipv4Addr::new(192, 168, 7, 222)]));
        let (path, addresses) = resolve_campus_dns(
            &backend,
            "login.csust.edu.cn",
            tier_deadline(),
            CampusDnsPath::Wifi,
            &[Ipv4Addr::new(10, 255, 255, 25)],
        )
        .unwrap();
        assert_eq!(path, CampusDnsPath::Wifi);
        assert_eq!(addresses, campus_ip);
        assert_eq!(backend.calls(), (1, 0, 0));
        assert_eq!(backend.unbound_calls(), 0);
    }

    #[test]
    fn campus_default_route_preference_expires_and_can_recover_to_wifi_early() {
        let now = Instant::now();
        let mut preference = CampusDnsPreference::default();
        assert_eq!(preference.first_path(now), CampusDnsPath::Wifi);
        preference.record_success(CampusDnsPath::Wifi, CampusDnsPath::DefaultRoute, now);
        let after_cache_expiry = now + DNS_CACHE_TTL;
        assert_eq!(
            preference.first_path(after_cache_expiry),
            CampusDnsPath::DefaultRoute
        );
        preference.record_success(
            CampusDnsPath::DefaultRoute,
            CampusDnsPath::DefaultRoute,
            after_cache_expiry,
        );
        assert_eq!(
            preference.first_path(now + CAMPUS_DEFAULT_ROUTE_PREFERENCE),
            CampusDnsPath::Wifi
        );

        let backend = FakeDns::new(Ok(real_ip()), None, Ok(vec![]))
            .with_udp_unbound(Err("default route unavailable".into()));
        let (used, _) = resolve_campus_dns(
            &backend,
            "login.csust.edu.cn",
            tier_deadline(),
            preference.first_path(after_cache_expiry),
            &[Ipv4Addr::new(10, 255, 255, 25)],
        )
        .unwrap();
        assert_eq!(used, CampusDnsPath::Wifi);
        assert_eq!(backend.unbound_calls(), 1);
        assert_eq!(backend.calls(), (1, 0, 0));
        preference.record_success(CampusDnsPath::DefaultRoute, used, after_cache_expiry);
        assert_eq!(
            preference.first_path(after_cache_expiry),
            CampusDnsPath::Wifi
        );
    }

    #[test]
    fn public_lookup_never_uses_unbound_udp_fallback() {
        let doh_ip = vec![Ipv4Addr::new(23, 48, 202, 98)];
        let backend = FakeDns::new(Err("blocked".into()), None, Ok(doh_ip.clone()))
            .with_udp_unbound(Ok(vec![Ipv4Addr::new(183, 2, 172, 177)]));
        let outcome = resolve_with_tiers(
            &backend,
            "www.microsoft.com",
            tier_deadline(),
            false,
            &[Ipv4Addr::new(10, 255, 255, 25)],
        );
        assert_eq!(outcome.result.unwrap(), doh_ip);
        assert_eq!(backend.calls(), (1, 1, 1));
        assert_eq!(backend.unbound_calls(), 0);
    }

    #[test]
    fn dns_a_response_filters_fake_ip_and_loopback() {
        let mut resp = Vec::new();
        resp.extend_from_slice(&[
            0x23, 0x45, 0x81, 0x80, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
        ]);
        resp.extend_from_slice(&[5]);
        resp.extend_from_slice(b"login");
        resp.extend_from_slice(&[5]);
        resp.extend_from_slice(b"csust");
        resp.extend_from_slice(&[3]);
        resp.extend_from_slice(b"edu");
        resp.extend_from_slice(&[2]);
        resp.extend_from_slice(b"cn");
        resp.extend_from_slice(&[0, 0, 1, 0, 1]);
        // Answer 1: 198.18.0.4 (Fake-IP)
        resp.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 198, 18, 0, 4]);
        // Answer 2: 127.0.0.1 (Loopback)
        resp.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 127, 0, 0, 1]);

        let addrs = parse_dns_a_response(&resp, 0x2345, "login.csust.edu.cn").unwrap();
        assert!(addrs.is_empty(), "Fake-IP 与回环地址必须被过滤");
    }

    #[test]
    fn doh_discards_late_primary_success_and_reserves_secondary_time() {
        let stop = Instant::now() + Duration::from_millis(250);
        let address = Ipv4Addr::new(203, 0, 113, 2);
        let result = resolve_doh_with_servers(&DOH_SERVER_IPS, stop, |ip, step_stop| {
            if ip == DOH_SERVER_IPS[0] {
                assert!(step_stop < stop);
                std::thread::sleep(
                    step_stop.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
                );
                Ok(vec![Ipv4Addr::new(203, 0, 113, 1)])
            } else {
                assert_eq!(step_stop, stop);
                Ok(vec![address])
            }
        });
        assert_eq!(result.unwrap(), vec![address]);
        assert!(
            doh_request("cloudflare-dns.com", "/dns-query", "example.org").starts_with(
                "GET /dns-query?name=example.org&type=1 HTTP/1.1\r\nHost: cloudflare-dns.com\r\n"
            )
        );
    }

    #[test]
    fn doh_all_servers_failed_returns_dns_error() {
        let res = resolve_doh_with_servers(
            &DOH_SERVER_IPS,
            Instant::now() + Duration::from_secs(2),
            |ip, _| Err(TransportError::Timeout(format!("{ip} timeout"))),
        );
        assert!(matches!(res, Err(TransportError::Dns(_))));
    }

    #[test]
    fn schannel_client_credential_acquires_offline() {
        let cred = SchannelCred::builder()
            .acquire(Direction::Outbound)
            .expect("SChannel 客户端协议凭据应可在离线环境获取");
        drop(cred);
    }

    #[test]
    fn campus_host_falls_back_to_stale_same_link_cache_only_for_campus_domain() {
        let client = DirectHttpClient {
            local_ip: Ipv4Addr::new(10, 10, 20, 30),
            if_index: 7,
            dns_servers: vec![],
            dns_cache: Mutex::new(HashMap::from([
                (
                    "login.csust.edu.cn".into(),
                    (
                        Instant::now() - Duration::from_secs(5),
                        vec![Ipv4Addr::new(10, 255, 255, 10)],
                    ),
                ),
                (
                    "www.baidu.com".into(),
                    (
                        Instant::now() - Duration::from_secs(5),
                        vec![Ipv4Addr::new(180, 101, 50, 188)],
                    ),
                ),
            ])),
            dns_backoff: Mutex::new(DnsBackoff::default()),
            campus_dns_preference: Mutex::new(CampusDnsPreference::default()),
            portal_history: None,
        };

        let expired_deadline = Instant::now() - Duration::from_millis(1);
        assert_eq!(
            client
                .resolve_host(
                    &client,
                    PORTAL_HOST,
                    expired_deadline,
                    &mut HttpStage::Dns,
                    true
                )
                .unwrap()
                .0,
            vec![Ipv4Addr::new(10, 255, 255, 10)]
        );
        assert!(matches!(
            client.resolve_host(
                &client,
                "www.baidu.com",
                expired_deadline,
                &mut HttpStage::Dns,
                false
            ),
            Err(TransportError::Dns(_))
        ));
    }

    #[test]
    fn portal_address_history_is_used_only_after_both_campus_dns_paths_fail() {
        use crate::store::{Config, PortalNetwork, Store};
        use crate::wifi::WifiState;

        let root = std::env::temp_dir().join(format!(
            "veyrix-portal-history-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let store = Store::at(&root);
        store.ensure_dirs().unwrap();
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec![],
            allow_active_disconnect: false,
            keep_awake_on_ac: false,
            portal_origin: crate::portal::PORTAL_ORIGIN.into(),
        };
        let dns_servers = vec![
            Ipv4Addr::new(10, 255, 255, 25),
            Ipv4Addr::new(10, 255, 255, 26),
        ];
        let previous = Ipv4Addr::new(192, 168, 7, 221);
        let fresh = Ipv4Addr::new(192, 168, 7, 222);
        let scope = PortalNetwork::new(&cfg, &dns_servers);
        let mut history = store.load_portal_addresses(scope);
        assert!(history.remember(previous, Utc::now()));
        store.save_portal_addresses(&history).unwrap();
        drop((history, store));

        let link = WifiLink {
            state: WifiState::Ready,
            address: Some(Ipv4Addr::new(10, 42, 1, 8)),
            if_index: 14,
            dns_servers: dns_servers.into_iter().rev().collect(),
        };
        let store = Store::at(&root);
        let mut restarted = DirectHttpClient::from_link(&link).unwrap();
        restarted.portal_history =
            Some(store.load_portal_addresses(PortalNetwork::new(&cfg, &link.dns_servers)));
        let blocked = FakeDns::new(Err("Wi-Fi DNS failed".into()), None, Ok(vec![]))
            .with_udp_unbound(Err("default route DNS failed".into()));

        let (addresses, source) = restarted
            .resolve_host(
                &blocked,
                PORTAL_HOST,
                tier_deadline(),
                &mut HttpStage::Dns,
                true,
            )
            .unwrap();
        assert_eq!(addresses, vec![previous]);
        assert!(matches!(source, AddressSource::PortalHistory(_)));
        assert_eq!(blocked.calls(), (2, 0, 0));
        assert_eq!(blocked.unbound_calls(), 2);
        assert!(matches!(
            restarted.resolve_host(
                &blocked,
                "ehall.csust.edu.cn",
                tier_deadline(),
                &mut HttpStage::Dns,
                false
            ),
            Err(TransportError::Dns(_))
        ));

        let recovered = FakeDns::new(Err("Wi-Fi DNS failed".into()), None, Ok(vec![]))
            .with_udp_unbound(Ok(vec![fresh]));
        let (addresses, source) = restarted
            .resolve_host(
                &recovered,
                PORTAL_HOST,
                tier_deadline(),
                &mut HttpStage::Dns,
                true,
            )
            .unwrap();
        assert_eq!(addresses, vec![fresh]);
        assert_eq!(source, AddressSource::Dns);
        assert_eq!(recovered.unbound_calls(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn historical_portal_connection_tries_next_address_after_tls_failure() {
        let addresses = [
            Ipv4Addr::new(192, 168, 7, 221),
            Ipv4Addr::new(192, 168, 7, 222),
        ];
        let deadline = tier_deadline();
        let mut tried = Vec::new();
        let used = try_portal_addresses(&addresses, deadline, |addr, attempt_deadline| {
            tried.push(addr);
            if addr == addresses[0] {
                assert!(attempt_deadline < deadline);
                Err(TransportError::Tls("certificate name mismatch".into()))
            } else {
                Ok(addr)
            }
        });
        assert_eq!(tried, addresses);
        assert_eq!(used, Some(addresses[1]));
    }
}
