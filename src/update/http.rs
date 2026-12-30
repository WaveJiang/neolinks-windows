//! The manifest cannot provide executable URLs. Only accept GitHub's HTTPS asset redirect.
use super::verify::Release;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::Networking::WinHttp::*,
};

struct Handle(*mut c_void);
impl Handle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub(super) fn manifest() -> Option<Vec<u8>> {
    fetch(
        "wavejiang.github.io",
        "/neolinks-windows/windows-x64.txt",
        1024,
        false,
    )
}

pub(super) fn installer(release: &Release) -> Option<Vec<u8>> {
    let path = format!(
        "/WaveJiang/neolinks-windows/releases/download/v{}/{}",
        release.version,
        release.filename()
    );
    fetch("github.com", &path, release.size, true)
}

fn redirect(location: &str) -> Option<(&str, &str)> {
    let rest = location.strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !matches!(
        host,
        "release-assets.githubusercontent.com" | "objects.githubusercontent.com"
    ) || !path.is_ascii()
        || path
            .bytes()
            .any(|b| b <= 32 || matches!(b, b'\\' | b'#' | 127))
    {
        return None;
    }
    Some((host, path))
}

fn fetch(host: &str, path: &str, limit: usize, allow_redirect: bool) -> Option<Vec<u8>> {
    let start = Instant::now();
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("NeoLinksWindows/1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 15000).ok()?;
        let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH | WINHTTP_FLAG_ESCAPE_DISABLE_QUERY,
        ))?;
        let disabled =
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        )
        .ok()?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(request.0, null_mut()).ok()?;
        let mut status = 0u32;
        let mut len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            null_mut(),
        )
        .ok()?;
        if allow_redirect && matches!(status, 301 | 302 | 303 | 307 | 308) {
            let mut location = [0u16; 8192];
            len = size_of_val(&location) as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(location.as_mut_ptr().cast()),
                &mut len,
                null_mut(),
            )
            .ok()?;
            let url = String::from_utf16(location.get(..len as usize / 2)?).ok()?;
            let (host, path) = redirect(&url)?;
            return fetch(host, path, limit, false);
        }
        if status != 200 {
            return None;
        }
        let mut data = Vec::new();
        let mut chunk = [0u8; 32 * 1024];
        while start.elapsed() < Duration::from_secs(120) {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            )
            .ok()?;
            if read == 0 {
                return Some(data);
            }
            if data.len() + read as usize > limit {
                return None;
            }
            data.extend_from_slice(&chunk[..read as usize]);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirects_require_exact_https_asset_host() {
        let good = "https://release-assets.githubusercontent.com/assets/download?sig=token%2B";
        assert_eq!(redirect(good).unwrap().1, "/assets/download?sig=token%2B");
        for bad in [
            "http://objects.githubusercontent.com/a",
            "https://github.com/test",
            "https://objects.githubusercontent.com.example.org/a",
            "https://objects.githubusercontent.com@other/a",
            "https://objects.githubusercontent.com/a\\b",
            "https://objects.githubusercontent.com/a\r\nHost:x",
        ] {
            assert!(redirect(bad).is_none());
        }
    }
    #[test]
    #[ignore = "Downloads the publicly released installer without launching it"]
    fn published_asset_matches_manifest() {
        let release = Release::parse(include_bytes!("../../docs/windows-x64.txt")).unwrap();
        assert!(release.matches(&installer(&release).expect("installer GET")));
    }
}
