//! The updater against a local HTTP server on 127.0.0.1: a `latest.json`
//! and an artifact signed by a key generated here, as `tauri signer` does.
//! The install side effects go to a recording host; no installer runs.

use accshift_app::lifecycle::process;
use accshift_app::lifecycle::update_flow::{
    classify_update_check_error, install_on_quit, run_command, ApplyHost, CommandResult,
    UpdateCommand, UpdateErrorCode,
};
use accshift_app::lifecycle::updater::{
    bundle_type, bundle_type_from_marker, escape_nsis_current_exe_arg, fallback_targets,
    installer_for_bundle_type, installs_unattended, parse_manifest, remove_stale_setups,
    updater_arch, updater_os, verify_signature, ApplyMode, BundleType, Installer, InstallerHost,
    RemoteReleaseInner, Update, Updater, UpdaterConfig, UpdaterError, PUBKEY, UPDATER_TIMEOUT,
    UPDATER_USER_AGENT,
};
use base64::Engine;
use semver::Version;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use url::Url;

// ---------------------------------------------------------------------------
// Local HTTP server

#[derive(Debug, Clone)]
struct Request {
    path: String,
    headers: HashMap<String, String>,
}

type Route = dyn Fn(&str) -> (u16, Vec<u8>) + Send + Sync;

/// One-request-per-connection HTTP/1.1 server; stops on drop.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start(route: impl Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let route: Arc<Route> = Arc::new(route);
        let thread = {
            let requests = requests.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        serve(stream, &route, &requests);
                    }
                }
            })
        };
        Self {
            base,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.base.trim_start_matches("http://"));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(mut stream: TcpStream, route: &Arc<Route>, requests: &Mutex<Vec<Request>>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => raw.extend_from_slice(&buffer[..read]),
        }
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    let mut lines = text.split("\r\n");
    let path = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or_default()
        .to_string();
    let headers = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_string()))
        .collect();
    requests.lock().unwrap().push(Request {
        path: path.clone(),
        headers,
    });
    let (status, body) = route(&path);
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let head = if status == 204 {
        format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n\r\n")
    } else {
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
    };
    let _ = stream.write_all(head.as_bytes());
    if status != 204 {
        let _ = stream.write_all(&body);
    }
    let _ = stream.flush();
}

// ---------------------------------------------------------------------------
// Signing, as `tauri signer sign`: base64 of the key box and of the `.sig`.

struct TestKey {
    pair: minisign::KeyPair,
}

impl TestKey {
    fn new() -> Self {
        Self {
            pair: minisign::KeyPair::generate_unencrypted_keypair().expect("keypair"),
        }
    }

    fn pubkey(&self) -> String {
        let text = self.pair.pk.to_box().unwrap().to_string();
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    fn sign(&self, data: &[u8]) -> String {
        let signature = minisign::sign(
            Some(&self.pair.pk),
            &self.pair.sk,
            std::io::Cursor::new(data),
            Some("timestamp:0\tfile:accshift-m5test.exe"),
            Some("signature from tauri secret key"),
        )
        .expect("sign");
        base64::engine::general_purpose::STANDARD.encode(signature.to_string())
    }
}

/// An NSIS setup as `infer` sees it: `MZ` and anything.
fn fake_setup() -> Vec<u8> {
    let mut bytes = b"MZ".to_vec();
    bytes.extend((0..200_000u32).map(|i| (i % 251) as u8));
    bytes
}

fn os_arch() -> (String, String) {
    (
        updater_os().unwrap().to_string(),
        updater_arch().unwrap().to_string(),
    )
}

fn config(
    server: &Server,
    pubkey: &str,
    current: &str,
    bundle: Option<BundleType>,
) -> UpdaterConfig {
    UpdaterConfig {
        pubkey: pubkey.to_string(),
        endpoints: vec![Url::parse(&server.url("/latest.json")).unwrap()],
        current_version: Version::parse(current).unwrap(),
        app_name: "accshift-m5test".into(),
        timeout: Some(Duration::from_secs(20)),
        relaunch_args: vec!["--flag".into(), "some space".into()],
        bundle_type: bundle,
        executable_path: None,
    }
}

/// Serves `manifest` at `/latest.json` and `artifact` at `/artifact`.
fn release_server(
    manifest: impl Fn(&str) -> Value + Send + Sync + 'static,
    artifact: Vec<u8>,
) -> Server {
    Server::start(move |path| {
        if path.starts_with("/latest.json") {
            (200, manifest(path).to_string().into_bytes())
        } else if path.starts_with("/artifact") {
            (200, artifact.clone())
        } else {
            (404, Vec::new())
        }
    })
}

fn static_manifest(version: &str, base: &str, platforms: &[(&str, &str)]) -> Value {
    let platforms: serde_json::Map<String, Value> = platforms
        .iter()
        .map(|(key, signature)| {
            (
                key.to_string(),
                json!({"url": format!("{base}/artifact/{key}"), "signature": signature}),
            )
        })
        .collect();
    json!({
        "version": version,
        "notes": "Bug fixes",
        "pub_date": "2026-10-01T12:00:00Z",
        "platforms": platforms,
    })
}

/// A server whose base URL is known before the manifest is built.
fn server_with(build: impl Fn(&str) -> Value + Send + Sync + 'static, artifact: Vec<u8>) -> Server {
    let base = Arc::new(Mutex::new(String::new()));
    let server = {
        let base = base.clone();
        release_server(move |_| build(&base.lock().unwrap()), artifact)
    };
    *base.lock().unwrap() = server.base.clone();
    server
}

fn check(config: UpdaterConfig) -> Result<Option<Update>, UpdaterError> {
    Updater::new(config).expect("updater builds").check()
}

// ---------------------------------------------------------------------------
// Check and download

#[test]
fn a_good_signature_is_accepted() {
    let key = TestKey::new();
    let artifact = fake_setup();
    let signature = key.sign(&artifact);
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let server = server_with(
        move |base| static_manifest("v1.2.0", base, &[(platform.as_str(), signature.as_str())]),
        artifact.clone(),
    );

    let update = check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .expect("1.2.0 is newer than 1.0.5");
    assert_eq!(update.version, "1.2.0");
    assert_eq!(update.current_version, "1.0.5");
    assert_eq!(update.body.as_deref(), Some("Bug fixes"));
    assert_eq!(
        update.date.map(|date| date.unix_timestamp()),
        Some(1_790_856_000)
    );
    assert_eq!(update.target, os);
    assert_eq!(update.raw_json["version"], "v1.2.0");

    assert_eq!(update.download().unwrap(), artifact);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].headers["user-agent"], UPDATER_USER_AGENT);
    assert_eq!(requests[0].headers["accept"], "application/json");
    assert_eq!(requests[1].headers["accept"], "application/octet-stream");
    assert_eq!(requests[1].path, format!("/artifact/{os}-{arch}"));
}

