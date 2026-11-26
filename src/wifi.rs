use std::ffi::{CStr, c_void};
use std::net::Ipv4Addr;
use std::ptr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_BUFFER_OVERFLOW, ERROR_INVALID_STATE, ERROR_SUCCESS, HANDLE,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::WiFi::{
    WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    WLAN_PROFILE_INFO_LIST, WLAN_PROFILE_USER, WlanCloseHandle, WlanConnect, WlanDisconnect,
    WlanEnumInterfaces, WlanFreeMemory, WlanGetProfileList, WlanOpenHandle, WlanQueryInterface,
    dot11_BSS_type_any, wlan_connection_mode_profile, wlan_interface_state_associating,
    wlan_interface_state_authenticating, wlan_interface_state_connected,
    wlan_interface_state_disconnected, wlan_interface_state_disconnecting,
    wlan_interface_state_discovering, wlan_intf_opcode_current_connection,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows_sys::core::GUID;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiProfile {
    pub interface_id: String,
    pub interface_name: String,
    pub name: String,
    pub all_users: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WifiState {
    Unavailable,
    Disconnected,
    Associating,
    WaitingForAddress,
    Ready,
    OtherProfile(String),
}

impl WifiState {
    pub fn label(&self) -> String {
        match self {
            Self::Unavailable => "网卡未就绪".to_string(),
            Self::Disconnected => "未连接".to_string(),
            Self::Associating => "正在关联/认证".to_string(),
            Self::WaitingForAddress => "已关联，等待 DHCP/IPv4".to_string(),
            Self::Ready => "已连接".to_string(),
            Self::OtherProfile(name) => format!("已连接到其他配置（{name}）"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiLink {
    pub state: WifiState,
    pub address: Option<Ipv4Addr>,
    pub if_index: u32,
    pub dns_servers: Vec<Ipv4Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiActionResult {
    Issued,
    Skipped(String),
    Failed(u32),
}

pub trait WifiBackend: Send + Sync {
    fn read_link(&self, interface_id: &str, target_profile: &str) -> Result<WifiLink>;
    fn connect(
        &self,
        interface_id: &str,
        target_profile: &str,
        allow_reclaim: bool,
    ) -> Result<WifiActionResult>;
    fn disconnect(&self, interface_id: &str, target_profile: &str) -> Result<WifiActionResult>;
}

pub struct NativeWifi;

impl WifiBackend for NativeWifi {
    fn read_link(&self, interface_id: &str, target_profile: &str) -> Result<WifiLink> {
        read_link(interface_id, target_profile)
    }

    fn connect(
        &self,
        interface_id: &str,
        target_profile: &str,
        allow_reclaim: bool,
    ) -> Result<WifiActionResult> {
        connect_profile(interface_id, target_profile, allow_reclaim)
    }

    fn disconnect(&self, interface_id: &str, target_profile: &str) -> Result<WifiActionResult> {
        disconnect_interface(interface_id, target_profile)
    }
}

struct WlanHandle(HANDLE);

impl WlanHandle {
    fn open() -> Result<Self> {
        let mut negotiated = 0u32;
        let mut handle: HANDLE = ptr::null_mut();
        let rc = unsafe { WlanOpenHandle(2, ptr::null(), &mut negotiated, &mut handle) };
        if rc != ERROR_SUCCESS {
            bail!("WlanOpenHandle 失败，Win32 错误码 {rc}");
        }
        Ok(Self(handle))
    }
}

impl Drop for WlanHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WlanCloseHandle(self.0, ptr::null());
            }
        }
    }
}

pub fn list_profiles() -> Result<Vec<WifiProfile>> {
    let client = WlanHandle::open()?;
    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(client.0, ptr::null(), &mut list_ptr) };
    if rc != ERROR_SUCCESS {
        bail!("WlanEnumInterfaces 失败，Win32 错误码 {rc}");
    }
    let _guard = WlanMemGuard(list_ptr.cast());

    let mut profiles = Vec::new();
    let iface_count = unsafe { (*list_ptr).dwNumberOfItems } as usize;
    let first_iface = unsafe { (*list_ptr).InterfaceInfo.as_ptr() };

    for i in 0..iface_count {
        let info = unsafe { &*first_iface.add(i) };
        let guid = info.InterfaceGuid;
        let guid_str = format_guid(&guid);
        let desc = utf16_nul_to_string(&info.strInterfaceDescription);
        let current = query_current_profile(client.0, &guid).unwrap_or_default();

        let mut prof_list_ptr: *mut WLAN_PROFILE_INFO_LIST = ptr::null_mut();
        let rc = unsafe { WlanGetProfileList(client.0, &guid, ptr::null(), &mut prof_list_ptr) };
        if rc != ERROR_SUCCESS {
            continue;
        }
        let _prof_guard = WlanMemGuard(prof_list_ptr.cast());
        let prof_count = unsafe { (*prof_list_ptr).dwNumberOfItems } as usize;
        let first_prof = unsafe { (*prof_list_ptr).ProfileInfo.as_ptr() };

        for j in 0..prof_count {
            let p = unsafe { &*first_prof.add(j) };
            let name = utf16_nul_to_string(&p.strProfileName);
            let all_users = (p.dwFlags & WLAN_PROFILE_USER) == 0;
            let connected = info.isState == wlan_interface_state_connected && name == current;
            profiles.push(WifiProfile {
                interface_id: guid_str.clone(),
                interface_name: desc.clone(),
                name,
                all_users,
                connected,
            });
        }
    }
    Ok(profiles)
}

pub fn read_link(interface_id: &str, target_profile: &str) -> Result<WifiLink> {
    let target_guid = parse_guid(interface_id)?;
    let Some(adapter_ip) = read_adapter_ip_info(&target_guid)? else {
        return Ok(WifiLink {
            state: WifiState::Unavailable,
            address: None,
            if_index: 0,
            dns_servers: Vec::new(),
        });
    };

    let client = WlanHandle::open()?;
    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(client.0, ptr::null(), &mut list_ptr) };
    if rc != ERROR_SUCCESS {
        bail!("WlanEnumInterfaces 失败，Win32 错误码 {rc}");
    }
    let _guard = WlanMemGuard(list_ptr.cast());

    let iface_count = unsafe { (*list_ptr).dwNumberOfItems } as usize;
    let first_iface = unsafe { (*list_ptr).InterfaceInfo.as_ptr() };
    let mut wlan_state = None;
    for i in 0..iface_count {
        let info = unsafe { &*first_iface.add(i) };
        if guids_equal(&info.InterfaceGuid, &target_guid) {
            wlan_state = Some(info.isState);
            break;
        }
    }

    let Some(raw_state) = wlan_state else {
        return Ok(WifiLink {
            state: WifiState::Unavailable,
            address: adapter_ip.address,
            if_index: adapter_ip.if_index,
            dns_servers: adapter_ip.dns_servers,
        });
    };

    let current = if raw_state == wlan_interface_state_connected {
        query_current_profile(client.0, &target_guid)?
    } else {
        String::new()
    };

    let state = classify_wifi_state(
        raw_state,
        adapter_ip.if_index,
        adapter_ip.address,
        target_profile,
        &current,
    );

    Ok(WifiLink {
        state,
        address: adapter_ip.address,
        if_index: adapter_ip.if_index,
        dns_servers: adapter_ip.dns_servers,
    })
}

pub fn classify_wifi_state(
    raw_state: i32,
    if_index: u32,
    address: Option<Ipv4Addr>,
    target_profile: &str,
    current_profile: &str,
) -> WifiState {
    if raw_state == wlan_interface_state_disconnecting
        || raw_state == wlan_interface_state_associating
        || raw_state == wlan_interface_state_discovering
        || raw_state == wlan_interface_state_authenticating
    {
        return WifiState::Associating;
    }
    if raw_state == wlan_interface_state_disconnected {
        return if if_index == 0 {
            WifiState::Unavailable
        } else {
            WifiState::Disconnected
        };
    }
    if raw_state != wlan_interface_state_connected {
        return WifiState::Unavailable;
    }
    if current_profile.is_empty() {
        return WifiState::Unavailable;
    }
    if current_profile != target_profile {
        return WifiState::OtherProfile(current_profile.to_string());
    }
    if if_index == 0 {
        return WifiState::Unavailable;
    }
    if address.is_none() {
        return WifiState::WaitingForAddress;
    }
    WifiState::Ready
}

pub fn connect_profile(
    interface_id: &str,
    target_profile: &str,
    allow_reclaim: bool,
) -> Result<WifiActionResult> {
    let link = read_link(interface_id, target_profile)?;
    let can_issue = match &link.state {
        WifiState::Disconnected => true,
        WifiState::OtherProfile(_) => allow_reclaim,
        _ => false,
    };
    if !can_issue {
        return Ok(WifiActionResult::Skipped(format!(
            "当前状态无需连接：{}",
            link.state.label()
        )));
    }

    let target_guid = parse_guid(interface_id)?;
    let client = WlanHandle::open()?;
    let wide_profile: Vec<u16> = target_profile
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: wide_profile.as_ptr(),
        pDot11Ssid: ptr::null_mut(),
        pDesiredBssidList: ptr::null_mut(),
        dot11BssType: dot11_BSS_type_any,
        dwFlags: 0,
    };
    let rc = unsafe { WlanConnect(client.0, &target_guid, &params, ptr::null()) };
    if rc == ERROR_SUCCESS {
        Ok(WifiActionResult::Issued)
    } else {
        Ok(WifiActionResult::Failed(rc))
    }
}

