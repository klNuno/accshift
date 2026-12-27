//! Manual smoke test proving real TLS certificate verification and redirect
//! handling over the public internet (for running on a Windows host or GitHub
//! Windows runner; never invoked by `cargo test`).
//!
//! Run with:
//! `cargo run -p accshift-core --example http_tls_smoke`

use accshift_core::http::{client_builder, StatusCode};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = client_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("accshift-tls-smoke/", env!("CARGO_PKG_VERSION")))
        .build()?;

    // 1. Public HTTPS GET with valid CA chain.
    let resp = client.get("https://example.com/").send()?;
    assert_eq!(resp.status(), StatusCode::OK, "example.com status");
    let body = resp.text()?;
    assert!(
        body.contains("Example Domain"),
        "unexpected example.com body ({} bytes)",
        body.len()
    );
    println!(
        "PASS 1/3: https://example.com/ -> 200 OK ({} bytes)",
        body.len()
    );

    // 2. Bad certificate must be rejected (and error text must not leak URL).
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
            println!("PASS 2/3: bad certificate refused ({text})");
        }
    }

    // 3. GitHub release latest.json through cross-origin redirects.
    let latest_url = "https://github.com/klNuno/accshift/releases/latest/download/latest.json";
    let resp = client.get(latest_url).send()?;
    assert_eq!(resp.status(), StatusCode::OK, "latest.json status");
    let manifest: serde_json::Value = resp.json()?;
    let version = manifest
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or("latest.json missing string version field")?;
    println!("PASS 3/3: GitHub latest.json -> 200 OK (version {version})");

    Ok(())
}
