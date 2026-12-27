//! Blocking HTTP client facade used across accshift.
//!
//! Windows uses WinHTTP through `windows-sys` (one session
//! per [`Client`], TLS 1.2 and 1.3, automatic system proxy plus
//! `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`). Linux and macOS use `ureq` 3 with
//! `rustls`, `ring` and the OS certificate store (`rustls-platform-verifier`).
//!
//! Security invariants enforced across both backends:
//! - [`Error`] never stores or displays the request URL (which can hold API
//!   keys or magic-link tokens).
//! - Redirects are handled here rather than inside the backend so
//!   `Authorization`, `Cookie`, and API-key headers never follow a redirect to
//!   another origin or across an HTTPS to HTTP downgrade.
//! - Automatic cookies, automatic authentication challenges, and response
//!   caching are disabled.
//! - `danger_accept_invalid_certs(true)` only relaxes certificate validation
//!   for loopback IP literals (`127.0.0.1`, `::1`), for the Riot local API.

mod proxy;
#[cfg(not(windows))]
mod ureq_backend;
#[cfg(windows)]
mod winhttp;

#[cfg(test)]
mod tests;

#[cfg(not(windows))]
use ureq_backend as backend;
#[cfg(windows)]
use winhttp as backend;

use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fmt;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use url::Url;

/// HTTP status code with the constants and formatting callers expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StatusCode(u16);

impl StatusCode {
    pub const OK: Self = Self(200);
    pub const NO_CONTENT: Self = Self(204);
    pub const MOVED_PERMANENTLY: Self = Self(301);
    pub const FOUND: Self = Self(302);
    pub const SEE_OTHER: Self = Self(303);
    pub const TEMPORARY_REDIRECT: Self = Self(307);
    pub const PERMANENT_REDIRECT: Self = Self(308);
    pub const BAD_REQUEST: Self = Self(400);
    pub const UNAUTHORIZED: Self = Self(401);
    pub const FORBIDDEN: Self = Self(403);
    pub const NOT_FOUND: Self = Self(404);
    pub const METHOD_NOT_ALLOWED: Self = Self(405);
    pub const REQUEST_TIMEOUT: Self = Self(408);
    pub const TOO_MANY_REQUESTS: Self = Self(429);
    pub const INTERNAL_SERVER_ERROR: Self = Self(500);
    pub const NOT_IMPLEMENTED: Self = Self(501);
    pub const BAD_GATEWAY: Self = Self(502);
    pub const SERVICE_UNAVAILABLE: Self = Self(503);

    pub fn from_u16(code: u16) -> Result<Self, Error> {
        if (100..=999).contains(&code) {
            Ok(Self(code))
        } else {
            Err(Error::send("invalid HTTP status code"))
        }
    }

    pub const fn as_u16(self) -> u16 {
        self.0
    }

    pub const fn is_success(self) -> bool {
        self.0 >= 200 && self.0 < 300
    }

    pub const fn is_redirection(self) -> bool {
        self.0 >= 300 && self.0 < 400
    }

    pub const fn is_client_error(self) -> bool {
        self.0 >= 400 && self.0 < 500
    }

    pub const fn is_server_error(self) -> bool {
        self.0 >= 500 && self.0 < 600
    }

    pub const fn canonical_reason(self) -> Option<&'static str> {
        match self.0 {
            100 => Some("Continue"),
            101 => Some("Switching Protocols"),
            200 => Some("OK"),
            201 => Some("Created"),
            202 => Some("Accepted"),
            204 => Some("No Content"),
            206 => Some("Partial Content"),
            301 => Some("Moved Permanently"),
            302 => Some("Found"),
            303 => Some("See Other"),
            304 => Some("Not Modified"),
            307 => Some("Temporary Redirect"),
            308 => Some("Permanent Redirect"),
            400 => Some("Bad Request"),
            401 => Some("Unauthorized"),
            403 => Some("Forbidden"),
            404 => Some("Not Found"),
            405 => Some("Method Not Allowed"),
            408 => Some("Request Timeout"),
            409 => Some("Conflict"),
            410 => Some("Gone"),
            413 => Some("Payload Too Large"),
            422 => Some("Unprocessable Entity"),
            429 => Some("Too Many Requests"),
            500 => Some("Internal Server Error"),
            501 => Some("Not Implemented"),
            502 => Some("Bad Gateway"),
            503 => Some("Service Unavailable"),
            504 => Some("Gateway Timeout"),
            _ => None,
        }
    }
}