#[test]
fn a_bad_signature_is_refused() {
    let key = TestKey::new();
    let artifact = fake_setup();
    let signature = key.sign(b"some other file");
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let server = server_with(
        move |base| static_manifest("1.2.0", base, &[(platform.as_str(), signature.as_str())]),
        artifact,
    );
    let update = check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .unwrap();
    let error = update.download().unwrap_err();
    assert!(matches!(error, UpdaterError::Minisign(_)), "{error:?}");
}

#[test]
fn a_signature_from_another_key_is_refused() {
    let signer = TestKey::new();
    let trusted = TestKey::new();
    let artifact = fake_setup();
    let signature = signer.sign(&artifact);
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let server = server_with(
        move |base| static_manifest("1.2.0", base, &[(platform.as_str(), signature.as_str())]),
        artifact,
    );
    let update = check(config(&server, &trusted.pubkey(), "1.0.5", None))
        .unwrap()
        .unwrap();
    let error = update.download().unwrap_err();
    assert!(matches!(error, UpdaterError::Minisign(_)), "{error:?}");
}

#[test]
fn a_missing_or_undecodable_signature_is_refused() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");

    // Static shape without `signature`: the manifest does not parse.
    let server = server_with(
        {
            let platform = platform.clone();
            move |base| {
                json!({
                    "version": "1.2.0",
                    "platforms": { platform.as_str(): { "url": format!("{base}/artifact") } }
                })
            }
        },
        fake_setup(),
    );
    let error = check(config(&server, &key.pubkey(), "1.0.5", None)).unwrap_err();
    assert!(
        matches!(&error, UpdaterError::Serialization(text) if text.contains("missing field `signature`")),
        "{error:?}"
    );

    // Dynamic shape without `signature`.
    let server = server_with(
        |base| json!({"version": "1.2.0", "url": format!("{base}/artifact")}),
        fake_setup(),
    );
    let error = check(config(&server, &key.pubkey(), "1.0.5", None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the `signature` field was not set on the updater response"
    );

    // An empty signature string: refused at download.
    let server = server_with(
        move |base| static_manifest("1.2.0", base, &[(platform.as_str(), "")]),
        fake_setup(),
    );
    let update = check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .unwrap();
    let error = update.download().unwrap_err();
    assert!(matches!(error, UpdaterError::Minisign(_)), "{error:?}");

    // Not base64 at all.
    let error = verify_signature(b"data", "%%%", &key.pubkey()).unwrap_err();
    assert!(matches!(error, UpdaterError::Base64(_)), "{error:?}");
}

#[test]
fn an_older_or_equal_version_is_ignored() {
    let key = TestKey::new();
    let artifact = fake_setup();
    let signature = key.sign(&artifact);
    let (os, arch) = os_arch();
    for (remote, current) in [("1.0.5", "1.0.5"), ("1.0.4", "1.0.5"), ("0.9.0", "1.0.5")] {
        let platform = format!("{os}-{arch}");
        let signature = signature.clone();
        let server = server_with(
            move |base| static_manifest(remote, base, &[(platform.as_str(), signature.as_str())]),
            artifact.clone(),
        );
        assert!(
            check(config(&server, &key.pubkey(), current, None))
                .unwrap()
                .is_none(),
            "{remote} against {current}"
        );
    }
}

#[test]
fn a_prerelease_and_a_build_suffix_compare_as_semver() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let signature = key.sign(b"x");
    let server = server_with(
        move |base| {
            static_manifest(
                "1.1.0-beta.1",
                base,
                &[(platform.as_str(), signature.as_str())],
            )
        },
        Vec::new(),
    );
    assert!(check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .is_some());
    assert!(check(config(&server, &key.pubkey(), "1.1.0", None))
        .unwrap()
        .is_none());
}

#[test]
fn the_installer_key_wins_over_the_plain_platform_key() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let with_installer = format!("{os}-{arch}-nsis");
    let plain = format!("{os}-{arch}");
    let server = server_with(
        {
            let (with_installer, plain) = (with_installer.clone(), plain.clone());
            move |base| {
                static_manifest(
                    "1.2.0",
                    base,
                    &[(with_installer.as_str(), "c2ln"), (plain.as_str(), "c2ln")],
                )
            }
        },
        Vec::new(),
    );
    let update = check(config(
        &server,
        &key.pubkey(),
        "1.0.5",
        Some(BundleType::Nsis),
    ))
    .unwrap()
    .unwrap();
    assert_eq!(
        update.download_url.path(),
        format!("/artifact/{with_installer}")
    );

    // An unpatched binary (no bundle type) asks for the plain key.
    let update = check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .unwrap();
    assert_eq!(update.download_url.path(), format!("/artifact/{plain}"));

    // No MSI is built: an MSI marker takes the NSIS setup.
    let update = check(config(
        &server,
        &key.pubkey(),
        "1.0.5",
        Some(BundleType::Msi),
    ))
    .unwrap()
    .unwrap();
    assert_eq!(
        update.download_url.path(),
        format!("/artifact/{with_installer}")
    );
}

