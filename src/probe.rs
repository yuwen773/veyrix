use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::net::{HttpStage, HttpTransport, TransportError};

pub const INTERNET_TARGETS: [(&str, &str); 2] = [
    ("BaiduRobots", "https://www.baidu.com/robots.txt"),
    ("MicrosoftRobots", "https://www.microsoft.com/robots.txt"),
];

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(2);
/// 不含域名的双厂商 IP 存活探针：用于区分“纯 DNS 故障”“连通性未知”与“链路黑洞”。
pub const NO_DNS_LIVENESS_URLS: [&str; 2] = ["https://223.5.5.5/", "https://1.1.1.1/"];
const PORTAL_REDIRECT_KEYWORDS: [&str; 4] = ["drcom", "portal", "webauth", "srun"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeStatus {
    Passed,
    HijackSuspected,
    HttpStatus(u16),
    ContentMismatch,
    TlsError,
    Timeout,
    /// 域名解析失败。DNS 故障与物理链路假死必须严格分离，策略层据此免除主动断线。
    DnsError,
    TransportError,
    TcpUnreachable,
}

impl ProbeStatus {
    pub fn is_transport_unreachable(&self) -> bool {
        matches!(self, Self::TcpUnreachable)
    }
}

/// 互联网外网探测的结构化分类，防止将单点 DNS、混合异常或 HTTP/TLS 故障误判为 Wi-Fi 物理假死。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectivityKind {
    /// 至少一条 HTTPS robots.txt 探针通过。
    Online,
    /// 全部探针栽在 DNS，且至少一个无域名公网 IP 探针有响应（纯 DNS / WFP 53 拦截）。
    DnsFailure,
    /// 全部探针栽在 DNS，且无域名公网 IP 探针也未获响应（连通性未知，无链路假死独立证据）。
    ConnectivityUnknown,
    /// 混合失败（部分探针 DNS 失败，部分非 DNS 失败）；结论不充分，不得主动断线。
    MixedFailure,
    /// DNS 已解析成功，但失败来自 TLS/HTTP 状态码/门户劫持/正文不匹配；不得直接视为物理链路假死。
    HttpOrTlsFailure,
    /// 全部探针均已越过 DNS 阶段，且全部表现为超时或 TCP 连接失败。
    TransportUnreachable,
}

