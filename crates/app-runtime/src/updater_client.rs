//! Bounded WinHTTP requests shared by manifest checks and streamed executable transfers.
use crate::{
    update_task::{ProxyMode, UpdateProxy},
    updater::{parse_https_url, UpdateManifest},
};
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{Foundation::GetLastError, Networking::WinHttp::*},
};

const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const IO_TIMEOUT_MS: i32 = 5000;
const CHECK_BUDGET: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct RequestControl {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}
impl RequestControl {
    pub(crate) fn new() -> Self {
        Self::with_budget(CHECK_BUDGET)
    }
    pub(crate) fn download() -> Self {
        Self::with_budget(Duration::from_secs(30 * 60))
    }
    fn with_budget(budget: Duration) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + budget,
        }
    }
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            return Err("update request cancelled".into());
        }
        if Instant::now() >= self.deadline {
            return Err("update request exceeded its deadline".into());
        }
        Ok(())
    }
}

pub fn fetch_manifest(manifest_url: &str) -> Result<UpdateManifest, String> {
    fetch_manifest_with_proxy(
        manifest_url,
        &UpdateProxy::default(),
        &RequestControl::new(),
    )
}
#[cfg(test)]
pub(crate) fn fetch_manifest_controlled(
    manifest_url: &str,
    control: &RequestControl,
) -> Result<UpdateManifest, String> {
    fetch_manifest_with_proxy(manifest_url, &UpdateProxy::default(), control)
}
pub(crate) fn fetch_manifest_with_proxy(
    manifest_url: &str,
    proxy: &UpdateProxy,
    control: &RequestControl,
) -> Result<UpdateManifest, String> {
    let response = HttpResponse::get(manifest_url, proxy, &[], control)?;
    if response.status != 200 {
        return Err(format!(
            "manifest request returned HTTP status {}",
            response.status
        ));
    }
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = response.read(&mut buffer, control)?;
        if count == 0 {
            break;
        }
        if bytes.len().saturating_add(count) > MAX_MANIFEST_BYTES {
            return Err("manifest response is too large".into());
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    parse_manifest_response(&bytes)
}

pub(crate) struct HttpResponse {
    request: HttpHandle,
    _connection: HttpHandle,
    _session: HttpHandle,
    pub(crate) status: u32,
    pub(crate) final_url: String,
}
impl HttpResponse {
    pub(crate) fn get(
        url: &str,
        proxy: &UpdateProxy,
        headers: &[(&str, &str)],
        control: &RequestControl,
    ) -> Result<Self, String> {
        proxy.validate()?;
        control.check()?;
        let mut url = parse_https_url(url)
            .map_err(|_| "a complete valid HTTPS URL is required".to_owned())?;
        for redirect in 0..=5 {
            control.check()?;
            let named = proxy.named_proxy()?.map(|s| wide(&s)).transpose()?;
            let access = match proxy.mode {
                ProxyMode::System => WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                ProxyMode::Direct => WINHTTP_ACCESS_TYPE_NO_PROXY,
                ProxyMode::Http => WINHTTP_ACCESS_TYPE_NAMED_PROXY,
            };
            let agent = wide(concat!("XMic/", env!("CARGO_PKG_VERSION")))?;
            let session = HttpHandle::new(
                unsafe {
                    WinHttpOpen(
                        PCWSTR(agent.as_ptr()),
                        access,
                        named
                            .as_ref()
                            .map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr())),
                        PCWSTR::null(),
                        0,
                    )
                },
                "open update HTTP session",
            )?;
            unsafe {
                WinHttpSetTimeouts(
                    session.raw(),
                    IO_TIMEOUT_MS,
                    IO_TIMEOUT_MS,
                    IO_TIMEOUT_MS,
                    15000,
                )
            }
            .map_err(|e| format!("set update timeouts: {e}"))?;
            set_option(
                &session,
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            )?;
            let host = wide(
                url.host_str()
                    .ok_or("update host is missing")?
                    .trim_matches(['[', ']']),
            )?;
            let connection = HttpHandle::new(
                unsafe {
                    WinHttpConnect(
                        session.raw(),
                        PCWSTR(host.as_ptr()),
                        url.port_or_known_default().unwrap(),
                        0,
                    )
                },
                "connect to update source",
            )?;
            let object = wide(&match url.query() {
                Some(query) => format!("{}?{query}", url.path()),
                None => url.path().to_owned(),
            })?;
            let verb = wide("GET")?;
            let version = wide("HTTP/1.1")?;
            let request = HttpHandle::new(
                unsafe {
                    WinHttpOpenRequest(
                        connection.raw(),
                        PCWSTR(verb.as_ptr()),
                        PCWSTR(object.as_ptr()),
                        PCWSTR(version.as_ptr()),
                        PCWSTR::null(),
                        null_mut(),
                        WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
                    )
                },
                "open update request",
            )?;
            let mut all_headers = String::from("Accept-Encoding: identity\r\n");
            for (key, value) in headers {
                if key.contains(['\r', '\n', ':']) || value.contains(['\r', '\n', '\0']) {
                    return Err("invalid update HTTP header".into());
                }
                all_headers.push_str(&format!("{key}: {value}\r\n"));
            }
            let all_headers = all_headers.encode_utf16().collect::<Vec<_>>();
            unsafe {
                WinHttpAddRequestHeaders(
                    request.raw(),
                    &all_headers,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
            }
            .map_err(|e| format!("set update headers: {e}"))?;
            control.check()?;
            unsafe { WinHttpSendRequest(request.raw(), None, None, 0, 0, 0) }
                .map_err(|e| format!("send update request: {e}"))?;
            control.check()?;
            unsafe { WinHttpReceiveResponse(request.raw(), null_mut()) }
                .map_err(|e| format!("receive update response: {e}"))?;
            control.check()?;
            let status = query_status_code(request.raw())?;
            let response = Self {
                request,
                _connection: connection,
                _session: session,
                status,
                final_url: url.to_string(),
            };
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirect == 5 {
                    return Err("too many update HTTP redirects".into());
                }
                let location = response
                    .header("Location")?
                    .ok_or("update redirect has no destination")?;
                let next = url
                    .join(&location)
                    .map_err(|_| "invalid update redirect destination".to_owned())?;
                url = parse_https_url(next.as_str()).map_err(|_| {
                    "update redirect must use HTTPS without credentials or fragments".to_owned()
                })?;
                continue;
            }
            if response
                .header("Content-Encoding")?
                .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
            {
                return Err("compressed update transfer is not supported".into());
            }
            return Ok(response);
        }
        Err("too many update redirects".into())
    }
    pub(crate) fn header(&self, name: &str) -> Result<Option<String>, String> {
        let name = wide(name)?;
        let mut bytes = 0;
        let first = unsafe {
            WinHttpQueryHeaders(
                self.request.raw(),
                WINHTTP_QUERY_CUSTOM,
                PCWSTR(name.as_ptr()),
                None,
                &mut bytes,
                null_mut(),
            )
        };
        if let Err(error) = first {
            let last = unsafe { GetLastError() }.0;
            if last == 12150 {
                return Ok(None);
            }
            if last != 122 || bytes == 0 {
                return Err(format!("read update response header: {error}"));
            }
        }
        if bytes == 0 {
            return Ok(Some(String::new()));
        }
        if bytes > 64 * 1024 || bytes % 2 != 0 {
            return Err("update response header is too large or invalid".into());
        }
        let mut data = vec![0u16; bytes as usize / 2];
        unsafe {
            WinHttpQueryHeaders(
                self.request.raw(),
                WINHTTP_QUERY_CUSTOM,
                PCWSTR(name.as_ptr()),
                Some(data.as_mut_ptr().cast()),
                &mut bytes,
                null_mut(),
            )
        }
        .map_err(|e| format!("read update response header: {e}"))?;
        data.truncate(bytes as usize / 2);
        while data.last() == Some(&0) {
            data.pop();
        }
        String::from_utf16(&data)
            .map(Some)
            .map_err(|_| "invalid Unicode response header".into())
    }
    pub(crate) fn read(
        &self,
        buffer: &mut [u8],
        control: &RequestControl,
    ) -> Result<usize, String> {
        control.check()?;
        let mut count = 0;
        unsafe {
            WinHttpReadData(
                self.request.raw(),
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut count,
            )
        }
        .map_err(|e| format!("read update response: {e}"))?;
        control.check()?;
        Ok(count as usize)
    }
}

