use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::net::{HttpResponse, HttpStage, HttpTransport, TransportError};

pub const PORTAL_HOST: &str = "login.csust.edu.cn";
pub const PORTAL_ORIGIN: &str = "https://login.csust.edu.cn";
const GATEWAY_PROBE_URL: &str = "http://www.msftconnecttest.com/connecttest.txt";
// Same destinations as the no-DNS liveness probes. Cleartext HTTP lets the
// captive gateway issue a redirect without depending on public DNS.
const GATEWAY_IP_PROBE_URLS: [&str; 2] = ["http://1.1.1.1/", "http://223.5.5.5/"];
const ACCOUNT_PREFIX: &str = ",0,";

const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const GATEWAY_TIMEOUT: Duration = Duration::from_secs(2);
const GATEWAY_IP_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(2);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// Debug 输出不包含凭据字段值。
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &"***redacted***")
            .field("password", &"***redacted***")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalState {
    Unknown,
    LoggedIn,
    NeedsLogin,
}

impl PortalState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::LoggedIn => "已登录",
            Self::NeedsLogin => "需要登录",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayContext {
    pub client_ipv4: Option<String>,
    pub ac_ip: Option<String>,
    pub ac_name: Option<String>,
    pub user_mac: Option<String>,
}

impl GatewayContext {
    pub fn can_submit(&self) -> bool {
        self.ac_is_usable() && self.mac_is_usable()
    }

    fn ac_is_usable(&self) -> bool {
        self.ac_ip.as_deref().is_some_and(is_usable_client_ipv4)
    }

