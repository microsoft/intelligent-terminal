// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{windows_adapter::wide, Result};
use std::{
    ffi::c_void,
    io::Write,
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    core::{w, PCWSTR},
    Win32::Networking::WinHttp::*,
};

struct Internet(*mut c_void);
impl Internet {
    fn new(value: *mut c_void) -> Result<Self> {
        if value.is_null() {
            Err(windows::core::Error::from_thread().to_string())
        } else {
            Ok(Self(value))
        }
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the WinHTTP handle.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub fn fetch(url: &str, output: &mut dyn Write, limit: u64, deadline: Duration) -> Result<u64> {
    let start = Instant::now();
    let mut url = url.to_owned();
    // SAFETY: all handles are scoped and all backing UTF-16 buffers outlive each synchronous call.
    unsafe {
        let session = Internet::new(WinHttpOpen(
            w!("IntelligentTerminal-Updater/1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 10000, 15000, 15000, 15000).map_err(|e| e.to_string())?;
        for _ in 0..5 {
            if start.elapsed() >= deadline {
                return Err("download deadline exceeded".into());
            }
            let rest = url.strip_prefix("https://").ok_or("HTTPS required")?;
            let (host, path) = rest.split_once('/').ok_or("missing URL path")?;
            if ![
                "api.github.com",
                "github.com",
                "release-assets.githubusercontent.com",
                "objects.githubusercontent.com",
            ]
            .contains(&host)
                || url.len() > 16384
                || url.contains(['\\', '\0', '\r', '\n', '#'])
            {
                return Err("unapproved download host or URL".into());
            }
            let hostname = wide(host);
            let request_path = wide(format!("/{path}"));
            let connection =
                Internet::new(WinHttpConnect(session.0, PCWSTR(hostname.as_ptr()), 443, 0))?;
            let request = Internet::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR(request_path.as_ptr()),
                None,
                None,
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&policy),
            )
            .map_err(|e| e.to_string())?;
            let headers = wide("Accept: application/vnd.github+json\r\n");
            WinHttpSendRequest(
                request.0,
                Some(&headers[..headers.len() - 1]),
                None,
                0,
                0,
                0,
            )
            .map_err(|e| e.to_string())?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.to_string())?;
            let mut status = 0u32;
            let mut size = size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut status as *mut _ as _),
                &mut size,
                std::ptr::null_mut(),
            )
            .map_err(|e| e.to_string())?;
            if [301, 302, 303, 307, 308].contains(&status) {
                let mut location = vec![0u16; 16384];
                let mut bytes = (location.len() * 2) as u32;
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    None,
                    Some(location.as_mut_ptr() as _),
                    &mut bytes,
                    std::ptr::null_mut(),
                )
                .map_err(|e| e.to_string())?;
                let end = location
                    .iter()
                    .position(|c| *c == 0)
                    .ok_or("invalid redirect")?;
                url = String::from_utf16(&location[..end]).map_err(|e| e.to_string())?;
                continue;
            }
            if status != 200 {
                return Err(format!("release server returned HTTP {status}"));
            }
            let mut total = 0u64;
            let mut buffer = [0u8; 65536];
            loop {
                if start.elapsed() >= deadline {
                    return Err("download deadline exceeded".into());
                }
                let mut count = 0;
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr() as _,
                    buffer.len() as u32,
                    &mut count,
                )
                .map_err(|e| e.to_string())?;
                if count == 0 {
                    return Ok(total);
                }
                total = total.checked_add(count as u64).ok_or("download overflow")?;
                if total > limit {
                    return Err("download exceeds size limit".into());
                }
                output
                    .write_all(&buffer[..count as usize])
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Err("too many release redirects".into())
}

pub fn latest() -> Result<crate::policy::Release> {
    let mut bytes = Vec::new();
    fetch(
        "https://api.github.com/repos/microsoft/intelligent-terminal/releases/latest",
        &mut bytes,
        2 * 1024 * 1024,
        Duration::from_secs(30),
    )?;
    serde_json::from_slice(&bytes).map_err(|e| format!("release metadata: {e}"))
}
