//! Windows HTTP backend built directly on WinHTTP via `windows-sys`.
//!
//! Uses `WINHTTP_FLAG_ASYNC` with one session handle per [`super::Client`] and
//! a request-scoped `Condvar` waiter so wall-clock total timeouts strictly
//! bound every phase (DNS, connect, TLS, trickling headers, and body reads).
//! Dropping [`AsyncRequest`] cancels any in-flight I/O via `WinHttpCloseHandle`
//! and waits for `WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING` before returning,
//! guaranteeing WinHTTP never touches caller buffers after cancellation.

use super::proxy::{self, NamedProxy, ProxyResolution};
use super::{
    is_loopback_host, ClientConfig, Error, Headers, Method, RequestTiming, Response, StatusCode,
};
use base64::Engine as _;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use url::Url;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_TIMEOUT,
};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryAuthSchemes, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetCredentials,
    WinHttpSetOption, WinHttpSetStatusCallback, WinHttpSetTimeouts, ERROR_WINHTTP_CANNOT_CONNECT,
    ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_INVALID_SERVER_RESPONSE,
    ERROR_WINHTTP_NAME_NOT_RESOLVED, ERROR_WINHTTP_RESEND_REQUEST,
    ERROR_WINHTTP_SECURE_CERT_CN_INVALID, ERROR_WINHTTP_SECURE_CERT_DATE_INVALID,
    ERROR_WINHTTP_SECURE_CERT_REVOKED, ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE,
    ERROR_WINHTTP_SECURE_CHANNEL_ERROR, ERROR_WINHTTP_SECURE_FAILURE,
    ERROR_WINHTTP_SECURE_INVALID_CA, ERROR_WINHTTP_SECURE_INVALID_CERT, ERROR_WINHTTP_TIMEOUT,
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
    SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_ASYNC_RESULT, WINHTTP_AUTH_SCHEME_BASIC,
    WINHTTP_AUTH_TARGET_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE, WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
    WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE, WINHTTP_CALLBACK_STATUS_READ_COMPLETE,
    WINHTTP_CALLBACK_STATUS_REQUEST_ERROR, WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE,
    WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_ASYNC, WINHTTP_FLAG_REFRESH, WINHTTP_FLAG_SECURE,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_CLIENT_CERT_CONTEXT,
    WINHTTP_OPTION_CONTEXT_VALUE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_FEATURE,
    WINHTTP_OPTION_IGNORE_CERT_REVOCATION_OFFLINE, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
    WINHTTP_OPTION_REQUIRE_STREAM_END, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_OPTION_SERVER_CERT_CONTEXT, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
};
use windows_sys::Win32::Security::Cryptography::{CertFreeCertificateContext, CERT_CONTEXT};

const ASYNC_CALLBACK_FLAGS: u32 = WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
    | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
    | WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE
    | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
    | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
    | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;

struct WinHttpHandle(*mut c_void);

// WinHTTP session handles are explicitly safe to share across threads for
// concurrent `WinHttpConnect` calls; connect handles are owned by one
// request/response at a time and may be moved between threads.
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

#[derive(Debug, Clone, Copy)]
enum AsyncEvent {
    SendComplete,
    HeadersAvailable,
    DataAvailable(u32),
    ReadComplete(u32),
    RequestError(u32),
}

struct AsyncInner {
    event: Option<AsyncEvent>,
    closed: bool,
}

struct AsyncState {
    mu: Mutex<AsyncInner>,
    cv: Condvar,
}

