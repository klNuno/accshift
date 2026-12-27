//! Environment-variable proxy parsing (`HTTP_PROXY`, `HTTPS_PROXY`,
//! `ALL_PROXY`, `NO_PROXY`) shared by the WinHTTP and `ureq` backends.
//!
//! Both backends resolve environment proxies through this module so scheme
//! precedence, `NO_PROXY` matching (bare domains, `.suffix`, ports, CIDRs,
//! `*`), and unsupported proxy schemes behave consistently across platforms.

use super::Error;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use url::Url;

/// How a single request should pick its proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProxyResolution {
    /// Bypass every proxy (including Windows system proxy).
    Direct,
    /// No env proxy matched; use Windows system proxy or direct on Unix.
    System,
    /// Route through a specific HTTP(S) proxy with optional Basic credentials.
    Named(NamedProxy),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyScheme {
    Http,
    #[cfg_attr(windows, allow(dead_code))]
    Https,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedProxy {
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) scheme: ProxyScheme,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) host: String,
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) port: u16,
    /// `host:port` formatted for `WINHTTP_PROXY_INFO::lpszProxy`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) host_port: String,
    /// Optional `(username, password)` decoded from the proxy URL userinfo.
    pub(crate) auth: Option<(String, String)>,
}

/// Parses an explicit or environment proxy URL (`http://host:port`,
/// `http://user:pass@host:port`, `https://...` on Unix, or bare `host:port`)
/// into a [`NamedProxy`].
pub(crate) fn parse_proxy_url(raw: &str) -> Result<NamedProxy, Error> {
    parse_proxy_url_with_policy(raw, !cfg!(windows))
}

