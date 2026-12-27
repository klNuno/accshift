//! Linux and macOS HTTP backend built on `ureq` 3 with `rustls` (`ring`) and
//! the OS certificate store (`rustls-platform-verifier`).

use super::proxy::{self, NamedProxy, ProxyResolution, ProxyScheme};
use super::{
    is_loopback_host, ClientConfig, Error, Headers, Method, RequestTiming, Response, StatusCode,
};
use std::io::{self, Read};
use std::sync::Once;
use ureq::config::AutoHeaderValue;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, BodyReader, Proxy, ProxyProtocol};
use url::Url;

static INSTALL_CRYPTO_PROVIDER: Once = Once::new();

fn ensure_crypto_provider() {
    INSTALL_CRYPTO_PROVIDER.call_once(|| {
        // Ignore Err if a provider was already installed by the host or tests.
        // We keep `ring` over `aws-lc-rs` to avoid native CMake/NASM build
        // requirements and extra binary weight on Linux and macOS.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub(crate) struct BackendClient {
    agent: Agent,
    /// Separate agent with TLS certificate verification disabled, used ONLY for
    /// loopback IP literals (`127.0.0.1` / `::1`) when opted in (Riot local API).
    loopback_unverified_agent: Option<Agent>,
    no_proxy: bool,
    explicit_proxy: Option<Proxy>,
}

impl BackendClient {
    pub(crate) fn new(config: &ClientConfig) -> Result<Self, Error> {
        ensure_crypto_provider();

        let explicit_proxy = match config.explicit_proxy.as_deref() {
            Some(raw) if !config.no_proxy => {
                let named = proxy::parse_proxy_url(raw)?;
                Some(to_ureq_proxy(&named)?)
            }
            _ => None,
        };

        let verified = build_agent(config, false);
        let loopback_unverified_agent = if config.danger_accept_invalid_certs {
            Some(build_agent(config, true))
        } else {
            None
        };

        Ok(Self {
            agent: verified,
            loopback_unverified_agent,
            no_proxy: config.no_proxy,
            explicit_proxy,
        })
    }

    fn resolve_proxy(&self, url: &Url) -> Result<Option<Proxy>, Error> {
        if self.no_proxy {
            return Ok(None);
        }
        if let Some(ref proxy) = self.explicit_proxy {
            return Ok(Some(proxy.clone()));
        }
        match proxy::resolve_from_env(url)? {
            ProxyResolution::Direct | ProxyResolution::System => Ok(None),
            ProxyResolution::Named(named) => to_ureq_proxy(&named).map(Some),
        }
    }

    pub(crate) fn send_once(
        &self,
        method: Method,
        url: &Url,
        headers: &Headers,
        body: &[u8],
        timing: RequestTiming,
    ) -> Result<Response, Error> {
        let agent = if url.scheme() == "https" && is_loopback_host(url) {
            self.loopback_unverified_agent
                .as_ref()
                .unwrap_or(&self.agent)
        } else {
            &self.agent
        };

        let resolved_proxy = self.resolve_proxy(url)?;
        let remaining = timing.remaining_total()?;
        let response = match method {
            Method::Get => {
                let mut req = agent.get(url.as_str());
                req = apply_request_config(req, timing, remaining, resolved_proxy);
                for (name, value) in headers.iter() {
                    req = req.header(name, value);
                }
                req.call().map_err(|e| map_ureq_error(e, false))?
            }
            Method::Post => {
                let mut req = agent.post(url.as_str());
                req = apply_request_config(req, timing, remaining, resolved_proxy);
                for (name, value) in headers.iter() {
                    req = req.header(name, value);
                }
                req.send(body).map_err(|e| map_ureq_error(e, false))?
            }
        };

        let status = StatusCode::from_u16(response.status().as_u16())?;
        let mut resp_headers = Headers::new();
        for (name, value) in response.headers().iter() {
            if let Ok(text) = value.to_str() {
                resp_headers.append(name.as_str(), text);
            }
        }
        let reader = response.into_body().into_reader();
        Ok(Response::new(
            status,
            resp_headers,
            BackendBody { reader, timing },
        ))
    }
}

fn to_ureq_proxy(named: &NamedProxy) -> Result<Proxy, Error> {
    let protocol = match named.scheme {
        ProxyScheme::Http => ProxyProtocol::Http,
        ProxyScheme::Https => ProxyProtocol::Https,
    };
    let mut builder = Proxy::builder(protocol).host(&named.host).port(named.port);
    if let Some((ref user, ref pass)) = named.auth {
        builder = builder.username(user).password(pass);
    }
    builder
        .build()
        .map_err(|_| Error::config("invalid proxy configuration"))
}

fn build_agent(config: &ClientConfig, disable_verification: bool) -> Agent {
    let mut tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier);
    if disable_verification {
        tls = tls.disable_verification(true);
    }

    // Disable ureq's built-in env proxy lookup; `send_once` resolves proxies
    // per request through `http::proxy` so env var precedence, NO_PROXY rules,
    // and SOCKS rejection match across platforms.
    let mut builder = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .accept(AutoHeaderValue::None)
        .accept_encoding(AutoHeaderValue::None)
        .proxy(None)
        .tls_config(tls.build());

    match &config.user_agent {
        Some(ua) => builder = builder.user_agent(ua.clone()),
        None => builder = builder.user_agent(AutoHeaderValue::None),
    }

    Agent::new_with_config(builder.build())
}

fn apply_request_config<S>(
    req: ureq::RequestBuilder<S>,
    timing: RequestTiming,
    remaining_total: Option<std::time::Duration>,
    proxy: Option<Proxy>,
) -> ureq::RequestBuilder<S> {
    let mut cfg = req.config().proxy(proxy);
    if let Some(remaining) = remaining_total {
        cfg = cfg
            .timeout_global(Some(remaining))
            .timeout_connect(timing.connect_timeout.map(|c| c.min(remaining)))
            .timeout_resolve(None)
            .timeout_send_request(None)
            .timeout_send_body(None)
            .timeout_recv_response(None)
            .timeout_recv_body(None)
            .timeout_per_read(None)
            .timeout_per_write(None);
    } else if let Some(idle) = timing.idle_timeout {
        let connect = timing.connect_timeout.map_or(idle, |c| c.min(idle));
        cfg = cfg
            .timeout_global(None)
            .timeout_per_call(None)
            .timeout_resolve(Some(idle))
            .timeout_connect(Some(connect))
            .timeout_send_request(Some(idle))
            .timeout_send_body(Some(idle))
            .timeout_recv_response(Some(idle))
            .timeout_recv_body(None)
            .timeout_per_read(Some(idle))
            .timeout_per_write(Some(idle));
    } else {
        cfg = cfg
            .timeout_global(None)
            .timeout_connect(timing.connect_timeout);
    }
    cfg.build()
}

pub(crate) struct BackendBody {
    reader: BodyReader<'static>,
    timing: RequestTiming,
}

impl BackendBody {
    pub(crate) fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let _ = self.timing.remaining_total()?;
        self.reader
            .read(buf)
            .map_err(|io_err| map_ureq_error(ureq::Error::from(io_err), true))
    }
}