    fn mac_is_usable(&self) -> bool {
        self.user_mac.as_deref().is_some_and(|mac| {
            !mac.is_empty() && !mac.chars().any(|c| c.is_whitespace() || c.is_control())
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginOutcome {
    /// 认证成功（或预检发现已经在线）。
    Accepted,
    /// 密码或账号被明确拒绝 -> 永久暂停，等待人工改密或解除。
    RejectedCredentials(String),
    /// VLAN/MAC/AC 绑定拒绝 -> 永久暂停，不提示密码错。
    RejectedBinding(String),
    /// 需要验证码/人工交互 -> 永久暂停。
    NeedsInteraction(String),
    /// 门户协议/配置/TLS 异常或改版 -> 永久暂停，防止盲目发包。
    UnsupportedProtocol(String),
    /// 前置条件暂时不满足（如未拿到网关 302 参数/IPv4）-> 可退避重试，不发密码。
    PreconditionNotMet(String),
    /// 门户临时故障（超时、5xx、429、LDAP 忙等，尚未发送凭据或明确临时拒绝）-> 可退避重试。
    TransientError(String),
    /// 凭据请求已发出，但响应丢失/超时/无法解析 -> 进入只读复检，绝不立刻重发。
    SubmissionUnknown(String),
    /// 写前持久化失败或操作前旧服务冲突 -> 已在发包前安全中止，未发送任何凭据。
    PreSubmitAborted(String),
}

impl LoginOutcome {
    pub fn is_terminal_pause(&self) -> bool {
        matches!(
            self,
            Self::RejectedCredentials(_)
                | Self::RejectedBinding(_)
                | Self::NeedsInteraction(_)
                | Self::UnsupportedProtocol(_)
        )
    }

    pub fn diagnostic_result(&self, write_gate_passed: bool) -> &'static str {
        match self {
            Self::Accepted if write_gate_passed => "已接受",
            Self::Accepted => "已在线",
            Self::RejectedCredentials(_) => "凭据被拒绝",
            Self::RejectedBinding(_) => "绑定受限",
            Self::NeedsInteraction(_) => "需要人工验证",
            Self::UnsupportedProtocol(_) => "协议或配置不支持",
            Self::PreconditionNotMet(_) => "前置条件未满足",
            Self::TransientError(_) => "暂时异常",
            Self::SubmissionUnknown(_) => "提交结果未知",
            Self::PreSubmitAborted(_) => "发包前中止",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Accepted => "认证成功".into(),
            Self::RejectedCredentials(m) => format!("凭据被拒绝：{m}"),
            Self::RejectedBinding(m) => format!("设备/VLAN 绑定受限：{m}"),
            Self::NeedsInteraction(m) => format!("需要人工验证：{m}"),
            Self::UnsupportedProtocol(m) => format!("门户协议或配置变化：{m}"),
            Self::PreconditionNotMet(m) => format!("认证前置条件暂未满足：{m}"),
            Self::TransientError(m) => format!("门户暂时异常：{m}"),
            Self::SubmissionUnknown(m) => format!("凭据已发出但结果未知：{m}"),
            Self::PreSubmitAborted(m) => format!("发包前安全中止：{m}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalInspection {
    pub state: PortalState,
    pub client_ipv4: Option<String>,
    pub http_status: Option<u16>,
    pub shape_valid: bool,
    /// `chkstatus` 因传输层超时/连接/IO 失败（而非 DNS/TLS/HTTP 状态/解析异常），可作链路黑洞佐证。
    pub transport_unreachable: bool,
    pub elapsed_ms: u64,
    pub error: Option<String>,
    #[serde(skip)]
    pub request_stage: HttpStage,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VerifiedPortalAddress {
    Dns(Ipv4Addr),
    History(Ipv4Addr),
}

impl PortalInspection {
    pub(crate) fn verified_address(&self) -> Option<VerifiedPortalAddress> {
        if self.http_status != Some(200) || !self.shape_valid || self.state == PortalState::Unknown
        {
            return None;
        }
        match self.request_stage {
            HttpStage::PortalDnsHttp(ip) => Some(VerifiedPortalAddress::Dns(ip)),
            HttpStage::PortalHistoryHttp(ip) => Some(VerifiedPortalAddress::History(ip)),
            _ => None,
        }
    }

    pub fn diagnostic_result(&self) -> &'static str {
        match self.http_status {
            Some(200) if self.shape_valid => self.state.label(),
            Some(200) => "响应无效",
            Some(_) => "HTTP 状态异常",
            None => "请求失败",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalDiagnosis {
    pub portal_state: PortalState,
    pub address_source: String,
    pub has_client_ipv4: bool,
    pub gateway_redirect_seen: bool,
    pub gateway_ready_for_login: bool,
    pub config_flags_ok: bool,
    pub summary: String,
    pub elapsed_ms: u64,
}

pub fn is_supported_portal_origin(origin: &str) -> bool {
    let Ok(u) = Url::parse(origin) else {
        return false;
    };
    u.scheme() == "https"
        && u.host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(PORTAL_HOST))
        && u.port_or_known_default() == Some(443)
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && u.path() == "/"
}

/// 只读检查门户当前认证状态（`/drcom/chkstatus`）。
pub fn inspect_status(http: &dyn HttpTransport, origin: &str) -> PortalInspection {
    let started = Instant::now();
    if !is_supported_portal_origin(origin) {
        return PortalInspection {
            state: PortalState::Unknown,
            client_ipv4: None,
            http_status: None,
            shape_valid: false,
            transport_unreachable: false,
            elapsed_ms: 0,
            error: Some("不支持的门户地址".into()),
            request_stage: HttpStage::Setup,
        };
    }
    let url = format!(
        "{}/drcom/chkstatus?callback=dr1001&v={}",
        origin.trim_end_matches('/'),
        rand_6_digits()
    );
    let mut request_stage = HttpStage::Unknown;
    match http.get_with_stage(&url, STATUS_TIMEOUT, &mut request_stage) {
        Ok(resp) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            if resp.status != 200 {
                return PortalInspection {
                    state: PortalState::Unknown,
                    client_ipv4: None,
                    http_status: Some(resp.status),
                    shape_valid: false,
                    transport_unreachable: false,
                    elapsed_ms,
                    error: Some(format!("chkstatus 返回 HTTP {}", resp.status)),
                    request_stage,
                };
            }
            let text = resp.decode_text();
            match parse_jsonp(&text) {
                Ok(Value::Object(map)) => {
                    let Some(result_val) = map.get("result") else {
                        return PortalInspection {
                            state: PortalState::Unknown,
                            client_ipv4: None,
                            http_status: Some(200),
                            shape_valid: false,
                            transport_unreachable: false,
                            elapsed_ms,
                            error: Some("chkstatus 响应缺少 result 字段".into()),
                            request_stage,
                        };
                    };
                    let state = match value_as_compact_str(result_val).as_str() {
                        "1" => PortalState::LoggedIn,
                        "0" => PortalState::NeedsLogin,
                        _ => PortalState::Unknown,
                    };
                    let client_ipv4 = map
                        .get("v4ip")
                        .and_then(Value::as_str)
                        .filter(|ip| is_usable_client_ipv4(ip))
                        .map(str::to_string);
                    PortalInspection {
                        state,
                        client_ipv4,
                        http_status: Some(200),
                        shape_valid: true,
                        transport_unreachable: false,
                        elapsed_ms,
                        error: None,
                        request_stage,
                    }
                }
                Ok(_) => PortalInspection {
                    state: PortalState::Unknown,
                    client_ipv4: None,
                    http_status: Some(200),
                    shape_valid: false,
                    transport_unreachable: false,
                    elapsed_ms,
                    error: Some("chkstatus 响应不是 JSON 对象".into()),
                    request_stage,
                },
                Err(e) => PortalInspection {
                    state: PortalState::Unknown,
                    client_ipv4: None,
                    http_status: Some(200),
                    shape_valid: false,
                    transport_unreachable: false,
                    elapsed_ms,
                    error: Some(e),
                    request_stage,
                },
            }
        }
        Err(e) => {
            let transport_unreachable = matches!(e, TransportError::TcpUnreachable(_));
            PortalInspection {
                state: PortalState::Unknown,
                client_ipv4: None,
                http_status: None,
                shape_valid: false,
                transport_unreachable,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: Some(e.to_string()),
                request_stage,
            }
        }
    }
}

/// 只读完整门户前置诊断（不加载、不发送任何凭据）。
pub fn diagnose_portal(http: &dyn HttpTransport, origin: &str) -> PortalDiagnosis {
    let started = Instant::now();
    let inspection = inspect_status(http, origin);
    if !inspection.shape_valid && inspection.http_status == Some(200) {
        return PortalDiagnosis {
            portal_state: inspection.state,
            address_source: "None".into(),
            has_client_ipv4: false,
            gateway_redirect_seen: false,
            gateway_ready_for_login: false,
            config_flags_ok: false,
            summary: inspection
                .error
                .unwrap_or_else(|| "chkstatus 响应结构异常".into()),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }
    if inspection.state == PortalState::Unknown {
        return PortalDiagnosis {
            portal_state: PortalState::Unknown,
            address_source: "None".into(),
            has_client_ipv4: false,
            gateway_redirect_seen: false,
            gateway_ready_for_login: false,
            config_flags_ok: false,
            summary: inspection.error.unwrap_or_else(|| "门户状态未知".into()),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }

    let (gateway, redirect_seen) = match read_gateway_context(
        http,
        inspection.state == PortalState::NeedsLogin,
        &mut AuthTrace::default(),
    ) {
        Ok(res) => res,
        Err(outcome) => {
            return PortalDiagnosis {
                portal_state: inspection.state,
                address_source: "None".into(),
                has_client_ipv4: false,
                gateway_redirect_seen: false,
                gateway_ready_for_login: false,
                config_flags_ok: false,
                summary: outcome.summary(),
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let (client_ip, addr_source) =
        resolve_client_ip(http, origin, &gateway, &inspection, &mut HttpStage::Unknown);
    let Some(client_ip) = client_ip else {
        return PortalDiagnosis {
            portal_state: inspection.state,
            address_source: "None".into(),
            has_client_ipv4: false,
            gateway_redirect_seen: redirect_seen,
            gateway_ready_for_login: gateway.can_submit(),
            config_flags_ok: false,
            summary: "未能获取客户端 IPv4 地址".into(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    };

    let config_check = verify_load_config(http, origin, &client_ip, &mut HttpStage::Unknown);
    let config_ok = config_check.is_ok();
    let summary = match config_check {
        Err(outcome) => outcome.summary(),
        Ok(()) if inspection.state == PortalState::LoggedIn => {
            "门户已登录，配置校验通过（已登录时网关通常无重定向）".into()
        }
        Ok(()) if gateway.can_submit() => {
            "门户未登录，网关参数与配置均已就绪，可执行自动登录".into()
        }
        Ok(()) => "配置校验通过，但网关未返回登录所需的 AC/MAC 参数".into(),
    };

    PortalDiagnosis {
        portal_state: inspection.state,
        address_source: addr_source.into(),
        has_client_ipv4: true,
        gateway_redirect_seen: redirect_seen,
        gateway_ready_for_login: gateway.can_submit(),
        config_flags_ok: config_ok,
        summary,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

#[derive(Debug, Default)]
pub enum AuthStage {
    #[default]
    Status,
    Gateway,
    ClientAddress,
    Config,
    GatewayParameters,
    Submission,
}

impl AuthStage {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Status => "状态查询",
            Self::Gateway => "网关探测",
            Self::ClientAddress => "客户端地址",
            Self::Config => "门户配置校验",
            Self::GatewayParameters => "网关参数校验",
            Self::Submission => "凭据提交",
        }
    }
}

#[derive(Default)]
pub(crate) struct GatewayDiagnostic {
    status: Option<u16>,
    redirect: Option<bool>,
    ac: Option<&'static str>,
    mac: Option<&'static str>,
}

impl std::fmt::Display for GatewayDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let http = self
            .status
            .map_or_else(|| "无".into(), |status| status.to_string());
        let redirect = match (self.status, self.redirect) {
            (_, Some(true)) => "受信门户",
            (_, Some(false)) => "未通过校验",
            (Some(_), None) => "无",
            (None, None) => "未观测",
        };
        write!(
            f,
            "网关HTTP={http} 重定向={redirect} AC={} MAC={}",
            self.ac.unwrap_or("未检查"),
            self.mac.unwrap_or("未检查")
        )
    }
}

#[derive(Default)]
pub struct AuthTrace {
    pub stage: AuthStage,
    pub request_stage: HttpStage,
    pub gateway_ip_probe_attempted: bool,
    pub(crate) status_stage: HttpStage,
    pub(crate) gateway: GatewayDiagnostic,
    pub(crate) gateway_elapsed_ms: Option<u128>,
    pub(crate) config_verified: Option<bool>,
    pub(crate) submission_http_status: Option<u16>,
}

impl AuthTrace {
    fn enter(&mut self, stage: AuthStage) {
        self.stage = stage;
        self.request_stage = HttpStage::Unknown;
    }
}

/// 执行一次完整的 Dr.COM 预检与凭据提交。
///
/// **生产代码唯一入口**：强制传入 `before_submit` 写前闸门回调，在全部只读预检通过、
/// 即将发出 `:802/login` 凭据请求前的最后一步执行（用于持久化待决状态与复核旧服务冲突）。
/// 若回调返回 `Err`，立刻返回 `PreSubmitAborted` 且零字节发包。
pub fn login_with_pre_submit<F>(
    http: &dyn HttpTransport,
    origin: &str,
    creds: &Credentials,
    trace: &mut AuthTrace,
    mut before_submit: F,
) -> LoginOutcome
where
    F: FnMut() -> Result<(), String>,
{
    *trace = AuthTrace::default();
    if !is_supported_portal_origin(origin) {
        return LoginOutcome::UnsupportedProtocol("门户地址不在允许范围".into());
    }

    // 1. 检查门户状态
    let inspection = inspect_status(http, origin);
    trace.request_stage = inspection.request_stage;
    trace.status_stage = inspection.request_stage;
    match inspection.state {
        PortalState::LoggedIn => return LoginOutcome::Accepted,
        PortalState::NeedsLogin => {}
        PortalState::Unknown => {
            if inspection.http_status == Some(200) && !inspection.shape_valid {
                return LoginOutcome::UnsupportedProtocol(
                    inspection
                        .error
                        .unwrap_or_else(|| "chkstatus 缺少 result 字段".into()),
                );
            }
            if let Some(err) = &inspection.error
                && err.contains("TLS")
            {
                return LoginOutcome::UnsupportedProtocol(err.clone());
            }
            return LoginOutcome::TransientError(
                inspection
                    .error
                    .unwrap_or_else(|| "门户状态暂时无法确认".into()),
            );
        }
    }

    // 2. 抓取明文网关 302 上下文
    trace.enter(AuthStage::Gateway);
    let gateway_started = Instant::now();
    let gateway_result = read_gateway_context(http, true, trace);
    trace.gateway_elapsed_ms = Some(gateway_started.elapsed().as_millis());
    let (gateway, _) = match gateway_result {
        Ok(res) => res,
        Err(outcome) => return outcome,
    };

    // 3. 解析客户端 IPv4
    trace.enter(AuthStage::ClientAddress);
    let (client_ip, _) = resolve_client_ip(
        http,
        origin,
        &gateway,
        &inspection,
        &mut trace.request_stage,
    );
    let Some(client_ip) = client_ip else {
        return LoginOutcome::PreconditionNotMet("未能获取客户端 IPv4".into());
    };

    // 4. 核对 802 端口 loadConfig 三项安全标志
    trace.enter(AuthStage::Config);
    let config = verify_load_config(http, origin, &client_ip, &mut trace.request_stage);
    trace.config_verified = Some(config.is_ok());
    if let Err(outcome) = config {
        return outcome;
    }

    // 5. 缺少网关 AC/MAC 时拒绝发包，避免触发 VLAN 绑定错误
    trace.enter(AuthStage::GatewayParameters);
    if !gateway.can_submit() {
        return LoginOutcome::PreconditionNotMet("网关未返回登录所需的 AC/MAC 参数".into());
    }

    // Transport calls the gate after DNS/TCP/TLS and immediately before writing.
    trace.enter(AuthStage::Submission);
    let mut query = build_login_query(creds, &client_ip, &gateway);
    let mut login_url = format!("https://{PORTAL_HOST}:802/eportal/portal/login?{query}");
    query.zeroize();
    let response = http.submit(
        &login_url,
        LOGIN_TIMEOUT,
        &mut trace.request_stage,
        &mut before_submit,
    );
    login_url.zeroize();

    match response {
        Err(TransportError::SubmitAborted(reason)) => LoginOutcome::PreSubmitAborted(reason),
        Err(TransportError::BeforeSubmit(reason)) => LoginOutcome::TransientError(reason),
        Ok(resp) => {
            trace.submission_http_status = Some(resp.status);
            if resp.status != 200 {
                if resp.status >= 500 || resp.status == 408 || resp.status == 429 {
                    return LoginOutcome::SubmissionUnknown(format!(
                        "提交后门户返回 HTTP {}（结果未确认）",
                        resp.status
                    ));
                }
                return LoginOutcome::UnsupportedProtocol(format!(
                    "提交后门户返回非预期 HTTP {}",
                    resp.status
                ));
            }
            let text = resp.decode_text();
            match parse_jsonp(&text) {
                Ok(json) => classify_login_response(&json),
                Err(e) => LoginOutcome::SubmissionUnknown(format!("提交响应无法解析：{e}")),
            }
        }
        Err(TransportError::Tls(e)) => {
            LoginOutcome::UnsupportedProtocol(format!("提交阶段 TLS 失败：{e}"))
        }
        Err(e) => LoginOutcome::SubmissionUnknown(format!("提交请求发出后响应中断：{e}")),
    }
}

fn read_gateway_context(
    http: &dyn HttpTransport,
    needs_login: bool,
    trace: &mut AuthTrace,
) -> Result<(GatewayContext, bool), LoginOutcome> {
    match http.get_with_stage(GATEWAY_PROBE_URL, GATEWAY_TIMEOUT, &mut trace.request_stage) {
        Ok(resp) => observe_gateway_response(&resp, &mut trace.gateway),
        Err(TransportError::Dns(_)) if needs_login => {
            trace.gateway_ip_probe_attempted = true;
            for url in GATEWAY_IP_PROBE_URLS {
                if let Ok(resp) = http.get(url, GATEWAY_IP_PROBE_TIMEOUT)
                    && let Ok((gateway, true)) = observe_gateway_response(&resp, &mut trace.gateway)
                    && gateway.can_submit()
                {
                    trace.request_stage = HttpStage::Http;
                    return Ok((gateway, true));
                }
            }
            Err(LoginOutcome::TransientError(
                "网关探测域名解析失败，无域名探针未取得可用的校园网关参数".into(),
            ))
        }
        Err(TransportError::Tls(message)) => Err(LoginOutcome::UnsupportedProtocol(message)),
        Err(err) => Err(LoginOutcome::TransientError(format!("网关探测失败：{err}"))),
    }
}

fn observe_gateway_response(
    resp: &HttpResponse,
    retained: &mut GatewayDiagnostic,
) -> Result<(GatewayContext, bool), LoginOutcome> {
    let mut evidence = GatewayDiagnostic {
        status: Some(resp.status),
        ..GatewayDiagnostic::default()
    };
    let result = parse_gateway_context(resp, &mut evidence);
    if retained.redirect != Some(true) || evidence.redirect == Some(true) {
        *retained = evidence;
    }
    result
}

fn parse_gateway_context(
    resp: &HttpResponse,
    evidence: &mut GatewayDiagnostic,
) -> Result<(GatewayContext, bool), LoginOutcome> {
    let location = resp.header("location");
    evidence.redirect = location.map(|_| false);
    if resp.status == 200 && location.is_none() {
        return Ok((GatewayContext::default(), false));
    }
    if resp.status != 302 {
        return Err(LoginOutcome::TransientError(format!(
            "网关探测返回 HTTP {}",
            resp.status
        )));
    }
    let Some(loc) = location else {
        return Ok((GatewayContext::default(), false));
    };

    let parsed = Url::parse(loc)
        .map_err(|_| LoginOutcome::UnsupportedProtocol("网关重定向目标不是绝对 URL".into()))?;
    if parsed.scheme() != "https"
        || !parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(PORTAL_HOST))
        || parsed.port_or_known_default() != Some(443)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
    {
        return Err(LoginOutcome::UnsupportedProtocol(
            "网关重定向目标不在受信任门户来源内".into(),
        ));
    }
    evidence.redirect = Some(true);

    let mut params = HashMap::new();
    for (k, v) in parsed.query_pairs() {
        let key = k.as_ref();
        if matches!(
            key,
            "wlanuserip" | "wlanacip" | "wlanacname" | "wlanusermac"
        ) && params.insert(key.to_string(), v.into_owned()).is_some()
        {
            return Err(LoginOutcome::UnsupportedProtocol(
                "网关重定向包含重复参数".into(),
            ));
        }
    }

    let gateway = GatewayContext {
        client_ipv4: params.remove("wlanuserip"),
        ac_ip: params.remove("wlanacip"),
        ac_name: params.remove("wlanacname"),
        user_mac: params.remove("wlanusermac"),
    };
    let field_status = |field: Option<&str>, usable| {
        if usable {
            "有效"
        } else if field.is_none_or(str::is_empty) {
            "缺失"
        } else {
            "无效"
        }
    };
    evidence.ac = Some(field_status(
        gateway.ac_ip.as_deref(),
        gateway.ac_is_usable(),
    ));
    evidence.mac = Some(field_status(
        gateway.user_mac.as_deref(),
        gateway.mac_is_usable(),
    ));
    Ok((gateway, true))
}

fn resolve_client_ip(
    http: &dyn HttpTransport,
    origin: &str,
    gateway: &GatewayContext,
    inspection: &PortalInspection,
    request_stage: &mut HttpStage,
) -> (Option<String>, &'static str) {
    if let Some(ip) = &gateway.client_ipv4
        && is_usable_client_ipv4(ip)
    {
        return (Some(ip.clone()), "GatewayRedirect");
    }
    if let Some(ip) = &inspection.client_ipv4
        && is_usable_client_ipv4(ip)
    {
        return (Some(ip.clone()), "StatusResponse");
    }
    // 兜底：尝试从门户首页提取 v4ip
    if let Ok(resp) = http.get_with_stage(
        &format!("{}/", origin.trim_end_matches('/')),
        STATUS_TIMEOUT,
        request_stage,
    ) && resp.status == 200
        && let Some(ip) = extract_home_v4ip(&resp.decode_text())
    {
        return (Some(ip), "HomePage");
    }
    (None, "None")
}

fn verify_load_config(
    http: &dyn HttpTransport,
    _origin: &str,
    client_ip: &str,
    request_stage: &mut HttpStage,
) -> Result<(), LoginOutcome> {
    let encoded_ip = BASE64.encode(client_ip.as_bytes());
    let query = encode_query(&[
        ("callback", "dr1001"),
        ("jsVersion", "4.X"),
        ("v", &rand_6_digits().to_string()),
        ("program_index", ""),
        ("wlan_vlan_id", "1"),
        ("wlan_user_ip", &encoded_ip),
        ("wlan_user_ipv6", ""),
        ("wlan_user_ssid", ""),
        ("wlan_user_areaid", ""),
        ("wlan_ac_ip", ""),
        ("wlan_ap_mac", "000000000000"),
        ("gw_id", "000000000000"),
    ]);
    let url = format!("https://{PORTAL_HOST}:802/eportal/portal/page/loadConfig?{query}");
    let resp = http
        .get_with_stage(&url, CONFIG_TIMEOUT, request_stage)
        .map_err(|e| match e {
            TransportError::Tls(m) => LoginOutcome::UnsupportedProtocol(m),
            other => LoginOutcome::TransientError(format!("loadConfig 失败：{other}")),
        })?;
    if resp.status != 200 {
        if resp.status >= 500 || resp.status == 408 || resp.status == 429 {
            return Err(LoginOutcome::TransientError(format!(
                "loadConfig 返回 HTTP {}",
                resp.status
            )));
        }
        return Err(LoginOutcome::UnsupportedProtocol(format!(
            "loadConfig 返回 HTTP {}",
            resp.status
        )));
    }
    let text = resp.decode_text();
    let json = parse_jsonp(&text)
        .map_err(|e| LoginOutcome::UnsupportedProtocol(format!("loadConfig 无法解析：{e}")))?;
    let Some(data) = json
        .as_object()
        .and_then(|o| o.get("data"))
        .and_then(Value::as_object)
    else {
        return Err(LoginOutcome::UnsupportedProtocol(
            "loadConfig 缺少 data 对象".into(),
        ));
    };

    for flag in ["en_md5", "password_cut", "enable_r3"] {
        match data.get(flag) {
            Some(Value::Number(n)) if n.as_i64() == Some(0) => {}
            Some(Value::String(s)) if s == "0" => {}
            Some(other) => {
                return Err(LoginOutcome::UnsupportedProtocol(format!(
                    "门户认证配置已变化：{flag}={other}"
                )));
            }
            None => {
                return Err(LoginOutcome::UnsupportedProtocol(format!(
                    "门户认证配置缺少字段：{flag}"
                )));
            }
        }
    }
    Ok(())
}

pub fn build_login_query(
    creds: &Credentials,
    client_ipv4: &str,
    gateway: &GatewayContext,
) -> String {
    let account = zeroize::Zeroizing::new(format!("{ACCOUNT_PREFIX}{}", creds.username));
    let rand_v = rand_4_digits().to_string();
    encode_query(&[
        ("callback", "dr1003"),
        ("login_method", "1"),
        ("user_account", &account),
        ("user_password", &creds.password),
        ("wlan_user_ip", client_ipv4),
        ("wlan_user_ipv6", ""),
        ("wlan_user_mac", gateway.user_mac.as_deref().unwrap_or("")),
        ("wlan_ac_ip", gateway.ac_ip.as_deref().unwrap_or("")),
        ("wlan_ac_name", gateway.ac_name.as_deref().unwrap_or("")),
        ("jsVersion", "4.2.1"),
        ("terminal_type", "1"),
        ("lang", "zh-cn"),
        ("v", &rand_v),
    ])
}

pub fn classify_login_response(json: &Value) -> LoginOutcome {
    let Some(obj) = json.as_object() else {
        return LoginOutcome::SubmissionUnknown("登录响应不是 JSON 对象".into());
    };
    if let Some(res) = obj.get("result") {
        let s = value_as_compact_str(res);
        if s == "1" || s.eq_ignore_ascii_case("ok") {
            return LoginOutcome::Accepted;
        }
    }

    let mut msg_parts = Vec::new();
    for key in ["msg", "Msg", "message"] {
        if let Some(v) = obj.get(key) {
            msg_parts.push(value_as_compact_str(v));
        }
    }
    let message = msg_parts.join(" ").to_lowercase();
    let compact: String = message.chars().filter(|c| !c.is_whitespace()).collect();

    if [
        "只能绑定指定的vlan设备",
        "只能绑定指定的mac设备",
        "只能绑定指定的ac设备",
    ]
    .iter()
    .any(|kw| compact.contains(kw))
    {
        return LoginOutcome::RejectedBinding("门户拒绝当前 VLAN、MAC 或接入设备绑定".into());
    }

    if [
        "userid error1",
        "userid error2",
        "userid error3",
        "auth error99",
        "auth error198",
        "auth error199",
        "密码错误",
        "账号不存在",
        "帐号不存在",
        "用户名或密码错误",
        "invalid password",
        "password error",
    ]
    .iter()
    .any(|kw| message.contains(kw))
    {
        return LoginOutcome::RejectedCredentials("请核对校园网账号或密码".into());
    }

    if message.contains("captcha") || message.contains("验证码") {
        return LoginOutcome::NeedsInteraction("门户要求验证码".into());
    }

    if ["ldap timeout", "server busy", "temporarily unavailable"]
        .iter()
        .any(|kw| message.trim() == *kw)
    {
        return LoginOutcome::TransientError("门户报告认证后台暂时不可用".into());
    }

    LoginOutcome::TransientError("门户返回未识别的拒绝原因".into())
}

pub fn parse_jsonp(content: &str) -> Result<Value, String> {
    let trimmed = content.trim().trim_start_matches('\u{feff}').trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(|e| format!("JSON 解析失败：{e}"));
    }
    let open = trimmed
        .find('(')
        .ok_or_else(|| "响应不是有效的 JSONP".to_string())?;
    let prefix = trimmed[..open].trim();
    if prefix.is_empty()
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return Err("JSONP 回调函数名非法".into());
    }
    let rest = trimmed[open + 1..].trim_end();
    let without_semi = rest.strip_suffix(';').unwrap_or(rest).trim_end();
    let inner = without_semi
        .strip_suffix(')')
        .ok_or_else(|| "JSONP 缺少右括号".to_string())?
        .trim();
    if !inner.starts_with('{') || !inner.ends_with('}') {
        return Err("JSONP 内层不是 JSON 对象".into());
    }
    serde_json::from_str(inner).map_err(|e| format!("JSONP 内层解析失败：{e}"))
}

pub fn is_usable_client_ipv4(candidate: &str) -> bool {
    let Ok(ip) = candidate.parse::<Ipv4Addr>() else {
        return false;
    };
    if ip.to_string() != candidate {
        return false;
    }
    let octets = ip.octets();
    !ip.is_loopback() && !ip.is_broadcast() && octets[0] > 0 && octets[0] < 224
}

fn extract_home_v4ip(page: &str) -> Option<String> {
    let idx = page.find("v4ip")?;
    let after = &page[idx + 4..];
    let eq = after.find('=')?;
    let val = after[eq + 1..].trim_start().trim_start_matches(['\'', '"']);
    let end = val
        .find(['\'', '"', ';', ' ', '\r', '\n'])
        .unwrap_or(val.len());
    let candidate = &val[..end];
    if is_usable_client_ipv4(candidate) {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn value_as_compact_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn encode_query(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for &(k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

fn rand_6_digits() -> u32 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    100_000 + (RandomState::new().build_hasher().finish() % 900_000) as u32
}

fn rand_4_digits() -> u32 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    1_000 + (RandomState::new().build_hasher().finish() % 9_000) as u32
}

#[cfg(test)]
fn login(http: &dyn HttpTransport, origin: &str, creds: &Credentials) -> LoginOutcome {
    login_with_pre_submit(http, origin, creds, &mut AuthTrace::default(), || Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    type HttpHandler = Box<dyn Fn(&str) -> Result<HttpResponse, TransportError> + Send + Sync>;
    struct ScriptedHttp(HttpHandler);
    impl HttpTransport for ScriptedHttp {
        fn get(&self, url: &str, _timeout: Duration) -> Result<HttpResponse, TransportError> {
            (self.0)(url)
        }
    }

    fn ok_json(body: &str) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 200,
            headers: vec![(
                "Content-Type".into(),
                "application/javascript; charset=utf-8".into(),
            )],
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn only_a_recognized_portal_response_can_validate_the_tls_peer() {
        let ip = Ipv4Addr::new(192, 168, 7, 221);
        let cases = [
            (
                r#"dr1001({"result":0})"#,
                HttpStage::PortalDnsHttp(ip),
                Some(VerifiedPortalAddress::Dns(ip)),
            ),
            (
                r#"dr1001({"result":1})"#,
                HttpStage::PortalHistoryHttp(ip),
                Some(VerifiedPortalAddress::History(ip)),
            ),
            (
                r#"dr1001({"result":2})"#,
                HttpStage::PortalDnsHttp(ip),
                None,
            ),
            (
                r#"dr1001({"unrelated":1})"#,
                HttpStage::PortalDnsHttp(ip),
                None,
            ),
            (r#"dr1001({"result":1})"#, HttpStage::Tls, None),
        ];
        for (body, stage, expected) in cases {
            let http = ScriptedHttp(Box::new(move |_| ok_json(body)));
            let mut inspection = inspect_status(&http, PORTAL_ORIGIN);
            inspection.request_stage = stage;
            assert_eq!(inspection.verified_address(), expected);
        }
    }

    #[test]
    fn full_drcom_login_happy_path() {
        let http = ScriptedHttp(Box::new(|url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"});"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanacname=AC01&wlanusermac=aabbccddeeff".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(
                    r#"dr1001({"result":1,"data":{"en_md5":0,"password_cut":"0","enable_r3":0}})"#,
                )
            } else if url.contains("/eportal/portal/login") {
                assert!(url.contains("user_account=%2C0%2C20230001"));
                assert!(url.contains("wlan_ac_ip=10.0.0.1"));
                assert!(url.contains("wlan_user_mac=aabbccddeeff"));
                ok_json(r#"dr1003({"result":"1","msg":"Portal协议认证成功！"})"#)
            } else {
                panic!("unexpected url {url}");
            }
        }));
        let creds = Credentials {
            username: "20230001".into(),
            password: "secret".into(),
        };
        assert_eq!(login(&http, PORTAL_ORIGIN, &creds), LoginOutcome::Accepted);
    }

    #[test]
    fn refuses_submission_when_gateway_mac_missing() {
        let http = ScriptedHttp(Box::new(|url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"})"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: b"Microsoft Connect Test".to_vec(),
                })
            } else if url.contains("/loadConfig") {
                ok_json(r#"dr1001({"data":{"en_md5":0,"password_cut":0,"enable_r3":0}})"#)
            } else {
                panic!("must not call login without gateway context: {url}");
            }
        }));
        let creds = Credentials {
            username: "u".into(),
            password: "p".into(),
        };
        assert!(matches!(
            login(&http, PORTAL_ORIGIN, &creds),
            LoginOutcome::PreconditionNotMet(_)
        ));
    }

    #[test]
    fn no_dns_gateway_probe_requires_a_trusted_redirect_with_complete_context() {
        let http = ScriptedHttp(Box::new(|url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"})"#)
            } else if url == GATEWAY_PROBE_URL {
                Err(TransportError::Dns("公网 DNS 不可用".into()))
            } else {
                let location = match url {
                    "http://1.1.1.1/" => {
                        "https://example.test/?wlanacip=10.0.0.1&wlanusermac=aabbccddeeff"
                    }
                    "http://223.5.5.5/" => "https://login.csust.edu.cn/?wlanacip=10.0.0.1",
                    _ => panic!("网关上下文未通过校验，不应发起后续请求"),
                };
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![("Location".into(), location.into())],
                    body: vec![],
                })
            }
        }));
        let creds = Credentials {
            username: "u".into(),
            password: "p".into(),
        };
        let mut trace = AuthTrace::default();
        let outcome = login_with_pre_submit(&http, PORTAL_ORIGIN, &creds, &mut trace, || {
            panic!("网关上下文未通过校验，不应进入写前闸门");
        });
        assert!(matches!(outcome, LoginOutcome::TransientError(_)));
        assert!(matches!(trace.stage, AuthStage::Gateway));
        assert!(matches!(trace.request_stage, HttpStage::Dns));
        assert!(trace.gateway_ip_probe_attempted);
        assert_eq!(
            trace.gateway.to_string(),
            "网关HTTP=302 重定向=受信门户 AC=有效 MAC=缺失"
        );
        assert!(trace.gateway_elapsed_ms.is_some());
        assert_eq!(trace.config_verified, None);
        assert_eq!(trace.submission_http_status, None);
    }

    #[test]
    fn credentials_debug_output_never_contains_password() {
        let creds = Credentials {
            username: "20230001".into(),
            password: "s3cr3t-password!".into(),
        };
        let rendered = format!("{creds:?}");
        assert!(!rendered.contains("s3cr3t-password!"));
        assert!(!rendered.contains("20230001"));
        assert!(rendered.contains("redacted"));
    }

    #[test]
    fn classifies_binding_credentials_and_submission_lost() {
        assert!(matches!(
            classify_login_response(
                &serde_json::json!({"result":0,"msg":"只能绑定指定的VLAN设备"})
            ),
            LoginOutcome::RejectedBinding(_)
        ));
        assert!(matches!(
            classify_login_response(&serde_json::json!({"result":0,"msg":"userid error2"})),
            LoginOutcome::RejectedCredentials(_)
        ));
        assert!(matches!(
            classify_login_response(&serde_json::json!({"result":0,"msg":"LDAP timeout"})),
            LoginOutcome::TransientError(_)
        ));
    }

    #[test]
    fn portal_classification_excludes_response_details_from_persisted_summary() {
        for message in [
            "只能绑定指定的vlan设备 fixture-user fixture-password",
            "generic response fixture-user fixture-password",
        ] {
            let classified =
                classify_login_response(&serde_json::json!({"result": "0", "msg": message}));
            assert!(!classified.summary().contains("fixture-user"));
            assert!(!classified.summary().contains("fixture-password"));
        }
    }

    #[test]
    fn pre_submit_hook_failure_aborts_before_sending_credentials() {
        let login_calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let calls_clone = login_calls.clone();
        let http = ScriptedHttp(Box::new(move |url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"});"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanacname=AC01&wlanusermac=aabbccddeeff".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(
                    r#"dr1001({"result":1,"data":{"en_md5":0,"password_cut":"0","enable_r3":0}})"#,
                )
            } else if url.contains("/eportal/portal/login") {
                calls_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ok_json(r#"dr1003({"result":"1"})"#)
            } else {
                panic!("unexpected url {url}");
            }
        }));
        let creds = Credentials {
            username: "20230001".into(),
            password: "secret".into(),
        };
        let mut trace = AuthTrace::default();
        let outcome = login_with_pre_submit(&http, PORTAL_ORIGIN, &creds, &mut trace, || {
            Err("磁盘只读，无法落盘待决状态".into())
        });
        assert!(matches!(outcome, LoginOutcome::PreSubmitAborted(_)));
        assert!(matches!(trace.stage, AuthStage::Submission));
        assert!(matches!(trace.request_stage, HttpStage::BeforeWrite));
        assert_eq!(outcome.diagnostic_result(false), "发包前中止");
        assert_eq!(
            login_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "写前持久化失败后绝不得向门户发送任何凭据请求"
        );
    }

    #[test]
    fn detects_portal_config_flag_change() {
        let http = ScriptedHttp(Box::new(|url| {
            if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"})"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanusermac=abc".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(r#"dr1001({"data":{"en_md5":1,"password_cut":0,"enable_r3":0}})"#)
            } else {
                panic!("must not submit when en_md5 != 0");
            }
        }));
        let creds = Credentials {
            username: "u".into(),
            password: "p".into(),
        };
        assert!(matches!(
            login(&http, PORTAL_ORIGIN, &creds),
            LoginOutcome::UnsupportedProtocol(_)
        ));
    }
}