impl fmt::Display for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.canonical_reason() {
            Some(reason) => write!(f, "{} {reason}", self.0),
            None => write!(f, "{}", self.0),
        }
    }
}

/// Ordered header collection with ASCII case-insensitive lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(String, String)>,
}

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the first value whose header name matches `name`
    /// ASCII-case-insensitively.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Returns every value whose header name matches `name`
    /// ASCII-case-insensitively, in arrival order (needed for `Set-Cookie`).
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.entries
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Inserts a header, replacing any existing entries with the same name.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        self.remove(&name);
        self.entries.push((name, value.into()));
    }

    /// Appends a header without removing earlier entries of the same name.
    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.push((name.into(), value.into()));
    }

    pub fn remove(&mut self, name: &str) {
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }
}

/// Redirect handling policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectPolicy {
    /// Follow up to `max` redirects; return an error on the next redirect.
    Limited(usize),
    /// Return 3xx responses directly without following `Location`.
    None,
}

impl RedirectPolicy {
    pub const fn limited(max: usize) -> Self {
        Self::Limited(max)
    }

    pub const fn none() -> Self {
        Self::None
    }
}

impl Default for RedirectPolicy {
    fn default() -> Self {
        Self::Limited(10)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Config,
    InvalidUrl,
    InvalidHeader,
    Send,
    Timeout,
    TooManyRedirects,
    Body,
    BodyTooLarge,
    Decode,
    Status(StatusCode),
}

/// HTTP client error. Never stores or displays the request URL.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    pub(crate) fn config(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Config,
            message: message.into(),
        }
    }

    pub(crate) fn invalid_url(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::InvalidUrl,
            message: message.into(),
        }
    }

    pub(crate) fn invalid_header(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::InvalidHeader,
            message: message.into(),
        }
    }

    pub(crate) fn send(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Send,
            message: message.into(),
        }
    }

    pub(crate) fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Timeout,
            message: message.into(),
        }
    }

    pub(crate) fn too_many_redirects() -> Self {
        Self {
            kind: ErrorKind::TooManyRedirects,
            message: "too many redirects".into(),
        }
    }

    pub(crate) fn body(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Body,
            message: message.into(),
        }
    }

    pub(crate) fn body_too_large() -> Self {
        Self {
            kind: ErrorKind::BodyTooLarge,
            message: "response body exceeds size limit".into(),
        }
    }

    pub(crate) fn decode(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Decode,
            message: message.into(),
        }
    }

    pub(crate) fn status_error(status: StatusCode) -> Self {
        Self {
            kind: ErrorKind::Status(status),
            message: format!("HTTP status error ({status})"),
        }
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == ErrorKind::Timeout
    }

    pub fn is_body_too_large(&self) -> bool {
        self.kind == ErrorKind::BodyTooLarge
    }

    pub fn status(&self) -> Option<StatusCode> {
        match self.kind {
            ErrorKind::Status(status) => Some(status),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            ErrorKind::Config => write!(f, "HTTP client error: {}", self.message),
            ErrorKind::InvalidUrl
            | ErrorKind::InvalidHeader
            | ErrorKind::Send
            | ErrorKind::Timeout
            | ErrorKind::TooManyRedirects => {
                write!(f, "error sending request: {}", self.message)
            }
            ErrorKind::Body | ErrorKind::BodyTooLarge => {
                write!(f, "error reading response body: {}", self.message)
            }
            ErrorKind::Decode => write!(f, "error decoding response body: {}", self.message),
            ErrorKind::Status(_) => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
}

#[cfg(windows)]
impl Method {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Timeout configuration resolved for a single request execution.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestTiming {
    pub(crate) connect_timeout: Option<Duration>,
    /// Hard wall-clock deadline covering redirects, headers, and body reads.
    pub(crate) total_deadline: Option<Instant>,
    /// Per-operation idle limit (headers and each body read reset on progress).
    pub(crate) idle_timeout: Option<Duration>,
}

impl RequestTiming {
    pub(crate) fn remaining_total(&self) -> Result<Option<Duration>, Error> {
        match self.total_deadline {
            None => Ok(None),
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    Err(Error::timeout("request timed out"))
                } else {
                    Ok(Some(deadline - now))
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ClientConfig {
    pub(crate) connect_timeout: Option<Duration>,
    pub(crate) total_timeout: Option<Duration>,
    pub(crate) idle_timeout: Option<Duration>,
    pub(crate) user_agent: Option<String>,
    pub(crate) default_headers: Headers,
    pub(crate) no_proxy: bool,
    pub(crate) explicit_proxy: Option<String>,
    pub(crate) danger_accept_invalid_certs: bool,
    pub(crate) redirect_policy: RedirectPolicy,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: None,
            total_timeout: None,
            idle_timeout: None,
            user_agent: None,
            default_headers: Headers::new(),
            no_proxy: false,
            explicit_proxy: None,
            danger_accept_invalid_certs: false,
            redirect_policy: RedirectPolicy::default(),
        }
    }
}

/// Starts building a blocking [`Client`].
pub fn client_builder() -> ClientBuilder {
    ClientBuilder::default()
}

/// Builder for a blocking HTTP [`Client`].
#[derive(Debug, Default)]
pub struct ClientBuilder {
    config: ClientConfig,
}

impl ClientBuilder {
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.config.connect_timeout = Some(timeout);
        self
    }

    /// Sets a total wall-clock timeout for a request (including redirects and
    /// reading the response body). Clears any idle timeout previously set.
    pub fn timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.config.total_timeout = timeout.into();
        if self.config.total_timeout.is_some() {
            self.config.idle_timeout = None;
        }
        self
    }

    /// Sets an idle limit (connect, response headers, and each body read),
    /// with no overall wall-clock cap. Used for large downloads that keep
    /// making progress.
    pub fn idle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.config.idle_timeout = timeout.into();
        if self.config.idle_timeout.is_some() {
            self.config.total_timeout = None;
        }
        self
    }

    pub fn user_agent(mut self, value: impl Into<String>) -> Self {
        self.config.user_agent = Some(value.into());
        self
    }

    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.default_headers.insert(name, value);
        self
    }

    pub fn default_headers(mut self, headers: Headers) -> Self {
        self.config.default_headers = headers;
        self
    }

    /// Disables all proxy usage (explicit, environment, and system proxy).
    pub fn no_proxy(mut self) -> Self {
        self.config.no_proxy = true;
        self.config.explicit_proxy = None;
        self
    }

    /// Routes requests through an explicit HTTP proxy URL (for tests or
    /// callers overriding system/env proxy discovery).
    pub fn proxy(mut self, proxy_url: impl Into<String>) -> Self {
        self.config.no_proxy = false;
        self.config.explicit_proxy = Some(proxy_url.into());
        self
    }

    /// Allows self-signed or otherwise invalid TLS certificates on loopback IP
    /// literals (`127.0.0.1` and `::1`) only. Non-loopback hosts always verify
    /// certificates.
    pub fn danger_accept_invalid_certs(mut self, accept: bool) -> Self {
        self.config.danger_accept_invalid_certs = accept;
        self
    }

    pub fn redirect(mut self, policy: RedirectPolicy) -> Self {
        self.config.redirect_policy = policy;
        self
    }

    pub fn build(self) -> Result<Client, Error> {
        if let Some(ref ua) = self.config.user_agent {
            validate_header_value(ua)?;
        }
        for (name, value) in self.config.default_headers.iter() {
            validate_header_name(name)?;
            validate_header_value(value)?;
        }
        let backend = backend::BackendClient::new(&self.config)?;
        Ok(Client {
            inner: Arc::new(ClientInner {
                config: self.config,
                backend,
            }),
        })
    }
}