#[test]
fn every_platform_key_of_the_release_matrix_resolves() {
    // The keys `tauri-action` writes into accshift's latest.json.
    let keys = [
        "windows-x86_64",
        "windows-x86_64-nsis",
        "windows-x86_64-msi",
        "windows-aarch64-nsis",
        "darwin-aarch64",
        "darwin-aarch64-app",
        "darwin-x86_64",
        "darwin-x86_64-app",
        "linux-x86_64",
        "linux-x86_64-appimage",
        "linux-x86_64-deb",
        "linux-x86_64-rpm",
    ];
    let manifest = static_manifest(
        "1.2.0",
        "https://example.invalid",
        &keys.iter().map(|key| (*key, "c2ln")).collect::<Vec<_>>(),
    );
    let release = parse_manifest(manifest).unwrap();
    for (os, arch, installer, expected) in [
        (
            "windows",
            "x86_64",
            Some(Installer::Nsis),
            "windows-x86_64-nsis",
        ),
        ("windows", "x86_64", None, "windows-x86_64"),
        (
            "windows",
            "aarch64",
            Some(Installer::Nsis),
            "windows-aarch64-nsis",
        ),
        (
            "darwin",
            "aarch64",
            Some(Installer::App),
            "darwin-aarch64-app",
        ),
        ("darwin", "x86_64", None, "darwin-x86_64"),
        (
            "linux",
            "x86_64",
            Some(Installer::AppImage),
            "linux-x86_64-appimage",
        ),
        ("linux", "x86_64", Some(Installer::Deb), "linux-x86_64-deb"),
        ("linux", "x86_64", Some(Installer::Rpm), "linux-x86_64-rpm"),
    ] {
        let targets = fallback_targets(os, arch, installer);
        let found = targets
            .iter()
            .find(|target| release.download_url(target).is_ok())
            .unwrap();
        assert_eq!(found, expected);
        assert_eq!(
            release.download_url(found).unwrap().as_str(),
            format!("https://example.invalid/artifact/{expected}")
        );
    }
    assert_eq!(
        fallback_targets("windows", "x86_64", Some(Installer::Nsis)),
        ["windows-x86_64-nsis", "windows-x86_64"]
    );
    assert_eq!(
        fallback_targets("linux", "riscv64", None),
        ["linux-riscv64"]
    );
    // A package install never falls back to the AppImage of the plain key.
    assert_eq!(
        fallback_targets("linux", "x86_64", Some(Installer::Deb)),
        ["linux-x86_64-deb"]
    );
    assert_eq!(
        fallback_targets("linux", "x86_64", Some(Installer::Rpm)),
        ["linux-x86_64-rpm"]
    );
}

#[test]
fn a_manifest_without_this_platform_fails_even_when_nothing_is_newer() {
    let key = TestKey::new();
    let server = server_with(
        |base| static_manifest("1.0.0", base, &[("plan9-mips", "c2ln")]),
        Vec::new(),
    );
    let (os, arch) = os_arch();
    let error = check(config(
        &server,
        &key.pubkey(),
        "1.0.5",
        Some(BundleType::Nsis),
    ))
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "None of the fallback platforms `[\"{os}-{arch}-nsis\", \"{os}-{arch}\"]` were found in the response `platforms` object"
        )
    );
}

/// The plain `{os}-{arch}` key is the AppImage on Linux: a deb or rpm
/// install refuses it after the whole download, so the check reports the
/// missing package key instead of offering it.
#[test]
fn a_package_install_without_its_own_key_finds_no_update() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let plain = format!("{os}-{arch}");
    let server = server_with(
        move |base| static_manifest("1.2.0", base, &[(plain.as_str(), "c2ln")]),
        Vec::new(),
    );
    for (bundle, name) in [(BundleType::Deb, "deb"), (BundleType::Rpm, "rpm")] {
        let error = check(config(&server, &key.pubkey(), "1.0.5", Some(bundle))).unwrap_err();
        assert!(
            matches!(&error, UpdaterError::TargetsNotFound(targets) if *targets == [format!("{os}-{arch}-{name}")]),
            "{error:?}"
        );
    }
    assert!(check(config(
        &server,
        &key.pubkey(),
        "1.0.5",
        Some(BundleType::AppImage)
    ))
    .is_ok());
}

#[test]
fn the_dynamic_shape_and_the_name_alias_parse() {
    let release = parse_manifest(json!({
        "name": "v2.0.0",
        "url": "https://example.invalid/setup.exe",
        "signature": "c2ln",
    }))
    .unwrap();
    assert_eq!(release.version, Version::new(2, 0, 0));
    assert!(matches!(release.data, RemoteReleaseInner::Dynamic(_)));
    assert_eq!(
        release.download_url("anything").unwrap().as_str(),
        "https://example.invalid/setup.exe"
    );

    let error = parse_manifest(json!({"version": "1.0.0", "signature": "c2ln"})).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the `url` field was not set on the updater response"
    );
    let error = parse_manifest(json!({"version": "1.0.0", "pub_date": "yesterday", "url": "https://a.invalid", "signature": "c2ln"})).unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("invalid value for `pub_date`: "),
        "{error}"
    );
    let error =
        parse_manifest(json!({"version": "one", "url": "https://a.invalid", "signature": "c2ln"}))
            .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unexpected character 'o' while parsing major version number"),
        "{error}"
    );
    let error = parse_manifest(json!({"url": "https://a.invalid"})).unwrap_err();
    assert!(
        error.to_string().contains("missing field `version`"),
        "{error}"
    );
}

