use std::ffi::c_void;
use std::io::{self, Error};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use semver::Version;
use serde::{Deserialize, Serialize};
use tauri::{Manager, Webview};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_sys::w;

const REPOSITORY: &str = "https://github.com/yuwen773/veyrix";
const CHECK_ERROR: &str = "暂时无法检查更新，请稍后重试";
const RELEASES_PER_PAGE: usize = 30;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
}

#[derive(Serialize)]
pub struct DesktopUpdate {
    tag: String,
    version: Version,
    prerelease: bool,
}

fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v')?).ok()
}

fn latest_update(
    current: &Version,
    releases: impl IntoIterator<Item = Release>,
) -> Option<DesktopUpdate> {
    releases
        .into_iter()
        .filter_map(|release| {
            let version = tag_version(&release.tag_name)?;
            let prerelease = release.prerelease || !version.pre.is_empty();
            if release.draft
                || (current.pre.is_empty() && prerelease)
                || !version.cmp_precedence(current).is_gt()
            {
                return None;
            }
            let installer = format!("Veyrix_{version}_x64-setup.exe");
            release
                .assets
                .iter()
                .any(|asset| {
                    asset.state == "uploaded"
                        && (asset.name == installer
                            || asset.name == "veyrix-desktop-portable-x64.zip")
                })
                .then_some(DesktopUpdate {
                    tag: release.tag_name,
                    version,
                    prerelease,
                })
        })
        .max_by(|a, b| a.version.cmp_precedence(&b.version))
}

fn main_webview(webview: &Webview) -> Result<(), String> {
    if webview.label() == "main" {
        Ok(())
    } else {
        Err("unsupported window".into())
    }
}

#[tauri::command]
pub fn desktop_version(webview: Webview) -> Result<String, String> {
    main_webview(&webview)?;
    Ok(webview.app_handle().package_info().version.to_string())
}