struct ClientInner {
    config: ClientConfig,
    backend: backend::BackendClient,
}

/// Reusable, thread-safe blocking HTTP client.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("no_proxy", &self.inner.config.no_proxy)
            .field("redirect_policy", &self.inner.config.redirect_policy)
            .finish()
    }
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn get(&self, url: impl IntoUrl) -> RequestBuilder<'_> {
        RequestBuilder::new(self, Method::Get, url.into_url())
    }

    pub fn post(&self, url: impl IntoUrl) -> RequestBuilder<'_> {
        RequestBuilder::new(self, Method::Post, url.into_url())
    }
}

/// Types that can be converted into a validated HTTP(S) [`Url`].
pub trait IntoUrl {
    fn into_url(self) -> Result<Url, Error>;
}

impl IntoUrl for Url {
    fn into_url(self) -> Result<Url, Error> {
        validate_url(self)
    }
}

impl IntoUrl for &Url {
    fn into_url(self) -> Result<Url, Error> {
        validate_url(self.clone())
    }
}

impl IntoUrl for &str {
    fn into_url(self) -> Result<Url, Error> {
        let parsed = Url::parse(self).map_err(|_| Error::invalid_url("invalid URL"))?;
        validate_url(parsed)
    }
}

impl IntoUrl for String {
    fn into_url(self) -> Result<Url, Error> {
        self.as_str().into_url()
    }
}