#[test]
fn a_204_means_no_update() {
    let server = Server::start(|_| (204, Vec::new()));
    let key = TestKey::new();
    assert!(check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .is_none());
}

#[test]
fn a_failing_endpoint_falls_through_to_the_next_one() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let good = server_with(
        move |base| static_manifest("1.2.0", base, &[(platform.as_str(), "c2ln")]),
        Vec::new(),
    );
    let broken = Server::start(|_| (500, b"oops".to_vec()));
    let mut both = config(&good, &key.pubkey(), "1.0.5", None);
    both.endpoints = vec![
        Url::parse(&broken.url("/latest.json")).unwrap(),
        Url::parse(&good.url("/latest.json")).unwrap(),
    ];
    assert!(check(both).unwrap().is_some());
    assert_eq!(broken.requests().len(), 1);

    // Only failing statuses: the last status is the error, not a bad manifest.
    let missing = Server::start(|_| (404, Vec::new()));
    let error = check(config(&missing, &key.pubkey(), "1.0.5", None)).unwrap_err();
    assert!(error.to_string().contains("404"), "{error}");
    assert_eq!(
        classify_update_check_error(Some(&error.to_string())),
        UpdateErrorCode::CheckFailed
    );
}

/// A release host that answers 5xx, 403 or 429 is down or rate limiting:
/// the check failed, the manifest is not invalid, and the log keeps the
/// status.
#[test]
fn a_server_error_status_is_a_failed_check_with_its_status() {
    let key = TestKey::new();
    for status in [500u16, 403, 429] {
        let server = Server::start(move |_| (status, b"busy".to_vec()));
        let error = check(config(&server, &key.pubkey(), "1.0.5", None)).unwrap_err();
        let text = error.to_string();
        assert!(text.contains(&status.to_string()), "{status}: {text}");
        assert_eq!(
            classify_update_check_error(Some(&text)),
            UpdateErrorCode::CheckFailed,
            "{status}: {text}"
        );
    }
}

/// A 200 whose body is not JSON, or JSON without a version, is a broken
/// manifest.
#[test]
fn a_success_with_a_broken_body_is_an_invalid_manifest() {
    let key = TestKey::new();
    for body in [&b"<html>rate limited</html>"[..], &br#"{"notes":"x"}"#[..]] {
        let server = Server::start(move |_| (200, body.to_vec()));
        let error = check(config(&server, &key.pubkey(), "1.0.5", None)).unwrap_err();
        assert_eq!(
            classify_update_check_error(Some(&error.to_string())),
            UpdateErrorCode::ManifestInvalid,
            "{error}"
        );
    }
}

#[test]
fn an_unreachable_endpoint_is_a_request_error() {
    // Keep the listener bound for the whole test so no parallel test can claim
    // the port; dropping every accepted socket immediately produces a
    // deterministic transport error without waiting on OS SYN retries.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let dropper = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            drop(stream);
        }
    });

    let key = TestKey::new();
    let unreachable = UpdaterConfig {
        pubkey: key.pubkey(),
        endpoints: vec![Url::parse(&format!("http://{addr}/latest.json")).unwrap()],
        current_version: Version::parse("1.0.5").unwrap(),
        app_name: "accshift-m5test".into(),
        timeout: Some(Duration::from_secs(20)),
        relaunch_args: Vec::new(),
        bundle_type: None,
        executable_path: None,
    };
    let error = check(unreachable).unwrap_err();

    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(addr);
    let _ = dropper.join();

    assert!(
        matches!(&error, UpdaterError::Reqwest(text) if text.contains("error sending request")),
        "{error:?}"
    );
}

#[test]
fn a_failed_download_reports_its_status() {
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let base = Arc::new(Mutex::new(String::new()));
    let server = {
        let base = base.clone();
        Server::start(move |path| {
            if path.starts_with("/latest.json") {
                let manifest = static_manifest(
                    "1.2.0",
                    &base.lock().unwrap(),
                    &[(platform.as_str(), "c2ln")],
                );
                (200, manifest.to_string().into_bytes())
            } else {
                (500, Vec::new())
            }
        })
    };
    *base.lock().unwrap() = server.base.clone();
    let update = check(config(&server, &key.pubkey(), "1.0.5", None))
        .unwrap()
        .unwrap();
    let error = update.download().unwrap_err();
    assert_eq!(
        error.to_string(),
        "`Download request failed with status: 500 Internal Server Error`"
    );
}

/// A server that reads each request, writes `head` (nothing when empty)
/// and then holds the connection open without another byte, until dropped.
struct Stall {
    base: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stall {
    fn start(head: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut held = Vec::new();
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(mut stream) = stream {
                        let mut buffer = [0u8; 4096];
                        let _ = stream.read(&mut buffer);
                        let _ = stream.write_all(head);
                        let _ = stream.flush();
                        held.push(stream);
                    }
                }
            })
        };
        Self {
            base,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Stall {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.base.trim_start_matches("http://"));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The config timeout of the stall tests, and how long a test waits for
/// the call to give up before it calls it hung.
const STALL_TIMEOUT: Duration = Duration::from_secs(1);
const HUNG: Duration = Duration::from_secs(15);

/// Runs `call` on a thread; `None` when it is still running after [`HUNG`].
fn within<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(call());
    });
    rx.recv_timeout(HUNG).ok()
}

#[test]
fn a_check_against_a_server_that_never_answers_times_out() {
    let stall = Stall::start(b"");
    let key = TestKey::new();
    let server = Server::start(|_| (404, Vec::new()));
    let mut stalled = config(&server, &key.pubkey(), "1.0.5", None);
    stalled.endpoints = vec![Url::parse(&format!("{}/latest.json", stall.base)).unwrap()];
    stalled.timeout = Some(STALL_TIMEOUT);
    let started = std::time::Instant::now();
    let result = within(move || check(stalled).map(|update| update.is_some()));
    let error = result.expect("the check gave up").unwrap_err();
    assert!(matches!(error, UpdaterError::Reqwest(_)), "{error:?}");
    assert!(
        started.elapsed() >= STALL_TIMEOUT,
        "{:?}",
        started.elapsed()
    );
}

