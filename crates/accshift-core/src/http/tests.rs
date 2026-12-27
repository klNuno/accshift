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
