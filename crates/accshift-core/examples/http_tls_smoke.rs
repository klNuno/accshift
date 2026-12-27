//! Manual smoke test proving real TLS certificate verification and redirect
//! handling over the public internet (for running on a Windows host or GitHub
//! Windows runner; never invoked by `cargo test`).
//!
//! Run with:
//! `cargo run -p accshift-core --example http_tls_smoke`

use accshift_core::http::{client_builder, StatusCode};
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = client_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("accshift-tls-smoke/", env!("CARGO_PKG_VERSION")))
        .build()?;

    // 1. Public HTTPS GET with valid CA chain, plus warm-cache timing on a
    //    fresh client (new TLS handshake hitting the OS revocation cache).
    let t_cold = Instant::now();
    let resp = client.get("https://example.com/").send()?;
    assert_eq!(resp.status(), StatusCode::OK, "example.com status");
    let body = resp.text()?;
    let cold_ms = t_cold.elapsed().as_millis();
    assert!(
        body.contains("Example Domain"),
        "unexpected example.com body ({} bytes)",
        body.len()
    );

    let warm_client = client_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("accshift-tls-smoke/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let t_warm_tls = Instant::now();
    let warm_resp = warm_client.get("https://example.com/").send()?;
    assert_eq!(
        warm_resp.status(),
        StatusCode::OK,
        "warm example.com status"
    );
    let _ = warm_resp.text()?;
    let warm_tls_ms = t_warm_tls.elapsed().as_millis();

    let t_reuse = Instant::now();
    let reuse_resp = client.get("https://example.com/").send()?;
    assert_eq!(
        reuse_resp.status(),
        StatusCode::OK,
        "reuse example.com status"
    );
    let _ = reuse_resp.text()?;
    let reuse_ms = t_reuse.elapsed().as_millis();

    println!(
        "PASS 1/4: https://example.com/ -> 200 OK ({} bytes, cold={}ms, warm_tls={}ms, keepalive={}ms)",
        body.len(),
        cold_ms,
        warm_tls_ms,
        reuse_ms
    );

    // 2. Expired certificate must be rejected (and error text must not leak URL).
    let bad_url = "https://expired.badssl.com/?secret=DO_NOT_LEAK_TOKEN";
    match client.get(bad_url).send() {
        Ok(r) => {
            return Err(format!(
                "expected expired.badssl.com to fail TLS verification, got {}",
                r.status()
            )
            .into());
        }
        Err(err) => {
            let text = err.to_string();
            assert!(
                !text.contains("DO_NOT_LEAK_TOKEN") && !text.contains("badssl.com"),
                "error leaked URL: {text}"
            );
            println!("PASS 2/4: expired certificate refused ({text})");
        }
    }

    // 3. Revoked certificate check (strictly required on Windows via WinHTTP
    //    WINHTTP_ENABLE_SSL_REVOCATION; reported on Unix where Linux webpki
    //    does not perform online CRL/OCSP fetches).
    let revoked_url = "https://revoked.badssl.com/?secret=DO_NOT_LEAK_REVOKED";
    match client.get(revoked_url).send() {
        Ok(r) => {
            if cfg!(windows) {
                return Err(format!(
                    "expected revoked.badssl.com to fail revocation check on Windows, got {}",
                    r.status()
                )
                .into());
            }
            println!(
                "INFO 3/4: revoked.badssl.com returned {} (no online revocation check on this OS)",
                r.status()
            );
        }
        Err(err) => {
            let text = err.to_string();
            assert!(
                !text.contains("DO_NOT_LEAK_REVOKED") && !text.contains("badssl.com"),
                "error leaked URL: {text}"
            );
            println!("PASS 3/4: revoked certificate refused ({text})");
        }
    }

    // 4. GitHub release latest.json through cross-origin redirects.
    let latest_url = "https://github.com/klNuno/accshift/releases/latest/download/latest.json";
    let resp = client.get(latest_url).send()?;
    assert_eq!(resp.status(), StatusCode::OK, "latest.json status");
    let manifest: serde_json::Value = resp.json()?;
    let version = manifest
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or("latest.json missing string version field")?;
    println!("PASS 4/4: GitHub latest.json -> 200 OK (version {version})");

    Ok(())
}
