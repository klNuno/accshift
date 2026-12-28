use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug)]
struct CapturedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    reader
        .read_line(&mut request_line)
        .expect("read request line");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read header line");
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let name = name.trim().to_string();
            let value = value.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).expect("read request body");
    }

    CapturedRequest {
        method,
        target,
        headers,
        body,
    }
}

fn spawn_server<F>(max_conns: usize, handler: F) -> (SocketAddr, thread::JoinHandle<()>)
where
    F: Fn(CapturedRequest, &mut TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        for _ in 0..max_conns {
            let (mut stream, _) = listener.accept().expect("accept");
            let req = read_http_request(&mut stream);
            handler(req, &mut stream);
        }
    });
    (addr, handle)
}

#[test]
fn get_headers_multiple_set_cookie_and_status_formatting() {
    let seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let seen_bg = Arc::clone(&seen);
    let (addr, server) = spawn_server(1, move |req, stream| {
        *seen_bg.lock().unwrap() = Some(req);
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/plain\r\n",
            "Set-Cookie: a=1; Path=/\r\n",
            "Set-Cookie: .ROBLOSECURITY=tok123; HttpOnly\r\n",
            "X-Mixed-Case: hello\r\n",
            "Content-Length: 5\r\n",
            "Connection: close\r\n",
            "\r\n",
            "world"
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .user_agent("accshift-test/1.0")
        .default_header("X-Default", "yes")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let resp = client
        .get(format!("http://{addr}/check?foo=bar"))
        .header("X-Extra", "42")
        .bearer_auth("my-secret-token")
        .send()
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.status().to_string(), "200 OK");
    assert_eq!(
        StatusCode::INTERNAL_SERVER_ERROR.to_string(),
        "500 Internal Server Error"
    );
    assert_eq!(resp.headers().get("x-mixed-case"), Some("hello"));
    assert_eq!(resp.headers().get("X-MIXED-CASE"), Some("hello"));

    let cookies: Vec<&str> = resp.headers().get_all("set-cookie").collect();
    assert_eq!(
        cookies,
        vec!["a=1; Path=/", ".ROBLOSECURITY=tok123; HttpOnly"]
    );
    assert_eq!(resp.text().unwrap(), "world");

    server.join().unwrap();
    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.method, "GET");
    assert_eq!(req.target, "/check?foo=bar");
    assert_eq!(req.header("user-agent"), Some("accshift-test/1.0"));
    assert_eq!(req.header("x-default"), Some("yes"));
    assert_eq!(req.header("x-extra"), Some("42"));
    assert_eq!(req.header("authorization"), Some("Bearer my-secret-token"));
}