pub fn disconnect_interface(interface_id: &str, target_profile: &str) -> Result<WifiActionResult> {
    let link = read_link(interface_id, target_profile)?;
    if link.state != WifiState::Ready {
        return Ok(WifiActionResult::Skipped(format!(
            "当前状态不执行主动断线：{}",
            link.state.label()
        )));
    }
    let target_guid = parse_guid(interface_id)?;
    let client = WlanHandle::open()?;
    if query_current_profile(client.0, &target_guid)? != target_profile {
        return Ok(WifiActionResult::Skipped(
            "调用前目标 Wi-Fi 配置已变化".into(),
        ));
    }
    let rc = unsafe { WlanDisconnect(client.0, &target_guid, ptr::null()) };
    if rc == ERROR_SUCCESS {
        Ok(WifiActionResult::Issued)
    } else {
        Ok(WifiActionResult::Failed(rc))
    }
}

fn query_current_profile(handle: HANDLE, guid: &GUID) -> Result<String> {
    let mut data_size = 0u32;
    let mut data_ptr: *mut c_void = ptr::null_mut();
    let mut value_type = 0i32;
    let rc = unsafe {
        WlanQueryInterface(
            handle,
            guid,
            wlan_intf_opcode_current_connection,
            ptr::null(),
            &mut data_size,
            &mut data_ptr,
            &mut value_type,
        )
    };
    if rc == ERROR_INVALID_STATE {
        return Ok(String::new());
    }
    if rc != ERROR_SUCCESS {
        bail!("WlanQueryInterface 失败，Win32 错误码 {rc}");
    }
    let _guard = WlanMemGuard(data_ptr);
    if data_ptr.is_null()
        || (data_size as usize) < std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>()
    {
        return Ok(String::new());
    }
    let attrs = unsafe { &*(data_ptr as *const WLAN_CONNECTION_ATTRIBUTES) };
    if attrs.isState != wlan_interface_state_connected {
        return Ok(String::new());
    }
    Ok(utf16_nul_to_string(&attrs.strProfileName))
}

