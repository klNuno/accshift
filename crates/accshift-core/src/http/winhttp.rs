//! Windows HTTP backend built directly on WinHTTP via `windows-sys`.
//!
//! Runs in synchronous mode with one session handle per [`super::Client`].
//! Every WinHTTP handle is wrapped in an RAII [`WinHttpHandle`] so early
//! returns and panics cannot leak handles.

use super::proxy::{self, NamedProxy, ProxyResolution};
use super::{
    is_loopback_host, ClientConfig, Error, Headers, Method, RequestTiming, Response, StatusCode,
};
use base64::Engine as _;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;
use std::time::Duration;
use url::Url;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_TIMEOUT,
};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryAuthSchemes, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetCredentials,
    WinHttpSetOption, WinHttpSetTimeouts, ERROR_WINHTTP_CANNOT_CONNECT,
    ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_INVALID_SERVER_RESPONSE,
    ERROR_WINHTTP_NAME_NOT_RESOLVED, ERROR_WINHTTP_SECURE_CERT_CN_INVALID,
    ERROR_WINHTTP_SECURE_CERT_DATE_INVALID, ERROR_WINHTTP_SECURE_CERT_REVOKED,
    ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE, ERROR_WINHTTP_SECURE_CHANNEL_ERROR,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_SECURE_INVALID_CA,
    ERROR_WINHTTP_SECURE_INVALID_CERT, ERROR_WINHTTP_TIMEOUT, SECURITY_FLAG_IGNORE_CERT_CN_INVALID,
    SECURITY_FLAG_IGNORE_CERT_DATE_INVALID, SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE,
    SECURITY_FLAG_IGNORE_UNKNOWN_CA, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_AUTH_SCHEME_BASIC, WINHTTP_AUTH_TARGET_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_REFRESH, WINHTTP_FLAG_SECURE,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_CLIENT_CERT_CONTEXT,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_FEATURE,
    WINHTTP_OPTION_IGNORE_CERT_REVOCATION_OFFLINE, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
    WINHTTP_OPTION_REQUIRE_STREAM_END, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_OPTION_SERVER_CERT_CONTEXT, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
};
use windows_sys::Win32::Security::Cryptography::{CertFreeCertificateContext, CERT_CONTEXT};

struct WinHttpHandle(*mut c_void);

// WinHTTP session handles are explicitly safe to share across threads for
// concurrent `WinHttpConnect` calls; connect and request handles are owned by
// one request/response at a time and may be moved between threads.
unsafe impl Send for WinHttpHandle {}
unsafe impl Sync for WinHttpHandle {}