impl ConnectivityKind {
    pub fn is_dns_unresolved(self) -> bool {
        matches!(
            self,
            Self::DnsFailure | Self::ConnectivityUnknown | Self::MixedFailure
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "外网在线",
            Self::DnsFailure => "DNS 解析故障（IP 链路可达）",
            Self::ConnectivityUnknown => "DNS 全部失败且连通性未知",
            Self::MixedFailure => "DNS/传输混合异常",
            Self::HttpOrTlsFailure => "HTTP/TLS 或门户拦截异常",
            Self::TransportUnreachable => "外网传输不可达",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub target: String,
    pub passed: bool,
    pub status: ProbeStatus,
    #[serde(skip)]
    pub stage: HttpStage,
    pub elapsed_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternetCheck {
    pub online: bool,
    /// 纯 DNS 故障（所有探针栽在 DNS 且无域名 IP 直连可达）。
    pub dns_failure: bool,
    /// 存在 DNS 阶段未解决的异常（含纯 DNS 故障、连通性未知、混合失败），策略层绝不触发主动断线。
    pub dns_unresolved: bool,
    pub connectivity: ConnectivityKind,
    /// 无域名双公网 IP 存活检查结果（仅在全 DNS 失败或全传输不可达时执行）。
    pub ip_liveness_reachable: Option<bool>,
    pub probes: Vec<ProbeResult>,
}

/// 并行探测两个 HTTPS robots.txt（不跟随重定向、校验正文含 User-agent:）。
pub fn check_internet(http: &dyn HttpTransport) -> InternetCheck {
    let probes = std::thread::scope(|s| {
        let handles: Vec<_> = INTERNET_TARGETS
            .iter()
            .map(|&(name, url)| s.spawn(move || probe_one(http, name, url)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| ProbeResult {
                    target: "Unknown".into(),
                    passed: false,
                    status: ProbeStatus::TransportError,
                    stage: HttpStage::Unknown,
                    elapsed_ms: 0,
                    detail: "探测线程异常".into(),
                })
            })
            .collect::<Vec<_>>()
    });
    let online = probes.iter().any(|p| p.passed);
    if online {
        return InternetCheck {
            online: true,
            dns_failure: false,
            dns_unresolved: false,
            connectivity: ConnectivityKind::Online,
            ip_liveness_reachable: None,
            probes,
        };
    }

    let dns_count = probes
        .iter()
        .filter(|p| p.status == ProbeStatus::DnsError)
        .count();
    let all_failed_by_dns = !probes.is_empty() && dns_count == probes.len();
    let any_failed_by_dns = dns_count > 0;
    let all_transport_unreachable =
        !probes.is_empty() && probes.iter().all(|p| p.status.is_transport_unreachable());

    let (connectivity, ip_liveness_reachable) = if all_failed_by_dns {
        let reachable = link_reachable_without_dns(http);
        let kind = if reachable == Some(true) {
            ConnectivityKind::DnsFailure
        } else {
            ConnectivityKind::ConnectivityUnknown
        };
        (kind, reachable)
    } else if any_failed_by_dns {
        let non_dns_all_tcp_unreachable = probes
            .iter()
            .filter(|p| p.status != ProbeStatus::DnsError)
            .all(|p| p.status.is_transport_unreachable());
        let reachable = if non_dns_all_tcp_unreachable {
            link_reachable_without_dns(http)
        } else {
            None
        };
        (ConnectivityKind::MixedFailure, reachable)
    } else if all_transport_unreachable {
        (
            ConnectivityKind::TransportUnreachable,
            link_reachable_without_dns(http),
        )
    } else {
        (ConnectivityKind::HttpOrTlsFailure, None)
    };

    InternetCheck {
        online: false,
        dns_failure: connectivity == ConnectivityKind::DnsFailure,
        dns_unresolved: connectivity.is_dns_unresolved(),
        connectivity,
        ip_liveness_reachable,
        probes,
    }
}

/// 对跨厂商 IP 字面量发起无域名 HTTPS 存活探测。任一端点有 HTTP/TLS 响应即说明 IP 数据面可达。
fn link_reachable_without_dns(http: &dyn HttpTransport) -> Option<bool> {
    let mut definite = true;
    for url in NO_DNS_LIVENESS_URLS {
        match http.get(url, LIVENESS_TIMEOUT) {
            Ok(_)
            | Err(
                TransportError::Tls(_) | TransportError::InvalidResponse(_) | TransportError::Io(_),
            ) => return Some(true),
            Err(TransportError::TcpUnreachable(_)) => {}
            Err(_) => definite = false,
        }
    }
    definite.then_some(false)
}

pub fn probe_one(http: &dyn HttpTransport, target: &str, url: &str) -> ProbeResult {
    let started = Instant::now();
    let mut stage = HttpStage::Unknown;
    match http.get_with_stage(url, PROBE_TIMEOUT, &mut stage) {
        Ok(resp) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            if (300..400).contains(&resp.status) {
                let location = resp.header("location").unwrap_or("");
                let hijack = is_portal_redirect(location);
                return ProbeResult {
                    target: target.to_string(),
                    passed: false,
                    status: if hijack {
                        ProbeStatus::HijackSuspected
                    } else {
                        ProbeStatus::HttpStatus(resp.status)
                    },
                    stage,
                    elapsed_ms,
                    detail: if hijack {
                        format!("HTTP {} 重定向疑似门户劫持", resp.status)
                    } else {
                        format!("HTTP {} 非预期重定向", resp.status)
                    },
                };
            }
            if !(200..300).contains(&resp.status) {
                return ProbeResult {
                    target: target.to_string(),
                    passed: false,
                    status: ProbeStatus::HttpStatus(resp.status),
                    stage,
                    elapsed_ms,
                    detail: format!("HTTP {}", resp.status),
                };
            }
            let text = resp.decode_text();
            if text.to_ascii_lowercase().contains("user-agent:") {
                ProbeResult {
                    target: target.to_string(),
                    passed: true,
                    status: ProbeStatus::Passed,
                    stage,
                    elapsed_ms,
                    detail: "OK".into(),
                }
            } else {
                ProbeResult {
                    target: target.to_string(),
                    passed: false,
                    status: ProbeStatus::ContentMismatch,
                    stage,
                    elapsed_ms,
                    detail: "正文缺少 User-agent:（可能被拦截页替换）".into(),
                }
            }
        }
        Err(err) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let status = match &err {
                TransportError::TcpUnreachable(_) => ProbeStatus::TcpUnreachable,
                TransportError::Dns(_) => ProbeStatus::DnsError,
                TransportError::Timeout(_) => ProbeStatus::Timeout,
                TransportError::Tls(_) => ProbeStatus::TlsError,
                _ => ProbeStatus::TransportError,
            };
            ProbeResult {
                target: target.to_string(),
                passed: false,
                status,
                stage,
                elapsed_ms,
                detail: err.to_string(),
            }
        }
    }
}