fn map_ureq_error(error: ureq::Error, is_body: bool) -> Error {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => Error::timeout("request timed out"),
        ureq::Error::Io(ref io_err)
            if matches!(
                io_err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Error::timeout("request timed out")
        }
        ureq::Error::HostNotFound => Error::send("DNS resolution failed"),
        ureq::Error::ConnectionFailed => Error::send("connection failed"),
        ureq::Error::InvalidProxyUrl => Error::config("invalid proxy configuration"),
        ureq::Error::ConnectProxyFailed(_) => Error::send("proxy CONNECT failed"),
        ureq::Error::BadUri(_) => Error::invalid_url("invalid URL"),
        ureq::Error::RequireHttpsOnly(_) => Error::invalid_url("HTTPS required"),
        ureq::Error::TooManyRedirects => Error::too_many_redirects(),
        ureq::Error::RedirectFailed => Error::send("redirect failed"),
        ureq::Error::Tls(msg) => Error::send(format!("TLS error: {msg}")),
        ureq::Error::Rustls(err) => Error::send(format!("TLS error: {err}")),
        ureq::Error::TlsRequired => Error::send("TLS required"),
        ureq::Error::BodyExceedsLimit(_) => Error::body_too_large(),
        ureq::Error::LargeResponseHeader(_, _) => Error::send("response headers too large"),
        ureq::Error::Protocol(err) => {
            if is_body {
                Error::body(format!("HTTP protocol error: {err}"))
            } else {
                Error::send(format!("HTTP protocol error: {err}"))
            }
        }
        ureq::Error::Io(io_err) => {
            if is_body {
                Error::body(format!("I/O error ({:?})", io_err.kind()))
            } else {
                Error::send(format!("I/O error ({:?})", io_err.kind()))
            }
        }
        ureq::Error::Http(_) => Error::send("invalid HTTP request or header"),
        other => {
            let _ = other;
            if is_body {
                Error::body("HTTP response read failed")
            } else {
                Error::send("HTTP request failed")
            }
        }
    }
}
