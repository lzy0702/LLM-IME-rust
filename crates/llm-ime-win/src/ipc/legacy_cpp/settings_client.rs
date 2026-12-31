use std::ffi::c_void;
use std::fs;

use llm_ime_proto::{
    FrontendSettings, FrontendSettingsPatch, MAX_DISCOVERY_BYTES, server_host_port_from_discovery,
};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_REFRESH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR};

use crate::system::runtime_paths::server_discovery_path;

const USER_AGENT: &str = "LlmIme/0.9";
const SETTINGS_PATH: &str = "/api/settings";
const MAX_SETTINGS_BODY_BYTES: usize = 64 * 1024;

const RESOLVE_TIMEOUT_MS: i32 = 500;
const CONNECT_TIMEOUT_MS: i32 = 500;
const SEND_TIMEOUT_MS: i32 = 750;
const RECEIVE_TIMEOUT_MS: i32 = 750;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsHttpError {
    WinHttp(String),
    HttpStatus(u32),
    BodyTooLarge,
    Parse(String),
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

/// Resolves the running C++ backend HTTP `(host, port)` from `runtime/server.json`,
/// falling back to `127.0.0.1:40001`.
pub fn resolve_legacy_http_host_port() -> (String, u16) {
    let path = server_discovery_path();
    let bytes = fs::metadata(&path)
        .ok()
        .filter(|m| (m.len() as usize) <= MAX_DISCOVERY_BYTES)
        .and_then(|_| fs::read(&path).ok())
        .filter(|b| b.len() <= MAX_DISCOVERY_BYTES);
    server_host_port_from_discovery(bytes.as_deref())
}

/// Fetches `/api/settings` from `apps/backend-cpp` using WinHTTP.
///
/// Strictly compiled only when `--features legacy-cpp-backend` is enabled so
/// default `LlmIme.dll` carries zero `winhttp.dll` import table dependency.
pub fn fetch_settings_http(host: &str, port: u16) -> Result<FrontendSettings, SettingsHttpError> {
    let body = http_request(host, port, "GET", SETTINGS_PATH, None)?;
    let text = std::str::from_utf8(&body).map_err(|e| SettingsHttpError::Parse(e.to_string()))?;
    FrontendSettings::from_json_strict(text).map_err(|e| SettingsHttpError::Parse(e.to_string()))
}

/// Sends a JSON `POST /api/settings` patch to `apps/backend-cpp` via WinHTTP.
pub fn patch_settings_http(
    host: &str,
    port: u16,
    patch: &FrontendSettingsPatch,
) -> Result<FrontendSettings, SettingsHttpError> {
    let payload =
        serde_json::to_vec(patch).map_err(|e| SettingsHttpError::Parse(e.to_string()))?;
    let body = http_request(host, port, "POST", SETTINGS_PATH, Some(&payload))?;
    let text = std::str::from_utf8(&body).map_err(|e| SettingsHttpError::Parse(e.to_string()))?;
    FrontendSettings::from_json_strict(text).map_err(|e| SettingsHttpError::Parse(e.to_string()))
}

fn http_request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<Vec<u8>, SettingsHttpError> {
    let ua = HSTRING::from(USER_AGENT);
    let session = unsafe {
        WinHttpOpen(
            &ua,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err(SettingsHttpError::WinHttp("WinHttpOpen failed".into()));
    }
    let session = WinHttpHandle(session);

    unsafe {
        WinHttpSetTimeouts(
            session.0,
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            RECEIVE_TIMEOUT_MS,
        )
    }
    .map_err(|e| SettingsHttpError::WinHttp(format!("WinHttpSetTimeouts failed: {e}")))?;

    let host_w = HSTRING::from(host);
    let connect = unsafe { WinHttpConnect(session.0, &host_w, port, 0) };
    if connect.is_null() {
        return Err(SettingsHttpError::WinHttp("WinHttpConnect failed".into()));
    }
    let connect = WinHttpHandle(connect);

    let method_w = HSTRING::from(method);
    let path_w = HSTRING::from(path);
    let request = unsafe {
        WinHttpOpenRequest(
            connect.0,
            &method_w,
            &path_w,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_REFRESH,
        )
    };
    if request.is_null() {
        return Err(SettingsHttpError::WinHttp(
            "WinHttpOpenRequest failed".into(),
        ));
    }
    let request = WinHttpHandle(request);

    let headers = if body.is_some() {
        Some(HSTRING::from("Content-Type: application/json; charset=utf-8\r\n"))
    } else {
        None
    };
    let (hdr_slice, opt_ptr, opt_len) = match (headers.as_ref(), body) {
        (Some(h), Some(b)) => (Some(&**h), Some(b.as_ptr() as *const c_void), b.len() as u32),
        _ => (None, None, 0),
    };

    unsafe { WinHttpSendRequest(request.0, hdr_slice, opt_ptr, opt_len, opt_len, 0) }
        .map_err(|e| SettingsHttpError::WinHttp(e.to_string()))?;
    unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
        .map_err(|e| SettingsHttpError::WinHttp(e.to_string()))?;

    let mut status = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast::<c_void>()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| SettingsHttpError::WinHttp(format!("WinHttpQueryHeaders failed: {e}")))?;
    if status != 200 {
        return Err(SettingsHttpError::HttpStatus(status));
    }

    let mut out = Vec::new();
    loop {
        let mut available = 0u32;
        unsafe { WinHttpQueryDataAvailable(request.0, &mut available) }
            .map_err(|e| SettingsHttpError::WinHttp(e.to_string()))?;
        if available == 0 {
            break;
        }
        if out.len().saturating_add(available as usize) > MAX_SETTINGS_BODY_BYTES {
            return Err(SettingsHttpError::BodyTooLarge);
        }
        let mut chunk = vec![0u8; available as usize];
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr() as *mut c_void,
                available,
                &mut read,
            )
        }
        .map_err(|e| SettingsHttpError::WinHttp(e.to_string()))?;
        if read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
    }
    Ok(out)
}