#[test]
fn post_json_and_basic_auth() {
    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Payload {
        hello: String,
        n: u32,
    }

    let seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let seen_bg = Arc::clone(&seen);
    let (addr, server) = spawn_server(1, move |req, stream| {
        let body = req.body.clone();
        *seen_bg.lock().unwrap() = Some(req);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let sent = Payload {
        hello: "accshift".into(),
        n: 7,
    };
    let echoed: Payload = client
        .post(format!("http://{addr}/echo"))
        .basic_auth("riot", Some("pass123"))
        .json(&sent)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();

    assert_eq!(echoed, sent);
    server.join().unwrap();

    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(req.header("authorization"), Some("Basic cmlvdDpwYXNzMTIz"));
}

#[test]
fn chunked_response_and_read_to_vec_capped() {
    let (addr, server) = spawn_server(3, move |req, stream| {
        if req.target == "/chunked" {
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n",
                "5\r\nhello\r\n",
                "6\r\n world\r\n",
                "0\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
        } else if req.target == "/chunked-big" {
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n",
                "8\r\n12345678\r\n",
                "8\r\n12345678\r\n",
                "0\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
        } else {
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Length: 100\r\n",
                "Connection: close\r\n",
                "\r\n",
                "short"
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let ok_bytes = client
        .get(format!("http://{addr}/chunked"))
        .send()
        .unwrap()
        .read_to_vec_capped(11)
        .unwrap();
    assert_eq!(ok_bytes, b"hello world");

    let chunked_err = client
        .get(format!("http://{addr}/chunked-big"))
        .send()
        .unwrap()
        .read_to_vec_capped(10)
        .unwrap_err();
    assert!(chunked_err.is_body_too_large());

    let cl_err = client
        .get(format!("http://{addr}/cl-big"))
        .send()
        .unwrap()
        .read_to_vec_capped(50)
        .unwrap_err();
    assert!(cl_err.is_body_too_large());

    server.join().unwrap();
}

#[test]
fn truncated_content_length_returns_body_error() {
    let (addr, server) = spawn_server(1, move |_req, stream| {
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n{";
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let err = client
        .get(format!("http://{addr}/trunc"))
        .send()
        .unwrap()
        .bytes()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Body);

    server.join().unwrap();
}

#[test]
fn redirect_methods_policy_and_cross_origin_header_stripping() {
    let target_seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let target_seen_bg = Arc::clone(&target_seen);
    let (target_addr, target_server) = spawn_server(1, move |req, stream| {
        *target_seen_bg.lock().unwrap() = Some(req);
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let same_origin_seen = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let same_origin_bg = Arc::clone(&same_origin_seen);
    let (origin_addr, origin_server) = spawn_server(5, move |req, stream| {
        let path = req.target.clone();
        same_origin_bg.lock().unwrap().push(req);
        let resp = match path.as_str() {
            "/cross" => format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
            "/post-302" => {
                "HTTP/1.1 302 Found\r\nLocation: /landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            }
            "/post-307" => {
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: /landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            }
            "/landed" => {
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone"
                    .to_string()
            }
            _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
        };
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // 1) Cross-origin redirect must strip Authorization, Cookie, and API keys.
    let text = client
        .get(format!("http://{origin_addr}/cross"))
        .bearer_auth("secret-bearer")
        .header("Cookie", ".ROBLOSECURITY=secret-cookie")
        .header("X-Api-Key", "secret-api")
        .header("X-Safe", "kept")
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert_eq!(text, "ok");

    let target_req = target_seen.lock().unwrap().take().unwrap();
    assert_eq!(target_req.target, "/final");
    assert_eq!(target_req.header("authorization"), None);
    assert_eq!(target_req.header("cookie"), None);
    assert_eq!(target_req.header("x-api-key"), None);
    assert_eq!(target_req.header("x-safe"), Some("kept"));

    // 2) 302 on POST converts to GET and drops body/Content-Type.
    let r302 = client
        .post(format!("http://{origin_addr}/post-302"))
        .header("Content-Type", "application/json")
        .body(b"{\"a\":1}".to_vec())
        .send()
        .unwrap();
    assert_eq!(r302.text().unwrap(), "done");

    // 3) 307 on POST preserves method and body.
    let r307 = client
        .post(format!("http://{origin_addr}/post-307"))
        .header("Content-Type", "application/json")
        .body(b"{\"b\":2}".to_vec())
        .send()
        .unwrap();
    assert_eq!(r307.text().unwrap(), "done");

    target_server.join().unwrap();
    origin_server.join().unwrap();

    let log = same_origin_seen.lock().unwrap();
    assert_eq!(log[2].method, "GET");
    assert!(log[2].body.is_empty());
    assert_eq!(log[2].header("content-type"), None);
    assert_eq!(log[4].method, "POST");
    assert_eq!(log[4].body, b"{\"b\":2}");
}

#[test]
fn redirect_policy_none_and_too_many_redirects() {
    let (addr, server) = spawn_server(4, move |_req, stream| {
        let resp = "HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let no_follow = client_builder()
        .no_proxy()
        .redirect(RedirectPolicy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp = no_follow.get(format!("http://{addr}/loop")).send().unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(resp.headers().get("location"), Some("/loop"));

    let limited = client_builder()
        .no_proxy()
        .redirect(RedirectPolicy::limited(2))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let err = limited
        .get(format!("http://{addr}/loop"))
        .send()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooManyRedirects);

    server.join().unwrap();
}

#[test]
fn total_timeout_and_idle_timeout_semantics() {
    let (stall_release_tx, stall_release_rx) = std::sync::mpsc::channel::<()>();
    let stall_release_rx = Arc::new(Mutex::new(stall_release_rx));
    let (addr, server) = spawn_server(2, move |req, stream| {
        assert_eq!(req.target, "/slow-stream");
        let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n";
        stream.write_all(hdr.as_bytes()).unwrap();
        let _ = stream.flush();
        // 5 bytes spaced 180ms apart = ~900ms total; succeeds under 600ms
        // idle timeout, fails under 350ms total timeout.
        for b in b"abcde" {
            thread::sleep(Duration::from_millis(180));
            if stream.write_all(&[*b]).is_err() {
                break;
            }
            let _ = stream.flush();
        }
    });

    // Separate listener for /stall so a slow cleanup from request 2 cannot
    // delay request 3, and the socket stays open until after the client times
    // out (preventing a peer-close FIN from racing the client timer).
    let (stall_addr, stall_server) = spawn_server(1, move |_req, _stream| {
        let _ = stall_release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
    });

    // 1) Idle timeout allows a slow stream that keeps making progress.
    let idle_client = client_builder()
        .no_proxy()
        .idle_timeout(Duration::from_millis(600))
        .build()
        .unwrap();
    let mut resp = idle_client
        .get(format!("http://{addr}/slow-stream"))
        .send()
        .unwrap();
    let mut got = Vec::new();
    resp.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"abcde");

    // 2) Total timeout cuts the same slow stream when total > budget.
    let total_client = client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(350))
        .build()
        .unwrap();
    let total_err = total_client
        .get(format!("http://{addr}/slow-stream"))
        .send()
        .and_then(|r| r.bytes())
        .unwrap_err();
    assert!(
        total_err.is_timeout(),
        "expected timeout error, got {total_err:?}"
    );

    // 3) Idle timeout cuts a stalled response before headers arrive.
    let stall_err = idle_client
        .get(format!("http://{stall_addr}/stall"))
        .send()
        .unwrap_err();
    drop(stall_release_tx);
    assert!(
        stall_err.is_timeout(),
        "expected timeout error, got {stall_err:?}"
    );

    server.join().unwrap();
    stall_server.join().unwrap();
}

#[test]
fn errors_never_leak_url_or_query_secrets() {
    let client = unreachable_client();
    let secret_url = "https://api.steampowered.com/ISteamUser/GetPlayerBans/v1/?key=SUPER_SECRET_KEY_12345&steamids=76561198000000000";
    let err = client.get(secret_url).send().unwrap_err();
    let display = err.to_string();
    let debug = format!("{err:?}");
    assert!(
        display.contains("error sending request"),
        "unexpected error wording: {display}"
    );
    assert!(!display.contains("SUPER_SECRET_KEY_12345"), "{display}");
    assert!(!display.contains("steampowered.com"), "{display}");
    assert!(!debug.contains("SUPER_SECRET_KEY_12345"), "{debug}");
    assert!(!debug.contains("steampowered.com"), "{debug}");
}

#[test]
fn error_for_status_accepts_3xx_and_rejects_4xx_5xx() {
    let (addr, server) = spawn_server(4, move |req, stream| {
        let resp = match req.target.as_str() {
            "/ok" => "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            "/redir" => {
                "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            "/missing" => {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            _ => {
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
        };
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .redirect(RedirectPolicy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let ok_resp = client
        .get(format!("http://{addr}/ok"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(ok_resp.text().unwrap(), "ok");

    let redir_resp = client
        .get(format!("http://{addr}/redir"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(redir_resp.status(), StatusCode::FOUND);

    let err_404 = client
        .get(format!("http://{addr}/missing"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap_err();
    assert_eq!(err_404.kind(), ErrorKind::Status(StatusCode::NOT_FOUND));

    let err_500 = client
        .get(format!("http://{addr}/boom"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap_err();
    assert_eq!(
        err_500.kind(),
        ErrorKind::Status(StatusCode::INTERNAL_SERVER_ERROR)
    );

    server.join().unwrap();
}

#[test]
fn drip_server_respects_total_timeout_and_incremental_read_chunk() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // Part A: `read_chunk` with an 8192-byte buffer must return the first
    // arrived bytes immediately without waiting to fill 8192 (or even 20).
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (chunk_addr, chunk_server) = spawn_server(1, move |_req, stream| {
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\nhi";
        stream.write_all(head.as_bytes()).unwrap();
        let _ = stream.flush();
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        let _ = stream.write_all(b"0123456789abcdefgh");
        let _ = stream.flush();
    });

    let chunk_client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mut resp = chunk_client
        .get(format!("http://{chunk_addr}/partial"))
        .send()
        .unwrap();

    let mut buf = [0u8; 8192];
    let first_n = resp.read_chunk(&mut buf).unwrap();
    assert!(
        (1..=2).contains(&first_n),
        "expected read_chunk to return immediately with 1..=2 bytes, got {first_n}"
    );
    assert!(
        b"hi".starts_with(&buf[..first_n]),
        "unexpected first chunk bytes: {:?}",
        &buf[..first_n]
    );

    let _ = release_tx.send(());
    let mut collected = buf[..first_n].to_vec();
    loop {
        let n = resp.read_chunk(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        collected.extend_from_slice(&buf[..n]);
    }
    assert_eq!(collected, b"hi0123456789abcdefgh");
    chunk_server.join().unwrap();

    // Part B: A server dripping 1 byte every 100 ms (3000 ms total) must fail
    // with a timeout close to the 350 ms total deadline.
    let stop_drip = Arc::new(AtomicBool::new(false));
    let stop_drip_bg = Arc::clone(&stop_drip);
    let (drip_addr, drip_server) = spawn_server(1, move |_req, stream| {
        let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 30\r\nConnection: close\r\n\r\n";
        stream.write_all(hdr.as_bytes()).unwrap();
        let _ = stream.flush();
        for _ in 0..30 {
            if stop_drip_bg.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            if stream.write_all(b"x").is_err() {
                break;
            }
            let _ = stream.flush();
        }
    });

    let drip_client = client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(350))
        .build()
        .unwrap();
    let started = Instant::now();
    let drip_err = drip_client
        .get(format!("http://{drip_addr}/drip"))
        .send()
        .and_then(|r| r.bytes())
        .unwrap_err();
    let elapsed = started.elapsed();
    stop_drip.store(true, Ordering::Relaxed);

    assert!(
        drip_err.is_timeout(),
        "expected timeout error from drip server, got {drip_err:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "drip server exceeded total timeout budget by too much: {elapsed:?}"
    );
    drip_server.join().unwrap();
}

#[test]
fn http_proxy_with_credentials_sends_proxy_authorization() {
    let seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let seen_bg = Arc::clone(&seen);
    let (proxy_addr, proxy_server) = spawn_server(1, move |req, stream| {
        *seen_bg.lock().unwrap() = Some(req);
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nproxied";
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .proxy(format!("http://alice:s3cr3t@{proxy_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let body = client
        .get("http://example.invalid/hello")
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert_eq!(body, "proxied");

    proxy_server.join().unwrap();
    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.method, "GET");
    assert_eq!(
        req.header("proxy-authorization"),
        Some("Basic YWxpY2U6czNjcjN0")
    );
}

#[cfg(windows)]
#[test]
fn https_proxy_407_retries_once_with_connect_auth_only_on_windows() {
    // 1) Proxy challenges first CONNECT with 407 Basic, verifies credentials on
    //    the second CONNECT, opens the tunnel, and confirms only TLS handshake
    //    bytes (no Proxy-Authorization) enter the tunnel toward the origin.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake proxy");
    let proxy_addr = listener.local_addr().expect("local addr");
    let proxy_thread = thread::spawn(move || {
        let (mut s1, _) = listener.accept().expect("accept first CONNECT");
        let req1 = read_http_request(&mut s1);
        let challenge = concat!(
            "HTTP/1.1 407 Proxy Authentication Required\r\n",
            "Proxy-Authenticate: Basic realm=\"accshift-test\"\r\n",
            "Content-Length: 0\r\n",
            "Connection: close\r\n",
            "\r\n"
        );
        s1.write_all(challenge.as_bytes()).unwrap();
        let _ = s1.flush();
        drop(s1);

        let (mut s2, _) = listener.accept().expect("accept second CONNECT");
        let req2 = read_http_request(&mut s2);
        s2.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .unwrap();
        let _ = s2.flush();
        s2.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set tunnel read timeout");
        let mut tunneled = vec![0u8; 4096];
        let n = s2.read(&mut tunneled).unwrap_or(0);
        tunneled.truncate(n);
        drop(s2);

        (req1, req2, tunneled)
    });

    let client = client_builder()
        .proxy(format!("http://alice:s3cr3t@{proxy_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let err = client
        .get("https://example.invalid/secret?token=topsecret")
        .send()
        .unwrap_err();
    let display = err.to_string();
    let debug = format!("{err:?}");
    for secret in ["alice", "s3cr3t", "topsecret", "example.invalid"] {
        assert!(!display.contains(secret), "{display}");
        assert!(!debug.contains(secret), "{debug}");
    }

    let (req1, req2, tunneled) = proxy_thread.join().unwrap();
    assert_eq!(req1.method, "CONNECT");
    assert_eq!(req1.header("proxy-authorization"), None);
    assert_eq!(req2.method, "CONNECT");
    assert_eq!(
        req2.header("proxy-authorization"),
        Some("Basic YWxpY2U6czNjcjN0")
    );
    assert!(
        tunneled.len() >= 2 && tunneled[0] == 0x16 && tunneled[1] == 0x03,
        "expected TLS ClientHello record inside tunnel, got {:?}",
        &tunneled[..tunneled.len().min(16)]
    );
    assert!(
        !tunneled
            .windows(b"Proxy-Authorization".len())
            .any(|w| w.eq_ignore_ascii_case(b"Proxy-Authorization")),
        "Proxy-Authorization leaked into tunnel bytes"
    );
    assert!(
        !tunneled
            .windows(b"YWxpY2U6czNjcjN0".len())
            .any(|w| w == b"YWxpY2U6czNjcjN0"),
        "proxy credentials leaked into tunnel bytes"
    );

    // 2) Repeated 407 stops after a single retry and returns an error so the
    //    proxy's response is never handed to the caller as an origin status.
    let retry_listener = TcpListener::bind("127.0.0.1:0").expect("bind retry proxy");
    let retry_addr = retry_listener.local_addr().expect("local addr");
    let retry_thread = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let (mut s, _) = retry_listener.accept().expect("accept CONNECT");
            seen.push(read_http_request(&mut s));
            let challenge = concat!(
                "HTTP/1.1 407 Proxy Authentication Required\r\n",
                "Proxy-Authenticate: Basic realm=\"accshift-test\"\r\n",
                "Content-Length: 0\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            s.write_all(challenge.as_bytes()).unwrap();
            let _ = s.flush();
        }
        (seen, retry_listener)
    });

    let retry_client = client_builder()
        .proxy(format!("http://alice:wrong@{retry_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let retry_err = retry_client
        .get("https://example.invalid/secret")
        .send()
        .unwrap_err();
    assert_eq!(retry_err.kind(), ErrorKind::Send);
    assert!(
        retry_err
            .to_string()
            .contains("proxy refused the connection"),
        "unexpected error: {retry_err}"
    );

    let (retry_reqs, retry_listener) = retry_thread.join().unwrap();
    assert_eq!(retry_reqs.len(), 2);
    assert_eq!(retry_reqs[0].method, "CONNECT");
    assert_eq!(retry_reqs[0].header("proxy-authorization"), None);
    assert_eq!(retry_reqs[1].method, "CONNECT");
    assert_eq!(
        retry_reqs[1].header("proxy-authorization"),
        Some("Basic YWxpY2U6d3Jvbmc=")
    );
    retry_listener.set_nonblocking(true).unwrap();
    assert_eq!(
        retry_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "repeated 407 must not retry more than once"
    );

    // 3) Explicit Proxy-Authorization header on an HTTPS request is still
    //    refused before any network I/O so it cannot be sent inside the TLS
    //    tunnel to the origin server.
    let no_net_listener = TcpListener::bind("127.0.0.1:0").expect("bind no-net proxy");
    no_net_listener
        .set_nonblocking(true)
        .expect("set nonblocking");
    let no_net_addr = no_net_listener.local_addr().expect("local addr");
    let unauth_proxy_client = client_builder()
        .proxy(format!("http://{no_net_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let hdr_err = unauth_proxy_client
        .get("https://example.invalid/secret?token=topsecret")
        .header("Proxy-Authorization", "Basic YWxpY2U6czNjcjN0")
        .send()
        .unwrap_err();
    assert_eq!(hdr_err.kind(), ErrorKind::Config);
    assert_eq!(
        no_net_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "HTTPS request with explicit Proxy-Authorization header must not open a connection"
    );
}

#[cfg(not(windows))]
#[test]
fn https_proxy_with_credentials_sends_auth_in_connect_only() {
    let seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let seen_bg = Arc::clone(&seen);
    let (proxy_addr, proxy_server) = spawn_server(1, move |req, stream| {
        *seen_bg.lock().unwrap() = Some(req);
        let resp = "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .proxy(format!("http://alice:s3cr3t@{proxy_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let err = client
        .get("https://example.invalid/secret?token=topsecret")
        .send()
        .unwrap_err();
    let display = err.to_string();
    let debug = format!("{err:?}");
    for secret in ["alice", "s3cr3t", "topsecret", "example.invalid"] {
        assert!(!display.contains(secret), "{display}");
        assert!(!debug.contains(secret), "{debug}");
    }

    proxy_server.join().unwrap();
    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.method, "CONNECT");
    assert_eq!(
        req.header("proxy-authorization"),
        Some("Basic YWxpY2U6czNjcjN0")
    );
}

#[test]
fn https_proxy_connect_403_and_307_are_rejected_without_following_redirect() {
    // 1) Proxy answering 403 to CONNECT must surface as a send error, never
    //    as an HTTP 403 response from the origin.
    let (p403_addr, p403_server) = spawn_server(1, move |req, stream| {
        assert_eq!(req.method, "CONNECT");
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).unwrap();
    });
    let client_403 = client_builder()
        .proxy(format!("http://{p403_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let err_403 = client_403
        .get("https://example.invalid/api")
        .send()
        .unwrap_err();
    assert_eq!(err_403.kind(), ErrorKind::Send);
    #[cfg(windows)]
    assert!(
        err_403.to_string().contains("proxy refused the connection"),
        "unexpected error: {err_403}"
    );
    p403_server.join().unwrap();

    // 2) Proxy answering 307 to CONNECT on a POST must be rejected and the
    //    POST body must never reach the redirect target.
    let sink_listener = TcpListener::bind("127.0.0.1:0").expect("bind redirect sink");
    sink_listener
        .set_nonblocking(true)
        .expect("set sink nonblocking");
    let sink_addr = sink_listener.local_addr().expect("sink addr");

    let (p307_addr, p307_server) = spawn_server(1, move |req, stream| {
        assert_eq!(req.method, "CONNECT");
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{sink_addr}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });
    let client_307 = client_builder()
        .proxy(format!("http://{p307_addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let err_307 = client_307
        .post("https://example.invalid/login")
        .body(b"secret-post-payload".to_vec())
        .send()
        .unwrap_err();
    assert_eq!(err_307.kind(), ErrorKind::Send);
    #[cfg(windows)]
    {
        let msg = err_307.to_string();
        assert!(
            msg.contains("proxy refused the connection") || msg.contains("winhttp 12152"),
            "unexpected error: {err_307}"
        );
    }
    p307_server.join().unwrap();
    assert_eq!(
        sink_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "307 response to CONNECT must never be followed or leak POST body"
    );
}

#[test]
fn socks_proxy_returns_config_error_and_opens_no_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind dummy listener");
    listener.set_nonblocking(true).expect("set nonblocking");
    let addr = listener.local_addr().expect("local addr");

    let err = client_builder()
        .proxy(format!("socks5://{addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Config);
    assert!(err.to_string().contains("SOCKS"), "unexpected error: {err}");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "rejected SOCKS proxy must not open a connection"
    );
}

#[cfg(windows)]
#[test]
fn https_proxy_url_returns_config_error_on_windows() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind dummy listener");
    listener.set_nonblocking(true).expect("set nonblocking");
    let addr = listener.local_addr().expect("local addr");

    let err = client_builder()
        .proxy(format!("https://{addr}"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Config);
    assert!(
        err.to_string().contains("HTTPS proxy"),
        "unexpected error: {err}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "rejected HTTPS proxy URL must not open a connection"
    );
}

#[test]
fn trickling_headers_respect_total_timeout() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (addr, server) = spawn_server(1, move |_req, stream| {
        if stream.write_all(b"HTTP/1.1 200 OK\r\n").is_err() {
            return;
        }
        let _ = stream.flush();
        for i in 0..30 {
            if stop_bg.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            let line = format!("X-Trickle-{i}: a\r\n");
            if stream.write_all(line.as_bytes()).is_err() {
                break;
            }
            let _ = stream.flush();
        }
        let _ = stream.write_all(b"Content-Length: 2\r\nConnection: close\r\n\r\nok");
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(350))
        .build()
        .unwrap();
    let started = Instant::now();
    let err = client
        .get(format!("http://{addr}/slow-headers"))
        .send()
        .unwrap_err();
    let elapsed = started.elapsed();
    stop.store(true, Ordering::Relaxed);

    assert!(
        err.is_timeout(),
        "expected timeout error from trickling headers, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "trickling headers exceeded total timeout budget by too much: {elapsed:?}"
    );
    server.join().unwrap();
}

#[test]
fn empty_header_value_is_sent_without_error() {
    let seen = Arc::new(Mutex::new(None::<CapturedRequest>));
    let seen_bg = Arc::clone(&seen);
    let (addr, server) = spawn_server(1, move |req, stream| {
        *seen_bg.lock().unwrap() = Some(req);
        let resp = concat!(
            "HTTP/1.1 403 Forbidden\r\n",
            "x-csrf-token: fresh-token-123\r\n",
            "Content-Length: 0\r\n",
            "Connection: close\r\n",
            "\r\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp = client
        .post(format!("http://{addr}/v1/authentication-ticket"))
        .header("Content-Type", "application/json")
        .header("X-CSRF-TOKEN", "")
        .body(b"{}".to_vec())
        .send()
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(resp.headers().get("x-csrf-token"), Some("fresh-token-123"));

    server.join().unwrap();
    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.header("x-csrf-token"), Some(""));
    assert_eq!(req.body, b"{}");
}

#[test]
fn truncated_chunked_body_returns_body_error() {
    let (addr, server) = spawn_server(1, move |_req, stream| {
        // Send one valid chunk and close TCP without the terminating `0\r\n\r\n`.
        let resp = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Transfer-Encoding: chunked\r\n",
            "Connection: close\r\n",
            "\r\n",
            "5\r\nhello\r\n"
        );
        stream.write_all(resp.as_bytes()).unwrap();
        let _ = stream.flush();
    });

    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let err = client
        .get(format!("http://{addr}/trunc-chunked"))
        .send()
        .unwrap()
        .bytes()
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Body, "unexpected error: {err:?}");

    server.join().unwrap();
}

#[test]
fn one_client_serves_many_threads() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let req = read_http_request(&mut stream);
                let body = req.target;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    thread::scope(|scope| {
        for t in 0..8 {
            let client = &client;
            scope.spawn(move || {
                for i in 0..25 {
                    let path = format!("/{t}/{i}");
                    let text = client
                        .get(format!("http://{addr}{path}"))
                        .send()
                        .and_then(Response::text)
                        .unwrap();
                    assert_eq!(text, path);
                }
            });
        }
    });
}

#[test]
fn a_connection_that_never_opens_gives_up_in_time() {
    // TEST-NET-1: no host answers there. Some networks refuse it at once,
    // which is an error too.
    let started = Instant::now();
    client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(400))
        .build()
        .unwrap()
        .get("http://192.0.2.1:81/")
        .send()
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

/// HTTP/1.0 style: no length, the server closes to end the body.
#[test]
fn a_body_ended_by_the_close_is_whole() {
    let (addr, server) = spawn_server(1, |req, stream| {
        assert_eq!(req.header("accept"), Some("*/*"));
        stream
            .write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nall of it")
            .unwrap();
    });
    let client = client_builder().no_proxy().build().unwrap();
    let text = client.get(format!("http://{addr}/")).send().unwrap();
    assert_eq!(text.text().unwrap(), "all of it");
    server.join().unwrap();
}

/// Many requests on one kept connection, then the server closes it without
/// a word: the next request opens another.
#[test]
fn a_kept_connection_is_used_again_and_replaced_when_it_dies() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&conns);
    let (closed, close) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            *seen.lock().unwrap() += 1;
            for _ in 0..50 {
                read_http_request(&mut stream);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .unwrap();
            }
            drop(stream);
            closed.send(()).unwrap();
        }
    });
    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for i in 0..100 {
        // Dead before the next request, not while it is being sent.
        if i == 50 {
            close.recv().unwrap();
        }
        let text = client
            .get(format!("http://{addr}/{i}"))
            .send()
            .and_then(Response::text);
        assert_eq!(text.unwrap(), "ok", "request {i}");
    }
    server.join().unwrap();
    assert_eq!(*conns.lock().unwrap(), 2);
}

/// A body that failed once is never read as finished.
#[test]
fn a_failed_body_stays_failed() {
    let (addr, server) = spawn_server(1, |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n")
            .unwrap();
        thread::sleep(Duration::from_millis(600));
    });
    let client = client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let mut response = client.get(format!("http://{addr}/")).send().unwrap();
    let mut buf = [0u8; 64];
    while response.read_chunk(&mut buf).is_ok_and(|n| n > 0) {}
    assert!(response.read_chunk(&mut buf).is_err());
    server.join().unwrap();
}
