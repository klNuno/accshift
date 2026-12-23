//! Where every HTTP client starts. reqwest 0.13 is built with
//! `rustls-no-provider`, so ring is installed as the process-wide rustls
//! provider before the first client, the provider reqwest 0.12's
//! `rustls-tls` built in, rather than reqwest 0.13's default aws-lc-rs.

use std::sync::Once;

fn install_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // Err only when another provider is already the default: kept.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// `reqwest::Client::builder()` once the crypto provider is installed.
pub fn client_builder() -> reqwest::ClientBuilder {
    install_crypto_provider();
    reqwest::Client::builder()
}

/// `reqwest::blocking::Client::builder()` once the crypto provider is
/// installed.
pub fn blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    install_crypto_provider();
    reqwest::blocking::Client::builder()
}

/// A client whose first request fails on this machine: its proxy hangs up.
#[cfg(test)]
pub(crate) fn unreachable_client() -> reqwest::Client {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || drop(listener.accept()));
    client_builder()
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap()
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_builders_build_a_client() {
        super::client_builder().build().unwrap();
        super::blocking_client_builder().build().unwrap();
    }
}