pub fn is_portal_redirect(location: &str) -> bool {
    let lower = location.to_ascii_lowercase();
    PORTAL_REDIRECT_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::HttpResponse;

    type HttpHandler = Box<dyn Fn(&str) -> Result<HttpResponse, TransportError> + Send + Sync>;
    struct FakeHttp(HttpHandler);
    impl HttpTransport for FakeHttp {
        fn get(&self, url: &str, _timeout: Duration) -> Result<HttpResponse, TransportError> {
            (self.0)(url)
        }
    }

    #[test]
    fn passes_when_either_target_matches_robots() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Err(TransportError::TcpUnreachable("slow".into()))
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: b"User-agent: *\nDisallow: /".to_vec(),
                })
            }
        }));
        let res = check_internet(&http);
        assert!(res.online);
        assert_eq!(res.connectivity, ConnectivityKind::Online);
        assert_eq!(res.probes[0].status, ProbeStatus::TcpUnreachable);
        assert_eq!(res.probes[1].status, ProbeStatus::Passed);
    }

    #[test]
    fn classifies_portal_hijack_and_fake_200_as_http_or_tls() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![("Location".into(), "https://login.csust.edu.cn/drcom".into())],
                    body: vec![],
                })
            } else {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: b"<html>please login</html>".to_vec(),
                })
            }
        }));
        let res = check_internet(&http);
        assert!(!res.online);
        assert_eq!(res.connectivity, ConnectivityKind::HttpOrTlsFailure);
        assert_eq!(res.probes[0].status, ProbeStatus::HijackSuspected);
        assert_eq!(res.probes[1].status, ProbeStatus::ContentMismatch);
    }

    #[test]
    fn dns_only_failures_succeed_with_secondary_ip_liveness() {
        // 即使 223.5.5.5 不可达，只要 1.1.1.1 有响应，依然准确判定为纯 DNS 故障。
        let http = FakeHttp(Box::new(|url| {
            if url.contains("1.1.1.1") {
                Ok(HttpResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                })
            } else if url.contains("223.5.5.5") {
                Err(TransportError::TcpUnreachable("primary ip blocked".into()))
            } else {
                Err(TransportError::Dns("无可用 DNS 响应".into()))
            }
        }));
        let res = check_internet(&http);
        assert!(!res.online);
        assert!(res.dns_failure);
        assert!(res.dns_unresolved);
        assert_eq!(res.connectivity, ConnectivityKind::DnsFailure);
        assert_eq!(res.ip_liveness_reachable, Some(true));
    }

    #[test]
    fn all_dns_and_all_ip_liveness_unreachable_is_connectivity_unknown_not_link_failure() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("223.5.5.5") || url.contains("1.1.1.1") {
                Err(TransportError::TcpUnreachable("blocked".into()))
            } else {
                Err(TransportError::Dns("三级 DNS 全失败".into()))
            }
        }));
        let res = check_internet(&http);
        assert!(!res.online);
        assert!(!res.dns_failure);
        assert!(res.dns_unresolved);
        assert_eq!(res.connectivity, ConnectivityKind::ConnectivityUnknown);
        assert_eq!(res.ip_liveness_reachable, Some(false));
    }

    #[test]
    fn mixed_dns_and_non_dns_failures_are_classified_as_mixed_failure() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Err(TransportError::Dns("无可用 DNS 响应".into()))
            } else {
                Err(TransportError::Tls("证书链无效".into()))
            }
        }));
        let res = check_internet(&http);
        assert!(!res.online);
        assert!(!res.dns_failure);
        assert!(res.dns_unresolved);
        assert_eq!(res.connectivity, ConnectivityKind::MixedFailure);
        assert_eq!(res.probes[1].status, ProbeStatus::TlsError);
    }

    #[test]
    fn dns_succeeded_but_tls_or_http_failed_is_http_or_tls_failure() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Err(TransportError::Tls("handshake".into()))
            } else {
                Ok(HttpResponse {
                    status: 503,
                    headers: vec![],
                    body: vec![],
                })
            }
        }));
        let res = check_internet(&http);
        assert!(!res.online);
        assert_eq!(res.connectivity, ConnectivityKind::HttpOrTlsFailure);
        assert_eq!(res.probes[0].status, ProbeStatus::TlsError);
        assert_eq!(res.probes[1].status, ProbeStatus::HttpStatus(503));
    }

    #[test]
    fn deadline_or_http_error_annotates_failed_probe_without_tcp_blackhole_evidence() {
        for err in [
            TransportError::Timeout("request deadline".into()),
            TransportError::InvalidResponse("invalid HTTP".into()),
        ] {
            let fake = FakeHttp(Box::new(move |_| Err(err.clone())));
            let result = check_internet(&fake);
            assert_eq!(result.connectivity, ConnectivityKind::HttpOrTlsFailure);
            assert_eq!(result.ip_liveness_reachable, None);
        }
    }

    #[test]
    fn all_transport_unreachable_records_ip_liveness_corroboration() {
        let http = FakeHttp(Box::new(|url| {
            if url.contains("223.5.5.5") {
                Ok(HttpResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                })
            } else {
                Err(TransportError::TcpUnreachable("timeout".into()))
            }
        }));
        let res = check_internet(&http);
        assert_eq!(res.connectivity, ConnectivityKind::TransportUnreachable);
        assert_eq!(res.ip_liveness_reachable, Some(true));

        let blackhole = FakeHttp(Box::new(|_| {
            Err(TransportError::TcpUnreachable("timeout".into()))
        }));
        let res2 = check_internet(&blackhole);
        assert_eq!(res2.connectivity, ConnectivityKind::TransportUnreachable);
        assert_eq!(res2.ip_liveness_reachable, Some(false));
    }

    #[test]
    fn mixed_dns_and_tcp_unreachable_records_ip_liveness_corroboration() {
        let blackhole = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Err(TransportError::Dns("cache expired".into()))
            } else {
                Err(TransportError::TcpUnreachable("timeout".into()))
            }
        }));
        let res = check_internet(&blackhole);
        assert_eq!(res.connectivity, ConnectivityKind::MixedFailure);
        assert_eq!(res.ip_liveness_reachable, Some(false));

        let ip_alive = FakeHttp(Box::new(|url| {
            if url.contains("baidu") {
                Err(TransportError::Dns("cache expired".into()))
            } else if url.contains("1.1.1.1") {
                Ok(HttpResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                })
            } else {
                Err(TransportError::TcpUnreachable("timeout".into()))
            }
        }));
        let res2 = check_internet(&ip_alive);
        assert_eq!(res2.connectivity, ConnectivityKind::MixedFailure);
        assert_eq!(res2.ip_liveness_reachable, Some(true));
    }
}