impl AsyncState {
    fn new() -> Self {
        Self {
            mu: Mutex::new(AsyncInner {
                event: None,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn clear_event(&self) {
        let mut guard = self.mu.lock().unwrap_or_else(|p| p.into_inner());
        guard.event = None;
    }

    fn push(&self, event: AsyncEvent) {
        let mut guard = self.mu.lock().unwrap_or_else(|p| p.into_inner());
        guard.event = Some(event);
        self.cv.notify_one();
    }

    fn wait_event(&self, timeout: Option<Duration>) -> Result<AsyncEvent, Error> {
        let mut guard = self.mu.lock().unwrap_or_else(|p| p.into_inner());
        match timeout {
            None => loop {
                if let Some(ev) = guard.event.take() {
                    return Ok(ev);
                }
                if guard.closed {
                    return Err(Error::send("WinHTTP request closed unexpectedly"));
                }
                guard = self.cv.wait(guard).unwrap_or_else(|p| p.into_inner());
            },
            Some(limit) => {
                let deadline = Instant::now() + limit;
                loop {
                    if let Some(ev) = guard.event.take() {
                        return Ok(ev);
                    }
                    if guard.closed {
                        return Err(Error::send("WinHTTP request closed unexpectedly"));
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(Error::timeout("request timed out"));
                    }
                    let (next, _) = self
                        .cv
                        .wait_timeout(guard, deadline - now)
                        .unwrap_or_else(|p| p.into_inner());
                    guard = next;
                }
            }
        }
    }
}

unsafe extern "system" fn winhttp_status_callback(
    _handle: *mut c_void,
    context: usize,
    status: u32,
    status_info: *mut c_void,
    status_info_len: u32,
) {
    if context == 0 {
        return;
    }
    // SAFETY: `context` was produced by `Arc::into_raw` when the request
    // handle was initialized and remains valid until `HANDLE_CLOSING`.
    let state = unsafe { &*(context as *const AsyncState) };
    match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => state.push(AsyncEvent::SendComplete),
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => state.push(AsyncEvent::HeadersAvailable),
        WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE => {
            let avail = if !status_info.is_null() && (status_info_len as usize) >= size_of::<u32>()
            {
                // SAFETY: WinHTTP passes a pointer to a `DWORD` byte count.
                unsafe { *(status_info as *const u32) }
            } else {
                0
            };
            state.push(AsyncEvent::DataAvailable(avail));
        }
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => {
            state.push(AsyncEvent::ReadComplete(status_info_len));
        }
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            let code = if !status_info.is_null()
                && (status_info_len as usize) >= size_of::<WINHTTP_ASYNC_RESULT>()
            {
                // SAFETY: WinHTTP passes a pointer to `WINHTTP_ASYNC_RESULT`.
                unsafe { (*(status_info as *const WINHTTP_ASYNC_RESULT)).dwError }
            } else {
                ERROR_WINHTTP_CONNECTION_ERROR
            };
            state.push(AsyncEvent::RequestError(code));
        }
        WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING => {
            {
                let mut guard = state.mu.lock().unwrap_or_else(|p| p.into_inner());
                guard.closed = true;
                state.cv.notify_all();
            }
            // SAFETY: Final callback for this handle; release WinHTTP's `Arc`.
            unsafe {
                drop(Arc::from_raw(context as *const AsyncState));
            }
        }
        _ => {}
    }
}

struct AsyncRequest {
    raw: *mut c_void,
    state: Arc<AsyncState>,
    context: usize,
}

// Each `AsyncRequest` is owned exclusively by one request or `Response` body.
unsafe impl Send for AsyncRequest {}

impl AsyncRequest {
    fn new(raw: *mut c_void) -> Result<Self, Error> {
        if raw.is_null() {
            return Err(map_winhttp_error(last_error(), false));
        }
        let state = Arc::new(AsyncState::new());
        let context = Arc::into_raw(Arc::clone(&state)) as usize;

        // SAFETY: `raw` is a live request handle and `context` is a `usize`.
        let set_ctx = unsafe {
            WinHttpSetOption(
                raw,
                WINHTTP_OPTION_CONTEXT_VALUE,
                (&context as *const usize).cast(),
                size_of::<usize>() as u32,
            )
        };
        if set_ctx == 0 {
            let err = last_error();
            // SAFETY: Callback was never installed, so reclaim the raw `Arc`
            // and close `raw` immediately.
            unsafe {
                drop(Arc::from_raw(context as *const AsyncState));
                let _ = WinHttpCloseHandle(raw);
            }
            return Err(map_winhttp_error(err, false));
        }

        // SAFETY: `raw` is live and `winhttp_status_callback` matches WinHTTP's ABI.
        let prev = unsafe {
            WinHttpSetStatusCallback(raw, Some(winhttp_status_callback), ASYNC_CALLBACK_FLAGS, 0)
        };
        if prev.is_some_and(|f| f as usize == usize::MAX) {
            let err = last_error();
            let zero: usize = 0;
            // SAFETY: Callback registration failed; clear context, reclaim
            // `Arc`, and close `raw`.
            unsafe {
                let _ = WinHttpSetOption(
                    raw,
                    WINHTTP_OPTION_CONTEXT_VALUE,
                    (&zero as *const usize).cast(),
                    size_of::<usize>() as u32,
                );
                drop(Arc::from_raw(context as *const AsyncState));
                let _ = WinHttpCloseHandle(raw);
            }
            return Err(map_winhttp_error(err, false));
        }

        Ok(Self {
            raw,
            state,
            context,
        })
    }

    fn as_ptr(&self) -> *mut c_void {
        self.raw
    }

    /// `false` when WinHTTP asks for the request to be sent again.
    fn send_request(&self, body: &[u8], timeout: Option<Duration>) -> Result<bool, Error> {
        let body_len =
            u32::try_from(body.len()).map_err(|_| Error::send("request body too large"))?;
        let body_ptr = if body.is_empty() {
            ptr::null()
        } else {
            body.as_ptr().cast()
        };

        self.state.clear_event();
        // SAFETY: `self.raw` is live; `body_ptr` stays valid until either this
        // operation completes or `AsyncRequest::drop` waits for `HANDLE_CLOSING`.
        let ok = unsafe {
            WinHttpSendRequest(
                self.raw,
                ptr::null(),
                0,
                body_ptr,
                body_len,
                body_len,
                self.context,
            )
        };
        if ok == 0 {
            return resend_or_error(last_error());
        }
        match self.state.wait_event(timeout)? {
            AsyncEvent::SendComplete => Ok(true),
            AsyncEvent::RequestError(code) => resend_or_error(code),
            _ => Err(Error::send("unexpected WinHTTP send state")),
        }
    }

    /// `false` when WinHTTP asks for the request to be sent again.
    fn receive_response(&self, timeout: Option<Duration>) -> Result<bool, Error> {
        self.state.clear_event();
        // SAFETY: `self.raw` is live and has completed `WinHttpSendRequest`.
        let ok = unsafe { WinHttpReceiveResponse(self.raw, ptr::null_mut()) };
        if ok == 0 {
            return resend_or_error(last_error());
        }
        match self.state.wait_event(timeout)? {
            AsyncEvent::HeadersAvailable => Ok(true),
            AsyncEvent::RequestError(code) => resend_or_error(code),
            _ => Err(Error::send("unexpected WinHTTP response state")),
        }
    }

    fn query_data_available(&self, timeout: Option<Duration>) -> Result<u32, Error> {
        self.state.clear_event();
        // SAFETY: In `WINHTTP_FLAG_ASYNC` mode, `lpdwNumberOfBytesAvailable`
        // must be NULL; the count is delivered via `DATA_AVAILABLE`.
        let ok = unsafe { WinHttpQueryDataAvailable(self.raw, ptr::null_mut()) };
        if ok == 0 {
            return Err(map_winhttp_error(last_error(), true));
        }
        match self.state.wait_event(timeout)? {
            AsyncEvent::DataAvailable(avail) => Ok(avail),
            AsyncEvent::RequestError(code) => Err(map_winhttp_error(code, true)),
            _ => Err(Error::body("unexpected WinHTTP data-available state")),
        }
    }

    fn read_data(&self, buf: &mut [u8], timeout: Option<Duration>) -> Result<usize, Error> {
        let to_read = buf.len().min(u32::MAX as usize) as u32;
        self.state.clear_event();
        // SAFETY: In `WINHTTP_FLAG_ASYNC` mode, `lpdwNumberOfBytesRead` must be
        // NULL; caller drops `AsyncRequest` (waiting for `HANDLE_CLOSING`)
        // before releasing `buf` if this call times out.
        let ok =
            unsafe { WinHttpReadData(self.raw, buf.as_mut_ptr().cast(), to_read, ptr::null_mut()) };
        if ok == 0 {
            return Err(map_winhttp_error(last_error(), true));
        }
        match self.state.wait_event(timeout)? {
            AsyncEvent::ReadComplete(n) => Ok(n as usize),
            AsyncEvent::RequestError(code) => Err(map_winhttp_error(code, true)),
            _ => Err(Error::body("unexpected WinHTTP read state")),
        }
    }
}

impl Drop for AsyncRequest {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a live WinHTTP request handle owned exclusively
        // by `self`. Closing it cancels any in-flight async operation and
        // triggers `WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING` once WinHTTP is
        // completely done touching all buffers and `self.state`.
        let ok = unsafe { WinHttpCloseHandle(self.raw) };
        if ok != 0 {
            let mut guard = self.state.mu.lock().unwrap_or_else(|p| p.into_inner());
            while !guard.closed {
                guard = self.state.cv.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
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

        configure_tls_protocols(session.as_ptr());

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
        let raw_request = unsafe {
            WinHttpOpenRequest(
                connect.as_ptr(),
                verb_wide.as_ptr(),
                path_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            )
        };
        let request = AsyncRequest::new(raw_request)?;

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
        set_dword_option(request.as_ptr(), WINHTTP_OPTION_DISABLE_FEATURE, disabled)?;
        if https_proxy_auth {
            set_dword_option(
                request.as_ptr(),
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
            )?;
        }

        // Best-effort strict stream-end enforcement on modern Windows so
        // truncated chunked or HTTP/2 responses always fail.
        let _ = set_dword_option(request.as_ptr(), WINHTTP_OPTION_REQUIRE_STREAM_END, 1);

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
                    set_dword_option(request.as_ptr(), WINHTTP_OPTION_SECURITY_FLAGS, ignore)?;
                }
            } else if set_dword_option(
                request.as_ptr(),
                WINHTTP_OPTION_IGNORE_CERT_REVOCATION_OFFLINE,
                1,
            )
            .is_ok()
            {
                // Enable certificate revocation checking on non-loopback HTTPS
                // hosts only when this Windows version supports ignoring
                // offline revocation lookup failures.
                set_dword_option(
                    request.as_ptr(),
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    WINHTTP_ENABLE_SSL_REVOCATION,
                )?;
            }
        }

        for (name, value) in headers.iter() {
            add_header(request.as_ptr(), name, value)?;
        }
        if !is_https {
            if let Some((ref user, ref pass)) = proxy_auth {
                if !headers.contains("proxy-authorization") {
                    let raw = format!("{user}:{pass}");
                    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
                    add_header(
                        request.as_ptr(),
                        "Proxy-Authorization",
                        &format!("Basic {encoded}"),
                    )?;
                }
            }
        }

        let mut proxy_auth_retried = false;
        let mut resent = false;
        let (status, resp_headers) = loop {
            apply_request_timeouts(request.as_ptr(), timing)?;
            let send_timeout = operation_timeout(timing)?;
            let mut answered = request.send_request(body, send_timeout)?;
            if answered {
                apply_receive_timeout(request.as_ptr(), timing, false)?;
                let recv_timeout = operation_timeout(timing)?;
                answered = request.receive_response(recv_timeout)?;
            }
            if !answered {
                if resent {
                    return Err(map_winhttp_error(ERROR_WINHTTP_RESEND_REQUEST, false));
                }
                resent = true;
                continue;
            }

            let status = query_status_code(request.as_ptr())?;
            if is_https && !has_server_cert_context(request.as_ptr()) {
                // No TLS session was established, so this response came from a
                // proxy rejecting CONNECT rather than the origin server.
                if status.as_u16() == 407 && !proxy_auth_retried {
                    if let Some((ref user, ref pass)) = proxy_auth {
                        if set_proxy_basic_credentials_if_challenged(request.as_ptr(), user, pass)?
                        {
                            proxy_auth_retried = true;
                            continue;
                        }
                    }
                }
                return Err(Error::send("proxy refused the connection"));
            }

            let resp_headers = query_response_headers(request.as_ptr())?;
            break (status, resp_headers);
        };

        let backend_body = BackendBody {
            request: Some(request),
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
                configure_tls_protocols(session.as_ptr());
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
                configure_tls_protocols(session.as_ptr());
                Ok(RequestSession {
                    handle: Arc::new(session),
                    proxy_auth: named.auth,
                })
            }
        }
    }
}