impl WinHttpHandle {
    fn new(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid non-null WinHTTP handle owned by this wrapper.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub(crate) struct BackendClient {
    session: Arc<WinHttpHandle>,
    user_agent: Option<String>,
    no_proxy: bool,
    explicit_proxy: Option<NamedProxy>,
    danger_accept_invalid_certs: bool,
}

impl BackendClient {
    pub(crate) fn new(config: &ClientConfig) -> Result<Self, Error> {
        let explicit_proxy = match config.explicit_proxy.as_deref() {
            Some(raw) if !config.no_proxy => Some(proxy::parse_proxy_url(raw)?),
            _ => None,
        };

        let ua_wide = config.user_agent.as_deref().map(to_wide);
        let ua_ptr = ua_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr());

        let session = if config.no_proxy {
            open_session(ua_ptr, WINHTTP_ACCESS_TYPE_NO_PROXY, ptr::null()).map_err(|(_, e)| e)?
        } else if let Some(ref named) = explicit_proxy {
            let proxy_wide = to_wide(&named.host_port);
            open_session(ua_ptr, WINHTTP_ACCESS_TYPE_NAMED_PROXY, proxy_wide.as_ptr())
                .map_err(|(_, e)| e)?
        } else {
            // `AUTOMATIC_PROXY` follows Windows system proxy / PAC / WPAD on
            // Windows 8.1+. Fall back to `DEFAULT_PROXY` if an older host
            // rejects the flag.
            match open_session(ua_ptr, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, ptr::null()) {
                Ok(handle) => handle,
                Err((ERROR_INVALID_PARAMETER, _)) => {
                    open_session(ua_ptr, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, ptr::null())
                        .map_err(|(_, e)| e)?
                }
                Err((_, e)) => return Err(e),
            }
        };

        configure_tls_protocols(&session);

        Ok(Self {
            session: Arc::new(session),
            user_agent: config.user_agent.clone(),
            no_proxy: config.no_proxy,
            explicit_proxy,
            danger_accept_invalid_certs: config.danger_accept_invalid_certs,
        })
    }

    pub(crate) fn send_once(
        &self,
        method: Method,
        url: &Url,
        headers: &Headers,
        body: &[u8],
        timing: RequestTiming,
    ) -> Result<Response, Error> {
        let is_https = url.scheme() == "https";
        let host = url
            .host_str()
            .ok_or_else(|| Error::invalid_url("URL has no host"))?
            .trim_matches(['[', ']']);
        let port = url
            .port_or_known_default()
            .ok_or_else(|| Error::invalid_url("URL has no port"))?;

        let RequestSession {
            handle: session,
            proxy_auth,
        } = self.session_and_proxy_auth(url, is_https, headers)?;

        let host_wide = to_wide(host);
        // SAFETY: `session` is a live session handle and `host_wide` is NUL-terminated.
        let connect = WinHttpHandle::new(unsafe {
            WinHttpConnect(session.as_ptr(), host_wide.as_ptr(), port, 0)
        })
        .ok_or_else(|| map_winhttp_error(last_error(), false))?;

        let verb_wide = to_wide(method.as_str());
        let target_path = request_target(url);
        let path_wide = to_wide(&target_path);
        let mut flags = WINHTTP_FLAG_REFRESH;
        if is_https {
            flags |= WINHTTP_FLAG_SECURE;
        }

        // SAFETY: `connect` is live and wide strings are NUL-terminated.
        let request = WinHttpHandle::new(unsafe {
            WinHttpOpenRequest(
                connect.as_ptr(),
                verb_wide.as_ptr(),
                path_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            )
        })
        .ok_or_else(|| map_winhttp_error(last_error(), false))?;

        // Disable automatic cookies and redirects so the shared facade enforces
        // cookie/redirect invariants uniformly. Keep WinHTTP authentication
        // disabled unless HTTPS proxy credentials need to answer a proxy 407
        // challenge via `WinHttpSetCredentials` (with auto-logon disabled so
        // default Windows credentials are never sent).
        let https_proxy_auth = is_https && proxy_auth.is_some();
        let mut disabled = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS;
        if !https_proxy_auth {
            disabled |= WINHTTP_DISABLE_AUTHENTICATION;
        }
        set_dword_option(&request, WINHTTP_OPTION_DISABLE_FEATURE, disabled)?;
        if https_proxy_auth {
            set_dword_option(
                &request,
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
            )?;
        }

        // Best-effort strict stream-end enforcement on modern Windows so
        // truncated chunked or HTTP/2 responses always fail.
        let _ = set_dword_option(&request, WINHTTP_OPTION_REQUIRE_STREAM_END, 1);

        if is_https {
            // Explicitly set WINHTTP_NO_CLIENT_CERT_CONTEXT so servers that
            // request an optional client certificate (such as the Riot local
            // API) do not fail with ERROR_WINHTTP_CLIENT_AUTH_CERT_NEEDED.
            // SAFETY: `request` is live; NULL/0 selects no client certificate.
            let ok = unsafe {
                WinHttpSetOption(
                    request.as_ptr(),
                    WINHTTP_OPTION_CLIENT_CERT_CONTEXT,
                    ptr::null(),
                    0,
                )
            };
            if ok == 0 {
                return Err(map_winhttp_error(last_error(), false));
            }

            if is_loopback_host(url) {
                // Relax certificate validation ONLY for loopback IP literals
                // when explicitly opted in (Riot local API).
                if self.danger_accept_invalid_certs {
                    let ignore = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                        | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                        | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                        | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
                    set_dword_option(&request, WINHTTP_OPTION_SECURITY_FLAGS, ignore)?;
                }
            } else if set_dword_option(&request, WINHTTP_OPTION_IGNORE_CERT_REVOCATION_OFFLINE, 1)
                .is_ok()
            {
                // Enable certificate revocation checking on non-loopback HTTPS
                // hosts only when this Windows version supports ignoring
                // offline revocation lookup failures.
                set_dword_option(
                    &request,
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    WINHTTP_ENABLE_SSL_REVOCATION,
                )?;
            }
        }

        for (name, value) in headers.iter() {
            add_header(&request, name, value)?;
        }
        if !is_https {
            if let Some((ref user, ref pass)) = proxy_auth {
                if !headers.contains("proxy-authorization") {
                    let raw = format!("{user}:{pass}");
                    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
                    add_header(&request, "Proxy-Authorization", &format!("Basic {encoded}"))?;
                }
            }
        }

        let body_len =
            u32::try_from(body.len()).map_err(|_| Error::send("request body too large"))?;
        let body_ptr = if body.is_empty() {
            ptr::null()
        } else {
            body.as_ptr().cast()
        };

        let mut proxy_auth_retried = false;
        let (status, resp_headers) = loop {
            apply_request_timeouts(&request, timing)?;

            // SAFETY: `request` is live and `body_ptr` is valid for `body_len` bytes.
            let sent = unsafe {
                WinHttpSendRequest(
                    request.as_ptr(),
                    ptr::null(),
                    0,
                    body_ptr,
                    body_len,
                    body_len,
                    0,
                )
            };
            if sent == 0 {
                return Err(map_winhttp_error(last_error(), false));
            }

            // Clamp receive timeout again to the remaining wall-clock budget
            // before blocking for response headers.
            apply_receive_timeout(&request, timing, false)?;

            // SAFETY: `request` is live and has completed `WinHttpSendRequest`.
            let received = unsafe { WinHttpReceiveResponse(request.as_ptr(), ptr::null_mut()) };
            if received == 0 {
                return Err(map_winhttp_error(last_error(), false));
            }

            let status = query_status_code(&request)?;
            if is_https && !has_server_cert_context(&request) {
                // No TLS session was established, so this response came from a
                // proxy rejecting CONNECT rather than the origin server.
                if status.as_u16() == 407 && !proxy_auth_retried {
                    if let Some((ref user, ref pass)) = proxy_auth {
                        if set_proxy_basic_credentials_if_challenged(&request, user, pass)? {
                            proxy_auth_retried = true;
                            continue;
                        }
                    }
                }
                return Err(Error::send("proxy refused the connection"));
            }

            let resp_headers = query_response_headers(&request)?;
            break (status, resp_headers);
        };

        let backend_body = BackendBody {
            request,
            _connect: connect,
            _session: session,
            timing,
        };
        Ok(Response::new(status, resp_headers, backend_body))
    }

    fn session_and_proxy_auth(
        &self,
        url: &Url,
        is_https: bool,
        headers: &Headers,
    ) -> Result<RequestSession, Error> {
        // Explicit `Proxy-Authorization` headers on HTTPS would be sent inside
        // the TLS tunnel to the origin server via `WinHttpAddRequestHeaders`.
        if is_https && headers.contains("proxy-authorization") {
            return Err(Error::config(
                "explicit Proxy-Authorization header is not supported on HTTPS requests on Windows",
            ));
        }

        if self.no_proxy {
            return Ok(RequestSession {
                handle: Arc::clone(&self.session),
                proxy_auth: None,
            });
        }

        if let Some(ref named) = self.explicit_proxy {
            return Ok(RequestSession {
                handle: Arc::clone(&self.session),
                proxy_auth: named.auth.clone(),
            });
        }

        // `AUTOMATIC_PROXY` sessions reject per-request `WINHTTP_OPTION_PROXY`
        // overrides with `ERROR_WINHTTP_OPTION_NOT_SETTABLE` (12011), so env
        // overrides open a matching request-scoped session instead.
        match proxy::resolve_from_env(url)? {
            ProxyResolution::System => Ok(RequestSession {
                handle: Arc::clone(&self.session),
                proxy_auth: None,
            }),
            ProxyResolution::Direct => {
                let ua_wide = self.user_agent.as_deref().map(to_wide);
                let ua_ptr = ua_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr());
                let session = open_session(ua_ptr, WINHTTP_ACCESS_TYPE_NO_PROXY, ptr::null())
                    .map_err(|(_, e)| e)?;
                configure_tls_protocols(&session);
                Ok(RequestSession {
                    handle: Arc::new(session),
                    proxy_auth: None,
                })
            }
            ProxyResolution::Named(named) => {
                let ua_wide = self.user_agent.as_deref().map(to_wide);
                let ua_ptr = ua_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr());
                let proxy_wide = to_wide(&named.host_port);
                let session =
                    open_session(ua_ptr, WINHTTP_ACCESS_TYPE_NAMED_PROXY, proxy_wide.as_ptr())
                        .map_err(|(_, e)| e)?;
                configure_tls_protocols(&session);
                Ok(RequestSession {
                    handle: Arc::new(session),
                    proxy_auth: named.auth,
                })
            }
        }
    }
}