impl IntoUrl for &String {
    fn into_url(self) -> Result<Url, Error> {
        self.as_str().into_url()
    }
}

fn validate_url(url: Url) -> Result<Url, Error> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::invalid_url("unsupported URL scheme"));
    }
    if url.host_str().is_none() {
        return Err(Error::invalid_url("URL has no host"));
    }
    Ok(url)
}

/// Builder for a single HTTP request.
pub struct RequestBuilder<'a> {
    client: &'a Client,
    method: Method,
    url: Result<Url, Error>,
    headers: Headers,
    body: Vec<u8>,
    body_error: Option<Error>,
    timeout_override: Option<Duration>,
}

impl<'a> RequestBuilder<'a> {
    fn new(client: &'a Client, method: Method, url: Result<Url, Error>) -> Self {
        let mut headers = client.inner.config.default_headers.clone();
        if !headers.contains("accept") {
            headers.insert("Accept", "*/*");
        }
        Self {
            client,
            method,
            url,
            headers,
            body: Vec::new(),
            body_error: None,
            timeout_override: None,
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name, value);
        self
    }

    pub fn headers(mut self, headers: Headers) -> Self {
        for (k, v) in headers.entries {
            self.headers.insert(k, v);
        }
        self
    }

    pub fn basic_auth(self, username: &str, password: Option<&str>) -> Self {
        let raw = match password {
            Some(pass) => format!("{username}:{pass}"),
            None => format!("{username}:"),
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
        self.header("Authorization", format!("Basic {encoded}"))
    }

    pub fn bearer_auth(self, token: &str) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn json<T: Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => {
                self.body = bytes;
                if !self.headers.contains("content-type") {
                    self.headers.insert("Content-Type", "application/json");
                }
            }
            Err(error) => {
                self.body_error = Some(Error::send(format!("failed to serialize JSON: {error}")));
            }
        }
        self
    }

    /// Overrides the total timeout for this request only.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout_override = Some(timeout);
        self
    }

    pub fn send(mut self) -> Result<Response, Error> {
        if let Some(error) = self.body_error {
            return Err(error);
        }
        let mut current_url = self.url?;
        for (name, value) in self.headers.iter() {
            validate_header_name(name)?;
            validate_header_value(value)?;
        }

        let cfg = &self.client.inner.config;
        let timing = if let Some(total) = self.timeout_override.or(cfg.total_timeout) {
            RequestTiming {
                connect_timeout: cfg.connect_timeout,
                total_deadline: Some(Instant::now() + total),
                idle_timeout: None,
            }
        } else {
            RequestTiming {
                connect_timeout: cfg.connect_timeout,
                total_deadline: None,
                idle_timeout: cfg.idle_timeout,
            }
        };

        let mut method = self.method;
        let mut hops = 0usize;

        loop {
            let _ = timing.remaining_total()?;
            let response = self.client.inner.backend.send_once(
                method,
                &current_url,
                &self.headers,
                &self.body,
                timing,
            )?;

            let status = response.status();
            if is_redirect_status(status) {
                if let Some(location) = response.headers().get("location").map(str::to_string) {
                    let max_redirects = match cfg.redirect_policy {
                        RedirectPolicy::None => return Ok(response),
                        RedirectPolicy::Limited(max) => max,
                    };
                    if hops >= max_redirects {
                        return Err(Error::too_many_redirects());
                    }
                    let next_url = current_url
                        .join(&location)
                        .map_err(|_| Error::send("invalid redirect location"))
                        .and_then(validate_url)?;

                    if !same_origin(&current_url, &next_url) {
                        strip_sensitive_headers(&mut self.headers);
                    }

                    // RFC 9110: 303 always becomes GET; 301/302 convert POST to GET.
                    if status == StatusCode::SEE_OTHER
                        || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
                            && method == Method::Post)
                    {
                        method = Method::Get;
                        self.body.clear();
                        self.headers.remove("content-type");
                        self.headers.remove("content-length");
                    }

                    drop(response);
                    current_url = next_url;
                    hops += 1;
                    continue;
                }
            }

            return Ok(response);
        }
    }
}