#[tauri::command]
pub async fn check_desktop_update(webview: Webview) -> Result<Option<DesktopUpdate>, String> {
    main_webview(&webview)?;
    let current = webview.app_handle().package_info().version.clone();
    tauri::async_runtime::spawn_blocking(move || {
        fetch_releases().map(|releases| latest_update(&current, releases))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| CHECK_ERROR.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectLink {
    Repository,
    Changelog,
    Issues,
    Release(String),
}

impl ProjectLink {
    fn url(self) -> Result<String, String> {
        match self {
            Self::Repository => Ok(REPOSITORY.into()),
            Self::Changelog => Ok(format!("{REPOSITORY}/releases")),
            Self::Issues => Ok(format!("{REPOSITORY}/issues")),
            Self::Release(tag) => {
                tag_version(&tag).ok_or_else(|| "发布版本无效".to_string())?;
                Ok(format!("{REPOSITORY}/releases/tag/{tag}"))
            }
        }
    }
}

#[tauri::command]
pub fn open_project_link(webview: Webview, link: ProjectLink) -> Result<(), String> {
    main_webview(&webview)?;
    let url: Vec<u16> = link.url()?.encode_utf16().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            w!("open"),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        Err("无法打开默认浏览器".into())
    } else {
        Ok(())
    }
}

struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(Error::last_os_error())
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
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

fn fetch_releases() -> io::Result<Vec<Release>> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let session = HttpHandle::new(unsafe {
        WinHttpOpen(
            w!("Veyrix Desktop"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    check(unsafe { WinHttpSetTimeouts(session.0, 3000, 3000, 3000, 3000) })?;
    let connection =
        HttpHandle::new(unsafe { WinHttpConnect(session.0, w!("api.github.com"), 443, 0) })?;
    let mut releases = Vec::new();
    let mut page = 1;
    loop {
        let path: Vec<u16> =
            format!("/repos/yuwen773/veyrix/releases?per_page={RELEASES_PER_PAGE}&page={page}")
                .encode_utf16()
                .chain([0])
                .collect();
        let mut entries = fetch_page(&connection, &path, deadline)?;
        let last_page = entries.len() < RELEASES_PER_PAGE;
        releases.append(&mut entries);
        if last_page {
            return Ok(releases);
        }
        page += 1;
    }
}

fn fetch_page(
    connection: &HttpHandle,
    path: &[u16],
    deadline: Instant,
) -> io::Result<Vec<Release>> {
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let request = HttpHandle::new(unsafe {
        WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        )
    })?;
    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    check(unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const redirect_policy).cast(),
            size_of::<u32>() as u32,
        )
    })?;
    check(unsafe {
        WinHttpSendRequest(
            request.0,
            w!("Accept: application/vnd.github+json\r\n"),
            u32::MAX,
            null(),
            0,
            0,
            0,
        )
    })?;
    check(unsafe { WinHttpReceiveResponse(request.0, null_mut()) })?;
    let mut status = 0u32;
    let mut status_size = size_of::<u32>() as u32;
    check(unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut status_size,
            null_mut(),
        )
    })?;
    if status != 200 {
        return Err(Error::other(
            "GitHub Releases returned an unsuccessful status",
        ));
    }

    let mut body = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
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
            return serde_json::from_slice(&body).map_err(Error::other);
        }
        if body.len() + count as usize > RESPONSE_LIMIT {
            return Err(Error::other("GitHub Releases response is too large"));
        }
        body.extend_from_slice(&buffer[..count as usize]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_selection_respects_channel_version_and_desktop_assets() {
        let releases = || {
            serde_json::from_value::<Vec<Release>>(serde_json::json!([
            {"tag_name":"v0.5.0-rc.10", "draft":false, "prerelease":true,
             "assets":[{"name":"veyrix-desktop-portable-x64.zip", "state":"uploaded"}]},
            {"tag_name":"v0.5.0-rc.2", "draft":false, "prerelease":true,
             "assets":[{"name":"veyrix-desktop-portable-x64.zip", "state":"uploaded"}]},
            {"tag_name":"v0.4.0", "draft":false, "prerelease":false,
             "assets":[{"name":"Veyrix_0.4.0_x64-setup.exe", "state":"uploaded"}]},
            {"tag_name":"v9.0.0", "draft":true, "prerelease":false,
             "assets":[{"name":"veyrix-desktop-portable-x64.zip", "state":"uploaded"}]},
            {"tag_name":"v8.0.0", "draft":false, "prerelease":false,
             "assets":[{"name":"veyrix-v8.0.0-x86_64-pc-windows-msvc.exe", "state":"uploaded"}]},
            {"tag_name":"v7.0.0", "draft":false, "prerelease":false,
             "assets":[{"name":"Veyrix_7.0.0_x64-setup.exe", "state":"starter"}]},
            {"tag_name":"v6.0.0-rc.1", "draft":false, "prerelease":false,
             "assets":[{"name":"veyrix-desktop-portable-x64.zip", "state":"uploaded"}]},
        ])).unwrap()
        };
        let stable = latest_update(&Version::parse("0.3.0").unwrap(), releases()).unwrap();
        assert_eq!(stable.tag, "v0.4.0");
        assert!(!stable.prerelease);
        let preview = latest_update(&Version::parse("0.5.0-rc.2").unwrap(), releases()).unwrap();
        assert_eq!(preview.tag, "v6.0.0-rc.1");
        assert!(preview.prerelease);
        let rc_numbering = latest_update(
            &Version::parse("0.5.0-rc.2").unwrap(),
            releases().into_iter().take(2),
        )
        .unwrap();
        assert_eq!(rc_numbering.tag, "v0.5.0-rc.10");
        assert!(latest_update(&Version::parse("0.4.0+build.1").unwrap(), releases()).is_none());
        let promoted = latest_update(
            &Version::parse("0.4.0-rc.1").unwrap(),
            releases().into_iter().skip(2).take(1),
        )
        .unwrap();
        assert_eq!(promoted.tag, "v0.4.0");
    }

    #[test]
    fn project_links_only_open_the_official_repository() {
        assert_eq!(
            ProjectLink::Release("v0.4.0-rc.1".into()).url().as_deref(),
            Ok("https://github.com/yuwen773/veyrix/releases/tag/v0.4.0-rc.1")
        );
        assert!(
            ProjectLink::Release("v0.4.0/../../issues".into())
                .url()
                .is_err()
        );
        assert!(
            ProjectLink::Release("https://example.com".into())
                .url()
                .is_err()
        );
    }
}