fn has_server_cert_context(request: &WinHttpHandle) -> bool {
    let mut cert_ctx: *const CERT_CONTEXT = ptr::null();
    let mut len = size_of::<*const CERT_CONTEXT>() as u32;
    // SAFETY: `request` is live and `cert_ctx` receives a `PCCERT_CONTEXT`
    // owned by the caller when `WinHttpQueryOption` succeeds.
    let ok = unsafe {
        WinHttpQueryOption(
            request.as_ptr(),
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            (&mut cert_ctx as *mut *const CERT_CONTEXT).cast(),
            &mut len,
        )
    };
    if ok != 0 && !cert_ctx.is_null() {
        // SAFETY: `cert_ctx` was returned by `WinHttpQueryOption` and must be freed.
        unsafe {
            let _ = CertFreeCertificateContext(cert_ctx);
        }
        true
    } else {
        false
    }
}

fn set_proxy_basic_credentials_if_challenged(
    request: &WinHttpHandle,
    user: &str,
    pass: &str,
) -> Result<bool, Error> {
    let mut supported: u32 = 0;
    let mut first: u32 = 0;
    let mut target: u32 = 0;
    // SAFETY: `request` is live and output pointers are valid `u32`s.
    let queried = unsafe {
        WinHttpQueryAuthSchemes(request.as_ptr(), &mut supported, &mut first, &mut target)
    };
    if queried == 0
        || target != WINHTTP_AUTH_TARGET_PROXY
        || (supported & WINHTTP_AUTH_SCHEME_BASIC) == 0
    {
        return Ok(false);
    }

    let user_wide = to_wide(user);
    let pass_wide = to_wide(pass);
    // SAFETY: `request` is live and wide strings are NUL-terminated.
    let ok = unsafe {
        WinHttpSetCredentials(
            request.as_ptr(),
            WINHTTP_AUTH_TARGET_PROXY,
            WINHTTP_AUTH_SCHEME_BASIC,
            user_wide.as_ptr(),
            pass_wide.as_ptr(),
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    Ok(true)
}

struct RequestSession {
    handle: Arc<WinHttpHandle>,
    proxy_auth: Option<(String, String)>,
}

pub(crate) struct BackendBody {
    // Field declaration order defines drop order: request must be closed before
    // connect, and connect before releasing our Arc on the session.
    request: WinHttpHandle,
    _connect: WinHttpHandle,
    _session: Arc<WinHttpHandle>,
    timing: RequestTiming,
}

impl BackendBody {
    pub(crate) fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if self.timing.total_deadline.is_some() {
            apply_receive_timeout(&self.request, self.timing, true)?;
        }

        // Query available bytes first so synchronous `WinHttpReadData` returns
        // already-received bytes immediately instead of blocking to fill `buf`
        // (and so total-deadline accounting runs on every incoming drip).
        let mut available: u32 = 0;
        // SAFETY: `self.request` is live and `available` is a valid `u32` out-param.
        let queried = unsafe { WinHttpQueryDataAvailable(self.request.as_ptr(), &mut available) };
        if queried == 0 {
            return Err(map_winhttp_error(last_error(), true));
        }
        if available == 0 {
            return Ok(0);
        }
        if self.timing.total_deadline.is_some() {
            let _ = self.timing.remaining_total()?;
        }

        let to_read = (available as usize).min(buf.len()).min(u32::MAX as usize) as u32;
        let mut bytes_read: u32 = 0;
        // SAFETY: `self.request` is live and `buf` is writable for `to_read` bytes.
        let ok = unsafe {
            WinHttpReadData(
                self.request.as_ptr(),
                buf.as_mut_ptr().cast(),
                to_read,
                &mut bytes_read,
            )
        };
        if ok == 0 {
            return Err(map_winhttp_error(last_error(), true));
        }
        Ok(bytes_read as usize)
    }
}

fn open_session(
    ua_ptr: *const u16,
    access_type: u32,
    proxy_ptr: *const u16,
) -> Result<WinHttpHandle, (u32, Error)> {
    // SAFETY: `ua_ptr` and `proxy_ptr` are either NULL or NUL-terminated UTF-16 strings.
    let raw = unsafe { WinHttpOpen(ua_ptr, access_type, proxy_ptr, ptr::null(), 0) };
    WinHttpHandle::new(raw).ok_or_else(|| {
        let code = last_error();
        (
            code,
            Error::config(format!("WinHttpOpen failed (code {code})")),
        )
    })
}

fn configure_tls_protocols(session: &WinHttpHandle) {
    let tls12_and_13 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
    if set_dword_option(session, WINHTTP_OPTION_SECURE_PROTOCOLS, tls12_and_13).is_err() {
        let _ = set_dword_option(
            session,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
        );
    }
}

fn set_dword_option(handle: &WinHttpHandle, option: u32, value: u32) -> Result<(), Error> {
    // SAFETY: `handle` is live and `value` is a valid `u32` buffer of length 4.
    let ok = unsafe {
        WinHttpSetOption(
            handle.as_ptr(),
            option,
            (&value as *const u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    if ok == 0 {
        Err(map_winhttp_error(last_error(), false))
    } else {
        Ok(())
    }
}

fn apply_request_timeouts(request: &WinHttpHandle, timing: RequestTiming) -> Result<(), Error> {
    let mut receive_response_ms: Option<u32> = None;
    let (resolve_ms, connect_ms, send_ms, receive_ms) =
        if let Some(remaining) = timing.remaining_total()? {
            let rem_ms = duration_to_winhttp_ms(remaining);
            receive_response_ms = Some(rem_ms as u32);
            let conn_ms = timing
                .connect_timeout
                .map_or(rem_ms, |c| duration_to_winhttp_ms(c.min(remaining)));
            (conn_ms, conn_ms, rem_ms, rem_ms)
        } else if let Some(idle) = timing.idle_timeout {
            let idle_ms = duration_to_winhttp_ms(idle);
            let conn_ms = timing
                .connect_timeout
                .map_or(idle_ms, |c| duration_to_winhttp_ms(c.min(idle)));
            (conn_ms, conn_ms, idle_ms, idle_ms)
        } else if let Some(conn) = timing.connect_timeout {
            let conn_ms = duration_to_winhttp_ms(conn);
            (conn_ms, conn_ms, 0, 0)
        } else {
            return Ok(());
        };

    // SAFETY: `request` is a live WinHTTP request handle.
    let ok = unsafe {
        WinHttpSetTimeouts(
            request.as_ptr(),
            resolve_ms,
            connect_ms,
            send_ms,
            receive_ms,
        )
    };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    if let Some(resp_ms) = receive_response_ms {
        set_dword_option(request, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, resp_ms)?;
    }
    Ok(())
}

fn apply_receive_timeout(
    request: &WinHttpHandle,
    timing: RequestTiming,
    is_body: bool,
) -> Result<(), Error> {
    let Some(remaining) = timing.remaining_total()? else {
        return Ok(());
    };
    let rem_ms = duration_to_winhttp_ms(remaining);
    let conn_ms = timing
        .connect_timeout
        .map_or(rem_ms, |c| duration_to_winhttp_ms(c.min(remaining)));
    // Keep resolve/connect bounded rather than passing 0 (infinite) so any
    // internal WinHTTP retry stays within the original budget.
    // SAFETY: `request` is a live WinHTTP request handle.
    let ok = unsafe { WinHttpSetTimeouts(request.as_ptr(), conn_ms, conn_ms, rem_ms, rem_ms) };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), is_body));
    }
    if !is_body {
        // Bound the entire header phase so a server trickling headers cannot
        // reset WinHTTP's per-read receive timer indefinitely.
        set_dword_option(
            request,
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            rem_ms as u32,
        )?;
    }
    Ok(())
}