/// Blocking HTTP response whose body is read incrementally.
pub struct Response {
    status: StatusCode,
    headers: Headers,
    expected_len: Option<u64>,
    bytes_read: u64,
    body: backend::BackendBody,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("expected_len", &self.expected_len)
            .finish()
    }
}

impl Response {
    pub(crate) fn new(status: StatusCode, headers: Headers, body: backend::BackendBody) -> Self {
        let expected_len = if status == StatusCode::NO_CONTENT || status.as_u16() == 304 {
            None
        } else {
            headers
                .get("content-length")
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        Self {
            status,
            headers,
            expected_len,
            bytes_read: 0,
            body,
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn content_length(&self) -> Option<u64> {
        self.expected_len
    }

    pub fn error_for_status(self) -> Result<Self, Error> {
        if self.status.is_client_error() || self.status.is_server_error() {
            Err(Error::status_error(self.status))
        } else {
            Ok(self)
        }
    }

    /// Reads the next chunk of response body bytes into `buf`. Returns `Ok(0)`
    /// on clean end-of-body, or an error if the stream ended before
    /// `Content-Length` bytes arrived.
    pub fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.body.read_chunk(buf)?;
        if n == 0 {
            if let Some(expected) = self.expected_len {
                if self.bytes_read < expected {
                    return Err(Error::body("unexpected end of response body"));
                }
            }
            return Ok(0);
        }
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        Ok(n)
    }

    /// Reads the whole body under a hard byte cap. Fast-rejects when an
    /// announced `Content-Length` already exceeds `max_bytes`.
    pub fn read_to_vec_capped(mut self, max_bytes: usize) -> Result<Vec<u8>, Error> {
        if let Some(len) = self.expected_len {
            if len > max_bytes as u64 {
                return Err(Error::body_too_large());
            }
        }
        let capacity = self.expected_len.unwrap_or(0).min(max_bytes as u64) as usize;
        let mut out = Vec::with_capacity(capacity);
        let mut chunk = [0u8; 8192];
        loop {
            let n = self.read_chunk(&mut chunk)?;
            if n == 0 {
                break;
            }
            if n > max_bytes.saturating_sub(out.len()) {
                return Err(Error::body_too_large());
            }
            out.extend_from_slice(&chunk[..n]);
        }
        Ok(out)
    }

    pub fn bytes(mut self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = self.read_chunk(&mut chunk)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        Ok(out)
    }

    pub fn text(self) -> Result<String, Error> {
        let bytes = self.bytes()?;
        String::from_utf8(bytes).map_err(|e| Error::decode(e.to_string()))
    }

    pub fn json<T: DeserializeOwned>(self) -> Result<T, Error> {
        let bytes = self.bytes()?;
        serde_json::from_slice(&bytes).map_err(|e| Error::decode(e.to_string()))
    }
}

impl Read for Response {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_chunk(buf).map_err(|error| {
            let kind = if error.is_timeout() {
                io::ErrorKind::TimedOut
            } else {
                io::ErrorKind::Other
            };
            io::Error::new(kind, error.to_string())
        })
    }
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.port_or_known_default() == b.port_or_known_default()
        && match (a.host_str(), b.host_str()) {
            (Some(ha), Some(hb)) => ha.eq_ignore_ascii_case(hb),
            _ => false,
        }
}

/// Headers that must never cross an origin boundary on redirect.
const SENSITIVE_REDIRECT_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-csrf-token",
];

fn strip_sensitive_headers(headers: &mut Headers) {
    for name in SENSITIVE_REDIRECT_HEADERS {
        headers.remove(name);
    }
}

/// True only for loopback IP literals (`127.0.0.1` or `::1`).
pub(crate) fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let bare = host.trim_matches(['[', ']']);
        bare == "127.0.0.1" || bare == "::1"
    })
}

fn validate_header_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || !name.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b':' | b'('
                        | b')'
                        | b'<'
                        | b'>'
                        | b'@'
                        | b','
                        | b';'
                        | b'\\'
                        | b'"'
                        | b'/'
                        | b'['
                        | b']'
                        | b'?'
                        | b'='
                        | b'{'
                        | b'}'
                )
        })
    {
        return Err(Error::invalid_header("invalid header name"));
    }
    Ok(())
}

fn validate_header_value(value: &str) -> Result<(), Error> {
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(Error::invalid_header("invalid header value"));
    }
    Ok(())
}

/// A client whose first request fails on this machine: its proxy hangs up.
#[cfg(test)]
pub(crate) fn unreachable_client() -> Client {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || drop(listener.accept()));
    client_builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}