struct AdapterIpInfo {
    if_index: u32,
    address: Option<Ipv4Addr>,
    dns_servers: Vec<Ipv4Addr>,
}

fn read_adapter_ip_info(target_guid: &GUID) -> Result<Option<AdapterIpInfo>> {
    let mut buf_len = 16 * 1024u32;
    let mut buffer = vec![0u8; buf_len as usize];
    for _ in 0..3 {
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                0,
                ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            buffer.resize(buf_len as usize, 0);
            continue;
        }
        if rc != ERROR_SUCCESS {
            bail!("GetAdaptersAddresses 失败，Win32 错误码 {rc}");
        }
        let mut cursor = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !cursor.is_null() {
            let adapter = unsafe { &*cursor };
            if adapter.IfType == IF_TYPE_IEEE80211 && !adapter.AdapterName.is_null() {
                let raw_name =
                    unsafe { CStr::from_ptr(adapter.AdapterName.cast()) }.to_string_lossy();
                if let Ok(parsed) = parse_guid(&raw_name)
                    && guids_equal(&parsed, target_guid)
                {
                    let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
                    let mut address = None;
                    let mut unicast = adapter.FirstUnicastAddress;
                    while !unicast.is_null() {
                        let entry = unsafe { &*unicast };
                        if let Some(ip) = sockaddr_to_ipv4(entry.Address.lpSockaddr)
                            && !(ip.octets()[0] == 169 && ip.octets()[1] == 254)
                        {
                            address = Some(ip);
                            break;
                        }
                        unicast = entry.Next;
                    }

                    let mut dns_servers = Vec::new();
                    let mut dns = adapter.FirstDnsServerAddress;
                    while !dns.is_null() {
                        let entry = unsafe { &*dns };
                        if let Some(ip) = sockaddr_to_ipv4(entry.Address.lpSockaddr)
                            && !dns_servers.contains(&ip)
                        {
                            dns_servers.push(ip);
                        }
                        dns = entry.Next;
                    }

                    return Ok(Some(AdapterIpInfo {
                        if_index,
                        address,
                        dns_servers,
                    }));
                }
            }
            cursor = adapter.Next;
        }
        return Ok(None);
    }
    bail!("GetAdaptersAddresses 缓冲区多次不足");
}