fn parse_proxy_url_with_policy(raw: &str, allow_https_proxy: bool) -> Result<NamedProxy, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::config("invalid proxy configuration"));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed =
        Url::parse(&with_scheme).map_err(|_| Error::config("invalid proxy configuration"))?;
    let scheme = match parsed.scheme() {
        "http" => ProxyScheme::Http,
        "https" => {
            if !allow_https_proxy {
                return Err(Error::config(
                    "HTTPS proxy URLs are not supported on Windows",
                ));
            }
            ProxyScheme::Https
        }
        "socks" | "socks4" | "socks4a" | "socks5" | "socks5h" => {
            return Err(Error::config("SOCKS proxies are not supported"));
        }
        _ => return Err(Error::config("unsupported proxy scheme")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| Error::config("invalid proxy configuration"))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| Error::config("invalid proxy configuration"))?;
    let host_port = format!("{host}:{port}");
    let auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        Some((
            percent_decode(parsed.username()),
            percent_decode(parsed.password().unwrap_or("")),
        ))
    } else {
        None
    };
    Ok(NamedProxy {
        scheme,
        host: host.to_string(),
        port,
        host_port,
        auth,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves the proxy for `target` from `NO_PROXY`, `HTTP_PROXY`,
/// `HTTPS_PROXY`, and `ALL_PROXY` (uppercase first, then lowercase, matching
/// reqwest). Returns [`ProxyResolution::Direct`] when `NO_PROXY` matches (even
/// if no proxy env var is set), [`ProxyResolution::System`] when no env proxy
/// applies, or an error for unsupported/invalid proxy URLs.
pub(crate) fn resolve_from_env(target: &Url) -> Result<ProxyResolution, Error> {
    resolve_with_lookup(target, |key| std::env::var(key).ok(), !cfg!(windows))
}

fn resolve_with_lookup(
    target: &Url,
    lookup: impl Fn(&str) -> Option<String>,
    allow_https_proxy: bool,
) -> Result<ProxyResolution, Error> {
    let get_var = |upper: &str, lower: &str| {
        lookup(upper)
            .filter(|v| !v.trim().is_empty())
            .or_else(|| lookup(lower).filter(|v| !v.trim().is_empty()))
    };

    // Check NO_PROXY first so excluded hosts bypass system proxies too.
    if let Some(no_proxy) = get_var("NO_PROXY", "no_proxy") {
        if matches_no_proxy(target, &no_proxy) {
            return Ok(ProxyResolution::Direct);
        }
    }

    let proxy_raw = match target.scheme() {
        "http" => get_var("HTTP_PROXY", "http_proxy").or_else(|| get_var("ALL_PROXY", "all_proxy")),
        "https" => {
            get_var("HTTPS_PROXY", "https_proxy").or_else(|| get_var("ALL_PROXY", "all_proxy"))
        }
        _ => None,
    };

    let Some(proxy_raw) = proxy_raw else {
        return Ok(ProxyResolution::System);
    };

    let named = parse_proxy_url_with_policy(&proxy_raw, allow_https_proxy)?;
    Ok(ProxyResolution::Named(named))
}

/// Returns true when `target` matches any comma-separated rule in `no_proxy`.
pub(crate) fn matches_no_proxy(target: &Url, no_proxy: &str) -> bool {
    let Some(raw_host) = target.host_str() else {
        return false;
    };
    let host = raw_host.trim_matches(['[', ']']).to_ascii_lowercase();
    let port = target.port_or_known_default();
    let target_ip = host.parse::<IpAddr>().ok();

    for entry in no_proxy.split(',') {
        let rule = entry.trim();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if let Some(ip) = target_ip {
            if matches_cidr(ip, rule) {
                return true;
            }
        }
        let (rule_host, rule_port) = split_rule_host_port(rule);
        if let Some(expected_port) = rule_port {
            if port != Some(expected_port) {
                continue;
            }
        }
        let pattern = rule_host.trim_matches(['[', ']']).to_ascii_lowercase();
        if pattern.is_empty() {
            continue;
        }
        if let Some(suffix) = pattern.strip_prefix('.') {
            if host == suffix || host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if host == pattern || host.ends_with(&format!(".{pattern}")) {
            return true;
        }
    }
    false
}

fn split_rule_host_port(rule: &str) -> (&str, Option<u16>) {
    if let Some(rest) = rule.strip_prefix('[') {
        if let Some((ip, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (ip, port);
        }
        return (rule, None);
    }
    // Single colon means host:port; multiple colons mean bare IPv6 literal.
    if rule.matches(':').count() == 1 {
        if let Some((host, port_str)) = rule.split_once(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return (host, Some(port));
            }
        }
    }
    (rule, None)
}

fn matches_cidr(ip: IpAddr, rule: &str) -> bool {
    let Some((net_str, prefix_str)) = rule.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_str.parse::<u32>() else {
        return false;
    };
    match (ip, net_str.trim_matches(['[', ']']).parse::<IpAddr>()) {
        (IpAddr::V4(addr), Ok(IpAddr::V4(net))) if prefix <= 32 => ipv4_in_cidr(addr, net, prefix),
        (IpAddr::V6(addr), Ok(IpAddr::V6(net))) if prefix <= 128 => ipv6_in_cidr(addr, net, prefix),
        _ => false,
    }
}

fn ipv4_in_cidr(addr: Ipv4Addr, net: Ipv4Addr, prefix: u32) -> bool {
    if prefix == 0 {
        return true;
    }
    let mask = !0u32 << (32 - prefix);
    (u32::from(addr) & mask) == (u32::from(net) & mask)
}

fn ipv6_in_cidr(addr: Ipv6Addr, net: Ipv6Addr, prefix: u32) -> bool {
    if prefix == 0 {
        return true;
    }
    let mask = !0u128 << (128 - prefix);
    (u128::from(addr) & mask) == (u128::from(net) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::ErrorKind;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn resolves_scheme_specific_and_all_proxy_vars() {
        let lookup = env_map(&[
            ("HTTP_PROXY", "http://proxy.local:8080"),
            ("HTTPS_PROXY", "http://user:p%40ss@secure.local:8443"),
        ]);
        let http_url = Url::parse("http://example.com/a").unwrap();
        let https_url = Url::parse("https://example.com/a").unwrap();

        assert_eq!(
            resolve_with_lookup(&http_url, &lookup, false).unwrap(),
            ProxyResolution::Named(NamedProxy {
                scheme: ProxyScheme::Http,
                host: "proxy.local".into(),
                port: 8080,
                host_port: "proxy.local:8080".into(),
                auth: None,
            })
        );
        assert_eq!(
            resolve_with_lookup(&https_url, &lookup, false).unwrap(),
            ProxyResolution::Named(NamedProxy {
                scheme: ProxyScheme::Http,
                host: "secure.local".into(),
                port: 8443,
                host_port: "secure.local:8443".into(),
                auth: Some(("user".into(), "p@ss".into())),
            })
        );

        // HTTP_PROXY alone must not apply to HTTPS requests.
        let http_only = env_map(&[("HTTP_PROXY", "http://proxy.local:8080")]);
        assert_eq!(
            resolve_with_lookup(&https_url, &http_only, true).unwrap(),
            ProxyResolution::System
        );

        let all_only = env_map(&[("all_proxy", "http://127.0.0.1:3128")]);
        assert_eq!(
            resolve_with_lookup(&https_url, &all_only, true).unwrap(),
            ProxyResolution::Named(NamedProxy {
                scheme: ProxyScheme::Http,
                host: "127.0.0.1".into(),
                port: 3128,
                host_port: "127.0.0.1:3128".into(),
                auth: None,
            })
        );
    }

    #[test]
    fn no_proxy_bypasses_hosts_suffixes_ports_cidrs_and_system_proxy() {
        let lookup = env_map(&[
            ("HTTPS_PROXY", "http://proxy.local:8080"),
            (
                "NO_PROXY",
                "localhost, example.org, .internal.test, api.example.com:8443, 127.0.0.1, 192.168.1.0/24",
            ),
        ]);

        for direct in [
            "https://localhost/foo",
            "https://sub.example.org/foo",
            "https://example.org/foo",
            "https://sub.internal.test/foo",
            "https://internal.test/foo",
            "https://api.example.com:8443/foo",
            "https://127.0.0.1:9000/foo",
            "https://192.168.1.42/foo",
        ] {
            let url = Url::parse(direct).unwrap();
            assert_eq!(
                resolve_with_lookup(&url, &lookup, true).unwrap(),
                ProxyResolution::Direct,
                "{direct}"
            );
        }

        for proxied in [
            "https://api.example.com/foo",
            "https://notinternal.test/foo",
            "https://192.168.2.1/foo",
        ] {
            let url = Url::parse(proxied).unwrap();
            assert!(
                matches!(
                    resolve_with_lookup(&url, &lookup, true).unwrap(),
                    ProxyResolution::Named(_)
                ),
                "{proxied}"
            );
        }

        // NO_PROXY must return Direct even when no HTTP(S)_PROXY env var is set
        // so Windows system proxies are bypassed too.
        let no_proxy_only = env_map(&[("NO_PROXY", "internal.test")]);
        let excluded = Url::parse("https://api.internal.test/v1").unwrap();
        let other = Url::parse("https://example.com/v1").unwrap();
        assert_eq!(
            resolve_with_lookup(&excluded, &no_proxy_only, false).unwrap(),
            ProxyResolution::Direct
        );
        assert_eq!(
            resolve_with_lookup(&other, &no_proxy_only, false).unwrap(),
            ProxyResolution::System
        );
    }

    #[test]
    fn socks_and_invalid_env_proxies_return_config_error_never_direct() {
        let https_url = Url::parse("https://example.com/a").unwrap();

        for raw in [
            "socks5://127.0.0.1:1080",
            "socks5h://user:pass@127.0.0.1:1080",
            "socks4://127.0.0.1:1080",
            "socks4a://127.0.0.1:1080",
            "ftp://proxy.local:21",
            "http://[::1",
        ] {
            let lookup = env_map(&[("ALL_PROXY", raw)]);
            let err = resolve_with_lookup(&https_url, &lookup, true).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Config, "{raw}");
        }
    }

    #[test]
    fn https_proxy_url_is_rejected_on_windows_and_allowed_on_unix() {
        let https_url = Url::parse("https://example.com/a").unwrap();
        let lookup = env_map(&[("HTTPS_PROXY", "https://proxy.local:8443")]);

        let win_err = resolve_with_lookup(&https_url, &lookup, false).unwrap_err();
        assert_eq!(win_err.kind(), ErrorKind::Config);
        assert!(win_err.to_string().contains("HTTPS proxy"), "{win_err}");

        assert_eq!(
            resolve_with_lookup(&https_url, &lookup, true).unwrap(),
            ProxyResolution::Named(NamedProxy {
                scheme: ProxyScheme::Https,
                host: "proxy.local".into(),
                port: 8443,
                host_port: "proxy.local:8443".into(),
                auth: None,
            })
        );
    }

    #[test]
    fn wildcard_no_proxy_bypasses_everything() {
        let url = Url::parse("https://example.com").unwrap();
        assert!(matches_no_proxy(&url, "*"));
    }

    #[test]
    fn no_env_proxy_uses_system_proxy() {
        let url = Url::parse("https://example.com").unwrap();
        assert_eq!(
            resolve_with_lookup(&url, env_map(&[]), false).unwrap(),
            ProxyResolution::System
        );
    }
}