fn duration_to_winhttp_ms(d: Duration) -> i32 {
    // WinHTTP treats 0 as infinite, so any finite timeout clamps to at least 1 ms.
    d.as_millis().clamp(1, i32::MAX as u128) as i32
}

fn add_header(request: &WinHttpHandle, name: &str, value: &str) -> Result<(), Error> {
    let line = format!("{name}: {value}\r\n");
    let wide = to_wide(&line);
    // Exclude the trailing NUL terminator when passing an explicit length.
    let char_len = (wide.len() - 1) as u32;
    // WinHTTP treats `WINHTTP_ADDREQ_FLAG_REPLACE` with an empty header value
    // as a request to delete the header and fails with 12150 when absent.
    let modifiers = if value.trim().is_empty() {
        WINHTTP_ADDREQ_FLAG_ADD
    } else {
        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE
    };
    // SAFETY: `request` is live and `wide` contains `char_len` UTF-16 units followed by NUL.
    let ok =
        unsafe { WinHttpAddRequestHeaders(request.as_ptr(), wide.as_ptr(), char_len, modifiers) };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    Ok(())
}

fn query_status_code(request: &WinHttpHandle) -> Result<StatusCode, Error> {
    let mut status: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: `request` is live and `status` is a 4-byte output buffer.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut len,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    let code = u16::try_from(status).map_err(|_| Error::send("invalid HTTP status code"))?;
    StatusCode::from_u16(code)
}