/// The download takes the config timeout: a stalled `/artifact`, before
/// its headers or in the middle of its body, fails instead of hanging.
#[test]
fn a_download_from_a_server_that_stalls_times_out() {
    let heads: [&'static [u8]; 2] = [
        b"",
        b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\nMZ",
    ];
    for head in heads {
        let stall = Stall::start(head);
        let key = TestKey::new();
        let (os, arch) = os_arch();
        let platform = format!("{os}-{arch}");
        let stall_base = stall.base.clone();
        let server = Server::start(move |path| {
            let manifest = static_manifest("1.2.0", &stall_base, &[(platform.as_str(), "c2ln")]);
            if path.starts_with("/latest.json") {
                (200, manifest.to_string().into_bytes())
            } else {
                (404, Vec::new())
            }
        });
        let mut quick = config(&server, &key.pubkey(), "1.0.5", None);
        quick.timeout = Some(STALL_TIMEOUT);
        let update = check(quick).unwrap().expect("1.2.0 is newer");
        assert_eq!(update.install.timeout, Some(STALL_TIMEOUT));
        let started = std::time::Instant::now();
        let result = within(move || update.download().map(|bytes| bytes.len()));
        let error = result.expect("the download gave up").unwrap_err();
        assert!(matches!(error, UpdaterError::Reqwest(_)), "{error:?}");
        assert!(
            started.elapsed() >= STALL_TIMEOUT,
            "{:?}",
            started.elapsed()
        );
    }
}

#[test]
fn the_config_is_validated_and_matches_tauri_conf() {
    let accshift = UpdaterConfig::accshift();
    assert_eq!(
        accshift.endpoints[0].as_str(),
        "https://github.com/klNuno/accshift/releases/latest/download/latest.json"
    );
    assert_eq!(accshift.pubkey, PUBKEY);
    assert_eq!(accshift.timeout, Some(UPDATER_TIMEOUT));
    // The shipped key decodes: a wrong signature fails on the signature, not the key.
    let key = TestKey::new();
    let error = verify_signature(b"data", &key.sign(b"data"), PUBKEY).unwrap_err();
    assert!(matches!(error, UpdaterError::Minisign(_)), "{error:?}");

    let mut empty = accshift.clone();
    empty.endpoints.clear();
    assert!(matches!(
        Updater::new(empty).err(),
        Some(UpdaterError::EmptyEndpoints)
    ));
}

#[test]
fn the_bundle_marker_maps_to_the_installer() {
    for (marker, bundle, installer) in [
        (
            "__TAURI_BUNDLE_TYPE_VAR_NSS",
            BundleType::Nsis,
            Installer::Nsis,
        ),
        (
            "__TAURI_BUNDLE_TYPE_VAR_MSI",
            BundleType::Msi,
            Installer::Nsis,
        ),
        (
            "__TAURI_BUNDLE_TYPE_VAR_DEB",
            BundleType::Deb,
            Installer::Deb,
        ),
        (
            "__TAURI_BUNDLE_TYPE_VAR_RPM",
            BundleType::Rpm,
            Installer::Rpm,
        ),
        (
            "__TAURI_BUNDLE_TYPE_VAR_APP",
            BundleType::AppImage,
            Installer::AppImage,
        ),
    ] {
        assert_eq!(bundle_type_from_marker(marker), Some(bundle));
        assert_eq!(installer_for_bundle_type(Some(bundle)), Some(installer));
    }
    let unpatched = bundle_type_from_marker("__TAURI_BUNDLE_TYPE_VAR_UNK");
    assert_eq!(
        unpatched,
        cfg!(target_os = "macos").then_some(BundleType::App)
    );
    // A test binary is never patched by the bundler.
    assert_eq!(bundle_type(), unpatched);
}

// ---------------------------------------------------------------------------
// Install

#[derive(Default)]
struct RecordingHost {
    calls: Mutex<Vec<String>>,
    launched: Mutex<Option<(OsString, OsString, bool)>>,
}

impl InstallerHost for RecordingHost {
    fn before_exit(&self) {
        self.calls.lock().unwrap().push("before_exit".into());
    }

    fn shell_execute(&self, file: &OsStr, parameters: &OsStr) -> std::io::Result<()> {
        self.calls.lock().unwrap().push("shell_execute".into());
        let exists = std::path::Path::new(file).exists();
        *self.launched.lock().unwrap() = Some((file.to_owned(), parameters.to_owned(), exists));
        Ok(())
    }

    fn exit(&self, code: i32) {
        self.calls.lock().unwrap().push(format!("exit({code})"));
    }
}

fn offline_update(version: &str, relaunch_args: &[&str]) -> Update {
    let server = Server::start(|_| (404, Vec::new()));
    let key = TestKey::new();
    let mut config = config(&server, &key.pubkey(), "1.0.5", Some(BundleType::Nsis));
    config.relaunch_args = relaunch_args.iter().map(OsString::from).collect();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let release = parse_manifest(static_manifest(
        version,
        "https://example.invalid",
        &[(platform.as_str(), "c2ln")],
    ))
    .unwrap();
    let updater = Updater::new(config.clone()).unwrap();
    let (url, signature) = updater.get_urls(&release, None).unwrap();
    Update {
        body: None,
        current_version: "1.0.5".into(),
        version: version.into(),
        date: None,
        target: os,
        download_url: url.clone(),
        signature: signature.clone(),
        raw_json: Value::Null,
        install: accshift_app::lifecycle::updater::InstallContext {
            app_name: config.app_name,
            relaunch_args: config.relaunch_args,
            bundle_type: config.bundle_type,
            executable_path: None,
            pubkey: config.pubkey,
            timeout: config.timeout,
        },
    }
}