fn operation_timeout(timing: RequestTiming) -> Result<Option<Duration>, Error> {
    if let Some(remaining) = timing.remaining_total()? {
        Ok(Some(remaining))
    } else {
        Ok(timing.idle_timeout)
    }
}

fn has_server_cert_context(request: *mut c_void) -> bool {
    let mut cert_ctx: *const CERT_CONTEXT = ptr::null();
    let mut len = size_of::<*const CERT_CONTEXT>() as u32;
    // SAFETY: `request` is live and `cert_ctx` receives a `PCCERT_CONTEXT`
    // owned by the caller when `WinHttpQueryOption` succeeds.
    let ok = unsafe {
        WinHttpQueryOption(
            request,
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
    request: *mut c_void,
    user: &str,
    pass: &str,
) -> Result<bool, Error> {
    let mut supported: u32 = 0;
    let mut first: u32 = 0;
    let mut target: u32 = 0;
    // SAFETY: `request` is live and output pointers are valid `u32`s.
    let queried =
        unsafe { WinHttpQueryAuthSchemes(request, &mut supported, &mut first, &mut target) };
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
            request,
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
    // Field declaration order defines drop order: request must be closed (and
    // finish `HANDLE_CLOSING`) before connect, and connect before session.
    request: Option<AsyncRequest>,
    _connect: WinHttpHandle,
    _session: Arc<WinHttpHandle>,
    timing: RequestTiming,
}

impl BackendBody {
    pub(crate) fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(ref request) = self.request else {
            return Ok(0);
        };

        if self.timing.total_deadline.is_some() {
            apply_receive_timeout(request.as_ptr(), self.timing, true)?;
        }

        let query_timeout = operation_timeout(self.timing)?;
        let available = match request.query_data_available(query_timeout) {
            Ok(avail) => avail,
            Err(err) => {
                // Close and wait for `HANDLE_CLOSING` before returning.
                self.request = None;
                return Err(err);
            }
        };
        if available == 0 {
            return Ok(0);
        }

        let read_timeout = operation_timeout(self.timing)?;
        let to_read = (available as usize).min(buf.len());
        match request.read_data(&mut buf[..to_read], read_timeout) {
            Ok(n) => Ok(n),
            Err(err) => {
                // Close and wait for `HANDLE_CLOSING` BEFORE releasing `buf`.
                self.request = None;
                Err(err)
            }
        }
    }
}

fn open_session(
    ua_ptr: *const u16,
    access_type: u32,
    proxy_ptr: *const u16,
) -> Result<WinHttpHandle, (u32, Error)> {
    // SAFETY: `ua_ptr` and `proxy_ptr` are either NULL or NUL-terminated UTF-16 strings.
    let raw = unsafe {
        WinHttpOpen(
            ua_ptr,
            access_type,
            proxy_ptr,
            ptr::null(),
            WINHTTP_FLAG_ASYNC,
        )
    };
    WinHttpHandle::new(raw).ok_or_else(|| {
        let code = last_error();
        (
            code,
            Error::config(format!("WinHttpOpen failed (code {code})")),
        )
    })
}

fn configure_tls_protocols(session: *mut c_void) {
    let tls12_and_13 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
    if set_dword_option(session, WINHTTP_OPTION_SECURE_PROTOCOLS, tls12_and_13).is_err() {
        let _ = set_dword_option(
            session,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
        );
    }
}

fn set_dword_option(handle: *mut c_void, option: u32, value: u32) -> Result<(), Error> {
    // SAFETY: `handle` is live and `value` is a valid `u32` buffer of length 4.
    let ok = unsafe {
        WinHttpSetOption(
            handle,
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

fn apply_request_timeouts(request: *mut c_void, timing: RequestTiming) -> Result<(), Error> {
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
    let ok = unsafe { WinHttpSetTimeouts(request, resolve_ms, connect_ms, send_ms, receive_ms) };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    if let Some(resp_ms) = receive_response_ms {
        set_dword_option(request, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, resp_ms)?;
    }
    Ok(())
}

fn apply_receive_timeout(
    request: *mut c_void,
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
    let ok = unsafe { WinHttpSetTimeouts(request, conn_ms, conn_ms, rem_ms, rem_ms) };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), is_body));
    }
    if !is_body {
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

fn add_header(request: *mut c_void, name: &str, value: &str) -> Result<(), Error> {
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
    let ok = unsafe { WinHttpAddRequestHeaders(request, wide.as_ptr(), char_len, modifiers) };
    if ok == 0 {
        return Err(map_winhttp_error(last_error(), false));
    }
    Ok(())
}

fn query_status_code(request: *mut c_void) -> Result<StatusCode, Error> {
    let mut status: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: `request` is live and `status` is a 4-byte output buffer.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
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

fn query_response_headers(request: *mut c_void) -> Result<Headers, Error> {
    let mut byte_len: u32 = 0;
    // SAFETY: Sizing query with NULL buffer returns required byte length in `byte_len`.
    let probe = unsafe {
        WinHttpQueryHeaders(
            request,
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
            request,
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

fn resend_or_error(code: u32) -> Result<bool, Error> {
    if code == ERROR_WINHTTP_RESEND_REQUEST {
        Ok(false)
    } else {
        Err(map_winhttp_error(code, false))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    /// A dropped response, its body half read, cancels its request at once and
    /// leaves nothing behind.
    #[test]
    fn a_dropped_response_frees_its_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 4096]);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nhi")
                .unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(10));
        });
        let client = BackendClient::new(&ClientConfig {
            no_proxy: true,
            ..ClientConfig::default()
        })
        .unwrap();
        let timing = RequestTiming {
            connect_timeout: None,
            idle_timeout: Some(Duration::from_secs(10)),
            total_deadline: None,
        };
        let url = Url::parse(&format!("http://{addr}/")).unwrap();
        let mut response = client
            .send_once(Method::Get, &url, &Headers::new(), &[], timing)
            .unwrap();
        assert!(response.body.read_chunk(&mut [0u8; 8]).unwrap() > 0);
        let request = response.body.request.as_ref().unwrap();
        // Leave an operation in flight, as a cancelled read does.
        request.state.clear_event();
        assert_ne!(
            unsafe { WinHttpQueryDataAvailable(request.as_ptr(), ptr::null_mut()) },
            0
        );
        let state = Arc::downgrade(&request.state);

        let started = Instant::now();
        drop(response);
        // WinHTTP's own reference goes just after the wait in `drop` ends.
        while state.strong_count() > 0 {
            assert!(started.elapsed() < Duration::from_secs(5), "leaked");
            std::thread::yield_now();
        }
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = done_tx.send(());
        server.join().unwrap();
    }
}