fn query_response_headers(request: &WinHttpHandle) -> Result<Headers, Error> {
    let mut byte_len: u32 = 0;
    // SAFETY: Sizing query with NULL buffer returns required byte length in `byte_len`.
    let probe = unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            ptr::null(),
            ptr::null_mut(),
            &mut byte_len,
            ptr::null_mut(),
        )
    };
    if probe == 0 {
        let code = last_error();
        if code != ERROR_INSUFFICIENT_BUFFER {
            return Err(map_winhttp_error(code, false));
        }
    }
    if byte_len == 0 {
        return Ok(Headers::new());
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: `buf` has capacity for at least `byte_len` bytes.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            ptr::null(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }

    let units = (byte_len as usize / 2).min(buf.len());
    let raw = String::from_utf16_lossy(&buf[..units]);
    let mut headers = Headers::new();
    for line in raw.split("\r\n").skip(1) {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            if !name.is_empty() {
                headers.append(name, value.trim());
            }
        }
    }
    Ok(headers)
}

fn request_target(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error() -> u32 {
    // SAFETY: `GetLastError` has no preconditions.
    unsafe { GetLastError() }
}

fn map_winhttp_error(code: u32, is_body: bool) -> Error {
    match code {
        ERROR_WINHTTP_TIMEOUT | ERROR_TIMEOUT => Error::timeout("request timed out"),
        ERROR_WINHTTP_NAME_NOT_RESOLVED => Error::send("DNS resolution failed (winhttp 12007)"),
        ERROR_WINHTTP_CANNOT_CONNECT => Error::send("connection failed (winhttp 12029)"),
        ERROR_WINHTTP_CONNECTION_ERROR => {
            if is_body {
                Error::body("connection reset while reading response (winhttp 12030)")
            } else {
                Error::send("connection reset (winhttp 12030)")
            }
        }
        ERROR_WINHTTP_INVALID_SERVER_RESPONSE => {
            if is_body {
                Error::body("truncated or invalid HTTP response body (winhttp 12152)")
            } else {
                Error::send("invalid HTTP response from server (winhttp 12152)")
            }
        }
        ERROR_WINHTTP_SECURE_FAILURE
        | ERROR_WINHTTP_SECURE_INVALID_CA
        | ERROR_WINHTTP_SECURE_CERT_CN_INVALID
        | ERROR_WINHTTP_SECURE_CERT_DATE_INVALID
        | ERROR_WINHTTP_SECURE_CERT_REVOKED
        | ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE
        | ERROR_WINHTTP_SECURE_INVALID_CERT
        | ERROR_WINHTTP_SECURE_CHANNEL_ERROR => Error::send(format!(
            "TLS certificate or handshake error (winhttp {code})"
        )),
        _ if is_body => Error::body(format!("WinHTTP read failed (code {code})")),
        _ => Error::send(format!("WinHTTP request failed (code {code})")),
    }
}