#[cfg(windows)]
#[test]
fn the_windows_install_launches_the_nsis_setup_then_exits() {
    let update = offline_update("1.2.0", &["--flag", "some space", "/start"]);
    let host = RecordingHost::default();
    update.install(&fake_setup(), &host).unwrap();
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["before_exit", "shell_execute", "exit(0)"]
    );
    let (file, parameters, existed) = host.launched.lock().unwrap().take().unwrap();
    let file = std::path::PathBuf::from(file);
    assert!(existed, "the setup is on disk when it is launched");
    assert_eq!(
        file.file_name().unwrap(),
        "accshift-m5test-1.2.0-installer.exe"
    );
    let folder = file.parent().unwrap().to_path_buf();
    assert!(folder
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("accshift-m5test-1.2.0-updater-"));
    assert_eq!(
        parameters,
        "/P /UPDATE /R /ARGS --flag \"some space\" \"/start\""
    );
    // The kept folder (upstream keeps it for the setup); removed here.
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_zipped_setup_is_refused_as_without_the_plugins_zip_feature() {
    let update = offline_update("1.3.0", &[]);
    let error = update.extract(b"PK\x03\x04\x14\x00\x00\x00").unwrap_err();
    assert_eq!(error.to_string(), "invalid updater binary format");
}

#[test]
fn an_unknown_payload_is_refused_before_anything_runs() {
    let update = offline_update("1.2.0", &[]);
    let host = RecordingHost::default();
    let error = update.extract(b"not an installer").unwrap_err();
    assert_eq!(error.to_string(), "invalid updater binary format");
    if cfg!(windows) {
        assert!(update.install(b"not an installer", &host).is_err());
        assert!(host.calls.lock().unwrap().is_empty());
    }
}

/// The `installMode: "passive"` NSIS command line. The relaunch arguments
/// come from [`process::relaunch_args`]: a launch from the tray or from a
/// deep link must not come back hidden or replay its link after the update.
#[test]
fn the_installer_command_line_relaunches_without_launch_only_arguments() {
    let update = offline_update("1.2.0", &["--flag", "some space"]);
    assert_eq!(
        update.updater_parameters(),
        "/P /UPDATE /R /ARGS --flag \"some space\""
    );

    let launch: Vec<OsString> = [
        "accshift.exe",
        "--tray",
        "accshift://switch/steam/x",
        "--flag",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let relaunch = process::relaunch_args(&launch);
    let relaunch: Vec<&str> = relaunch.iter().map(|arg| arg.to_str().unwrap()).collect();
    let update = offline_update("1.2.0", &relaunch);
    assert_eq!(update.updater_parameters(), "/P /UPDATE /R /ARGS --flag");
}

/// Hidden in the tray the setup is silent and the app comes back in the
/// tray; on quit it is silent and starts nothing.
#[test]
fn the_unattended_installer_command_lines_are_silent() {
    let update = offline_update("1.2.0", &["--flag"]);
    assert_eq!(
        update.updater_parameters_for(ApplyMode::Hidden),
        "/S /UPDATE /R /ARGS --flag --tray"
    );
    assert_eq!(
        update.updater_parameters_for(ApplyMode::OnQuit),
        "/S /UPDATE"
    );
    assert!(!ApplyMode::Restart.unattended());
    assert!(ApplyMode::Hidden.unattended());
    assert!(ApplyMode::OnQuit.unattended());
}

/// A deb or an rpm asks for a password: never installed with nobody there.
#[test]
fn only_packages_need_someone_to_install() {
    assert!(!installs_unattended(Some(BundleType::Deb)));
    assert!(!installs_unattended(Some(BundleType::Rpm)));
    for bundle in [
        Some(BundleType::AppImage),
        Some(BundleType::Nsis),
        Some(BundleType::App),
        None,
    ] {
        assert!(installs_unattended(bundle), "{bundle:?}");
    }
}

/// On quit Windows starts the silent setup and leaves the exit to the app,
/// already closing. The marker stays for the next launch to report on.
#[cfg(windows)]
#[test]
fn the_install_on_quit_starts_the_silent_setup_without_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("update-install.json");
    let update = offline_update("1.2.0", &["--flag"]);
    let host = RecordingHost::default();
    install_on_quit(&update, &fake_setup(), &host, Some(&marker)).unwrap();
    assert_eq!(*host.calls.lock().unwrap(), ["shell_execute"]);
    let (file, parameters, _) = host.launched.lock().unwrap().take().unwrap();
    assert_eq!(parameters, "/S /UPDATE");
    assert!(marker.exists());
    let setup = std::path::PathBuf::from(file);
    std::fs::remove_dir_all(setup.parent().unwrap()).unwrap();
}

/// A failed install on quit keeps its marker: this process is past its
/// telemetry, the next launch reports the failure.
#[test]
fn a_failed_install_on_quit_is_left_for_the_next_launch_to_report() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("update-install.json");
    let update = offline_update("1.2.0", &[]);
    let host = RecordingHost::default();
    assert!(install_on_quit(&update, b"not a setup", &host, Some(&marker)).is_err());
    assert!(marker.exists());
}