fn sockaddr_to_ipv4(
    addr: *const windows_sys::Win32::Networking::WinSock::SOCKADDR,
) -> Option<Ipv4Addr> {
    if addr.is_null() {
        return None;
    }
    let sa = unsafe { &*addr };
    if sa.sa_family != AF_INET {
        return None;
    }
    let sin = unsafe { &*(addr.cast::<SOCKADDR_IN>()) };
    let raw = unsafe { sin.sin_addr.S_un.S_addr };
    Some(Ipv4Addr::from(raw.to_ne_bytes()))
}

struct WlanMemGuard(*mut c_void);

impl Drop for WlanMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WlanFreeMemory(self.0);
            }
        }
    }
}

fn utf16_nul_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

pub fn format_guid(g: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

pub fn parse_guid(raw: &str) -> Result<GUID> {
    let trimmed = raw.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        bail!("无效的网卡 GUID：{raw}");
    }
    let data1 = u32::from_str_radix(parts[0], 16).context("GUID data1 解析失败")?;
    let data2 = u16::from_str_radix(parts[1], 16).context("GUID data2 解析失败")?;
    let data3 = u16::from_str_radix(parts[2], 16).context("GUID data3 解析失败")?;
    let d4_hi = u16::from_str_radix(parts[3], 16).context("GUID data4 前段解析失败")?;
    let d4_lo = u64::from_str_radix(parts[4], 16).context("GUID data4 后段解析失败")?;
    let mut data4 = [0u8; 8];
    data4[0] = (d4_hi >> 8) as u8;
    data4[1] = (d4_hi & 0xff) as u8;
    for (idx, slot) in data4[2..8].iter_mut().enumerate() {
        let shift = (5 - idx) * 8;
        *slot = ((d4_lo >> shift) & 0xff) as u8;
    }
    Ok(GUID {
        data1,
        data2,
        data3,
        data4,
    })
}

fn guids_equal(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_roundtrip_accepts_braces_and_case() {
        let g = parse_guid("{12345678-9ABC-DEF0-1234-56789ABCDEF0}").unwrap();
        assert_eq!(format_guid(&g), "12345678-9abc-def0-1234-56789abcdef0");
        assert!(parse_guid("not-a-guid").is_err());
    }

    #[test]
    fn classify_wifi_states_matches_native_boundaries() {
        let ip = Some(Ipv4Addr::new(10, 1, 2, 3));
        assert_eq!(
            classify_wifi_state(wlan_interface_state_associating, 7, None, "CSUST", ""),
            WifiState::Associating
        );
        assert_eq!(
            classify_wifi_state(wlan_interface_state_disconnected, 7, None, "CSUST", ""),
            WifiState::Disconnected
        );
        assert_eq!(
            classify_wifi_state(wlan_interface_state_connected, 7, None, "CSUST", "CSUST"),
            WifiState::WaitingForAddress
        );
        assert_eq!(
            classify_wifi_state(wlan_interface_state_connected, 7, ip, "CSUST", "CSUST"),
            WifiState::Ready
        );
        assert_eq!(
            classify_wifi_state(wlan_interface_state_connected, 7, ip, "CSUST", "CSUST-5G"),
            WifiState::OtherProfile("CSUST-5G".into())
        );
        assert_eq!(
            classify_wifi_state(wlan_interface_state_connected, 7, ip, "CSUST", ""),
            WifiState::Unavailable
        );
    }
}