fn set_option(handle: &HttpHandle, option: u32, value: u32) -> Result<(), String> {
    unsafe {
        WinHttpSetOption(
            Some(handle.raw().cast_const()),
            option,
            Some(&value.to_ne_bytes()),
        )
    }
    .map_err(|e| format!("set update request policy: {e}"))
}
fn parse_manifest_response(bytes: &[u8]) -> Result<UpdateManifest, String> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("manifest response is too large".into());
    }
    let manifest: UpdateManifest =
        serde_json::from_slice(bytes).map_err(|_| "invalid update manifest JSON".to_owned())?;
    manifest
        .validate()
        .map_err(|error| format!("validate update manifest: {error}"))?;
    Ok(manifest)
}
fn query_status_code(request: *mut c_void) -> Result<u32, String> {
    let mut status = 0u32;
    let mut bytes = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut bytes,
            null_mut(),
        )
    }
    .map_err(|e| format!("query update HTTP status: {e}"))?;
    Ok(status)
}
fn wide(value: &str) -> Result<Vec<u16>, String> {
    if value.contains('\0') {
        return Err("HTTP input contains an embedded null character".into());
    }
    Ok(value.encode_utf16().chain(Some(0)).collect())
}
struct HttpHandle(*mut c_void);
impl HttpHandle {
    fn new(handle: *mut c_void, operation: &str) -> Result<Self, String> {
        if handle.is_null() {
            Err(format!("{operation}: WinHTTP returned a null handle"))
        } else {
            Ok(Self(handle))
        }
    }
    fn raw(&self) -> *mut c_void {
        self.0
    }
}
impl Drop for HttpHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wide_strings_are_nul_terminated_and_reject_embedded_nuls() {
        assert_eq!(wide("XMic").unwrap(), vec![88, 77, 105, 99, 0]);
        assert!(wide("bad\0url").is_err());
    }
    #[test]
    fn manifest_url_must_be_https_before_network_access() {
        assert!(fetch_manifest("http://example.test/update.json")
            .unwrap_err()
            .contains("HTTPS"));
    }
    #[test]
    fn cancellation_and_expired_budget_prevent_network_access() {
        let control = RequestControl::new();
        control.cancel();
        assert!(
            fetch_manifest_controlled("https://example.test/update", &control)
                .unwrap_err()
                .contains("cancelled")
        );
        let expired = RequestControl {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now(),
        };
        assert!(
            fetch_manifest_controlled("https://example.test/update", &expired)
                .unwrap_err()
                .contains("deadline")
        );
    }
    #[test]
    fn response_validation_rejects_bad_json_schema_and_oversize_bodies() {
        assert!(parse_manifest_response(b"not json").is_err());
        assert!(parse_manifest_response(br#"{"schemaVersion":99,"version":"1.0.0","channel":"stable","publishedAt":"2026-01-01","packages":[]}"#).unwrap_err().contains("schema"));
        assert!(parse_manifest_response(&vec![b' '; MAX_MANIFEST_BYTES + 1])
            .unwrap_err()
            .contains("large"));
    }
}