/// updater.rs `it_escapes_correctly_for_nsis`.
#[test]
fn nsis_arguments_escape_as_the_plugin_tests() {
    let cases = [
        "something",
        "--flag",
        "--empty=",
        "--arg=value",
        "some space",
        "--arg value",
        "--arg=unwrapped space",
        "--arg=\"wrapped\"",
        "--arg=\"wrapped space\"",
        "--arg=midword\"wrapped space\"",
        "",
    ];
    let cases_escaped = [
        "something",
        "--flag",
        "--empty=",
        "--arg=value",
        "\"some space\"",
        "\"--arg value\"",
        "\"--arg=unwrapped space\"",
        "--arg=\\\"wrapped\\\"",
        "\"--arg=\\\"wrapped space\\\"\"",
        "\"--arg=midword\\\"wrapped space\\\"\"",
        "\"\"",
    ];
    for (orig, escaped) in cases.iter().zip(cases_escaped) {
        assert_eq!(escape_nsis_current_exe_arg(OsStr::new(orig)), escaped);
    }
    // A trailing backslash inside quotes is doubled, `/` forces quotes.
    assert_eq!(escape_nsis_current_exe_arg("C:\\a b\\"), "\"C:\\a b\\\\\"");
    assert_eq!(escape_nsis_current_exe_arg("/S"), "\"/S\"");
}

// ---------------------------------------------------------------------------
// run_command: the update flow on the real updater

struct ApplyRecorder {
    inner: RecordingHost,
    flush: Result<(), String>,
    relaunch: Result<(), String>,
    marker: Option<std::path::PathBuf>,
}

impl InstallerHost for ApplyRecorder {
    fn before_exit(&self) {
        self.inner.before_exit();
    }

    fn shell_execute(&self, file: &OsStr, parameters: &OsStr) -> std::io::Result<()> {
        self.inner.shell_execute(file, parameters)
    }

    fn exit(&self, code: i32) {
        self.inner.exit(code);
    }
}

impl ApplyHost for ApplyRecorder {
    fn before_relaunch(&self) -> Result<(), String> {
        self.inner
            .calls
            .lock()
            .unwrap()
            .push("before_relaunch".into());
        self.flush.clone()
    }

    fn relaunch(&self, hidden: bool) -> Result<(), String> {
        let call = if hidden {
            "relaunch hidden"
        } else {
            "relaunch"
        };
        self.inner.calls.lock().unwrap().push(call.into());
        self.relaunch.clone()
    }

    fn install_marker(&self) -> Option<std::path::PathBuf> {
        self.marker.clone()
    }
}

#[test]
fn run_command_drives_the_real_updater_and_the_host() {
    let key = TestKey::new();
    let artifact = fake_setup();
    let signature = key.sign(&artifact);
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let server = server_with(
        move |base| static_manifest("1.2.0", base, &[(platform.as_str(), signature.as_str())]),
        artifact.clone(),
    );
    let updater = Updater::new(config(&server, &key.pubkey(), "1.0.5", None)).unwrap();
    let host = ApplyRecorder {
        inner: RecordingHost::default(),
        flush: Err("settings flush failed".into()),
        relaunch: Err("spawn failed".into()),
        marker: None,
    };

    let Some(CommandResult::Checked(checked)) = run_command(&updater, UpdateCommand::Check, &host)
    else {
        panic!("check result");
    };
    let update = (*checked).unwrap().unwrap();
    assert_eq!(update.version, "1.2.0");

    let Some(CommandResult::Downloaded(bytes)) =
        run_command(&updater, UpdateCommand::Download(update.clone()), &host)
    else {
        panic!("download result");
    };
    assert_eq!(bytes.unwrap(), artifact);

    // A failed flush stops before the installer.
    let Some(CommandResult::Installed(installed)) = run_command(
        &updater,
        UpdateCommand::Install {
            update,
            bytes: artifact,
            mode: ApplyMode::Restart,
        },
        &host,
    ) else {
        panic!("install result");
    };
    assert_eq!(installed, Err("settings flush failed".to_string()));
    assert_eq!(*host.inner.calls.lock().unwrap(), ["before_relaunch"]);

    let Some(CommandResult::RelaunchFailed(error)) =
        run_command(&updater, UpdateCommand::Relaunch { hidden: false }, &host)
    else {
        panic!("relaunch result");
    };
    assert_eq!(error, "spawn failed");
    let _ = run_command(&updater, UpdateCommand::Relaunch { hidden: true }, &host);
    assert_eq!(
        *host.inner.calls.lock().unwrap(),
        ["before_relaunch", "relaunch", "relaunch hidden"]
    );
}

fn install(host: &ApplyRecorder, bytes: Vec<u8>) -> Result<(), String> {
    let server = Server::start(|_| (404, Vec::new()));
    let updater = Updater::new(config(&server, &TestKey::new().pubkey(), "1.0.5", None)).unwrap();
    let update = offline_update("1.2.0", &[]);
    let Some(CommandResult::Installed(installed)) = run_command(
        &updater,
        UpdateCommand::Install {
            update,
            bytes,
            mode: ApplyMode::Restart,
        },
        host,
    ) else {
        panic!("install result");
    };
    installed
}

/// The install leaves a marker (from, target) for the next launch to
/// report on; an install that fails here is reported at once, so it leaves
/// none.
#[test]
fn an_install_leaves_a_marker_for_the_next_launch() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("update-install.json");
    let host = |flush: Result<(), String>| ApplyRecorder {
        inner: RecordingHost::default(),
        flush,
        relaunch: Ok(()),
        marker: Some(marker.clone()),
    };

    assert!(install(&host(Err("flush failed".into())), fake_setup()).is_err());
    assert!(!marker.exists(), "a failed flush left a marker");
    assert!(install(&host(Ok(())), b"not a setup".to_vec()).is_err());
    assert!(!marker.exists(), "a failed install left a marker");

    #[cfg(windows)]
    {
        let host = host(Ok(()));
        install(&host, fake_setup()).unwrap();
        let text = std::fs::read_to_string(&marker).unwrap();
        let written: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(written, json!({"from": "1.0.5", "target": "1.2.0"}));
        let launched = host.inner.launched.lock().unwrap().take().unwrap();
        let setup = std::path::PathBuf::from(launched.0);
        std::fs::remove_dir_all(setup.parent().unwrap()).unwrap();
    }
}

/// Each Windows update leaves its setup in a kept temp folder (the setup
/// runs after the app exits). The next launches delete those of this app
/// once they are an hour old, and nothing else.
#[test]
fn old_setup_folders_of_this_app_are_deleted_and_nothing_else() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let setups = [
        "accshift-m5test-1.2.0-updater-abc123",
        "accshift-m5test-1.3.0-beta.1-updater-Zx9aQw",
    ];
    for name in setups {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("accshift-m5test-1.2.0-installer.exe"), b"MZ").unwrap();
    }
    let kept_dirs = [
        "accshift-m5test-notes",
        "other-1.2.0-updater-abc123",
        "accshift-m5test-x.y-updater-abc123",
        "accshift-m5test-1.2.0-updater-ab",
        "accshift-m5test-1.2.0-updater-abc123-more",
    ];
    for name in kept_dirs {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    std::fs::write(root.join("accshift-m5test-1.4.0-updater-abc123"), b"a file").unwrap();

    let now = std::time::SystemTime::now();
    // Younger than an hour: maybe an install that runs right now.
    let young = remove_stale_setups(root, "accshift-m5test", now + Duration::from_secs(30 * 60));
    assert!(young.is_empty(), "{young:?}");
    assert!(remove_stale_setups(root, "accshift-m5test", now - Duration::from_secs(60)).is_empty());

    let mut removed =
        remove_stale_setups(root, "accshift-m5test", now + Duration::from_secs(2 * 3600));
    removed.sort();
    let expected: Vec<_> = setups.iter().map(|name| root.join(name)).collect();
    assert_eq!(removed, expected);
    for name in setups {
        assert!(!root.join(name).exists(), "{name}");
    }
    for name in kept_dirs {
        assert!(root.join(name).is_dir(), "{name}");
    }
    assert!(root.join("accshift-m5test-1.4.0-updater-abc123").is_file());
    // A missing temp folder is nothing to do.
    assert!(remove_stale_setups(&root.join("gone"), "accshift-m5test", now).is_empty());
}

/// Acceptance check against the real endpoint of tauri.conf.json: one GET of
/// `latest.json`, no download, no install. Ignored; runs only with
/// `ACCSHIFT_M5_REAL_ENDPOINT=1 cargo test --test lifecycle_updater -- --ignored real_endpoint`.
#[test]
#[ignore = "network: the real release manifest"]
fn real_endpoint_manifest_reads() {
    if std::env::var("ACCSHIFT_M5_REAL_ENDPOINT").as_deref() != Ok("1") {
        return;
    }
    let mut config = UpdaterConfig::accshift();
    config.timeout = Some(Duration::from_secs(30));
    let manifest: Value = reqwest::blocking::Client::builder()
        .user_agent(UPDATER_USER_AGENT)
        .timeout(config.timeout)
        .build()
        .unwrap()
        .get(config.endpoints[0].clone())
        .send()
        .unwrap()
        .json()
        .unwrap();
    let updater = Updater::new(config).unwrap();
    let release = parse_manifest(manifest).unwrap();
    println!("M5-REAL version={}", release.version);
    println!("M5-REAL pub_date={:?}", release.pub_date);
    if let RemoteReleaseInner::Static { platforms } = &release.data {
        let mut keys: Vec<_> = platforms.keys().collect();
        keys.sort();
        println!("M5-REAL platforms={keys:?}");
    }
    let current = Version::parse(accshift_app::lifecycle::updater::APP_VERSION).unwrap();
    println!("M5-REAL newer_than_{current}={}", release.version > current);
    match updater.get_urls(&release, Some(Installer::Nsis)) {
        Ok((url, signature)) => {
            println!("M5-REAL nsis_url={url} signature_chars={}", signature.len())
        }
        Err(error) => println!("M5-REAL nsis_error={error}"),
    }
}

/// `std::env::set_var` races every `getenv` of the other threads (the
/// update check ran it beside the UI and the job workers): the app never
/// writes its own environment. The CA store is found by the TLS verifier.
#[test]
fn the_app_never_writes_its_environment() {
    fn scan(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (index, line) in text.lines().enumerate() {
                    if line.contains("set_var(") || line.contains("remove_var(") {
                        found.push(format!("{}:{}", path.display(), index + 1));
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    scan(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(found.is_empty(), "{found:?}");
}

/// The updater timeout is an idle limit, not a total deadline: a download
/// that takes twice the timeout but never goes silent that long finishes.
#[test]
fn a_slow_download_that_keeps_sending_is_not_cut() {
    const CHUNKS: usize = 5;
    const GAP: Duration = Duration::from_millis(400);
    let body: Vec<u8> = (0..CHUNKS * 1000).map(|i| (i % 251) as u8).collect();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = body.clone();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            let _ = stream.write_all(head.as_bytes());
            for chunk in served.chunks(served.len() / CHUNKS) {
                std::thread::sleep(GAP);
                let _ = stream.write_all(chunk);
                let _ = stream.flush();
            }
        }
    });
    let key = TestKey::new();
    let (os, arch) = os_arch();
    let platform = format!("{os}-{arch}");
    let signature = key.sign(&body);
    let server = Server::start(move |path| {
        if path.starts_with("/latest.json") {
            let manifest = static_manifest("1.2.0", &base, &[(platform.as_str(), &signature)]);
            (200, manifest.to_string().into_bytes())
        } else {
            (404, Vec::new())
        }
    });
    let mut quick = config(&server, &key.pubkey(), "1.0.5", None);
    quick.timeout = Some(STALL_TIMEOUT);
    let update = check(quick).unwrap().expect("1.2.0 is newer");
    let started = std::time::Instant::now();
    let bytes = within(move || update.download())
        .expect("the download ended")
        .expect("a download that keeps sending is not cut");
    assert_eq!(bytes, body);
    assert!(started.elapsed() > STALL_TIMEOUT, "{:?}", started.elapsed());
}
