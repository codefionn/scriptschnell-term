//! An agent logs in and refreshes its login through the proxy without ever
//! holding a real token (see `LoginRule`).
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use cmdterm_env::{LoginRule, LoginToken, NetworkProxy, ProxyRules};

/// A request as the upstream saw it.
struct Seen {
    head: String,
    body: String,
}

/// A token endpoint and an API on the host's loopback. The endpoint answers
/// a code with the first tokens and a refresh token with the next ones, as
/// JSON; the API echoes the Authorization header.
fn upstream() -> (u16, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            let (head, body) = loop {
                if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&data[..at]).into_owned();
                    let length = head
                        .lines()
                        .find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= at + 4 + length {
                        let body =
                            String::from_utf8_lossy(&data[at + 4..at + 4 + length]).into_owned();
                        break (head, body);
                    }
                }
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                }
            };
            let answer = if head.starts_with("POST /oauth/token") {
                let tokens = if body.contains("refresh-real-1-abcdefghijklmnopq") {
                    r#"{"access_token":"access-real-2-abcdefghijklmnopq","refresh_token":"refresh-real-2-abcdefghijklmnopq","expires_in":3600}"#
                } else if body.contains("code-123") {
                    r#"{"token_type":"Bearer","access_token":"access-real-1-abcdefghijklmnopq","refresh_token":"refresh-real-1-abcdefghijklmnopq","expires_in":3600,"account":{"uuid":"x"}}"#
                } else {
                    r#"{"error":"invalid_grant"}"#
                };
                let status = if tokens.contains("error") {
                    "400 Bad Request"
                } else {
                    "200 OK"
                };
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{tokens}\r\n0\r\n\r\n",
                    tokens.len()
                )
            } else {
                let auth = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Authorization: "))
                    .unwrap_or("")
                    .to_owned();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{auth}",
                    auth.len()
                )
            };
            let _ = stream.write_all(answer.as_bytes());
            let _ = tx.send(Seen { head, body });
        }
    });
    (port, rx)
}

/// Sends one request through the proxy's socket and reads the answer to
/// the end of the connection.
fn ask(proxy: &NetworkProxy, request: &str) -> String {
    let mut stream = UnixStream::connect(&proxy.endpoint().socket).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn post(port: u16, body: &str) -> String {
    format!(
        "POST http://localhost:{port}/oauth/token HTTP/1.1\r\nHost: localhost:{port}\r\n\
         Content-Type: application/json\r\nAccept-Encoding: gzip, br\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn body(answer: &str) -> serde_json::Value {
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {answer}"))
}

#[test]
fn logins_through_the_proxy_leave_only_fakes_in_the_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let (port, seen) = upstream();
    let proxy =
        NetworkProxy::start(&dir.path().join("proxy.sock"), vec!["localhost".into()]).unwrap();
    proxy.set_rules(ProxyRules {
        logins: vec![LoginRule {
            id: "test-agent".into(),
            token_hosts: vec!["localhost".into()],
            token_paths: vec!["/oauth/token".into()],
            fields: vec!["access_token".into(), "refresh_token".into()],
            api_hosts: Vec::new(),
        }],
        ..ProxyRules::default()
    });
    let kept: Arc<Mutex<Vec<LoginToken>>> = Arc::default();
    let sink = Arc::clone(&kept);
    proxy.set_login_sink(Some(Arc::new(move |token: &LoginToken| {
        sink.lock().unwrap().push(token.clone());
    })));

    // The code gets tokens; the sandbox sees fakes of the same shape.
    let first = ask(
        &proxy,
        &post(
            port,
            r#"{"grant_type":"authorization_code","code":"code-123"}"#,
        ),
    );
    let request = seen.recv().unwrap();
    assert!(
        request.head.contains("Connection: close"),
        "{}",
        request.head
    );
    assert!(
        request.head.contains("Accept-Encoding: identity"),
        "{}",
        request.head
    );
    assert!(!request.head.contains("gzip"), "{}", request.head);
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    let json = body(&first);
    let access = json["access_token"].as_str().unwrap().to_owned();
    let refresh = json["refresh_token"].as_str().unwrap().to_owned();
    assert!(!first.contains("real"), "{first}");
    assert_eq!(access.len(), "access-real-1-abcdefghijklmnopq".len());
    assert!(access.starts_with("access-"));
    assert_eq!(json["account"]["uuid"], "x");
    {
        let kept = kept.lock().unwrap();
        let reals: Vec<&str> = kept.iter().map(|t| t.real.as_str()).collect();
        assert_eq!(
            reals,
            [
                "access-real-1-abcdefghijklmnopq",
                "refresh-real-1-abcdefghijklmnopq"
            ]
        );
        assert!(kept.iter().all(|t| t.login == "test-agent"));
    }

    // The API gets the real access token for the fake.
    let api = ask(
        &proxy,
        &format!(
            "GET http://localhost:{port}/v1/me HTTP/1.1\r\nHost: localhost:{port}\r\n\
             Authorization: Bearer {access}\r\n\r\n"
        ),
    );
    seen.recv().unwrap();
    assert!(
        api.ends_with("Bearer access-real-1-abcdefghijklmnopq"),
        "{api}"
    );

    // A refresh with the fake refresh token reaches the endpoint with the
    // real one, and the new tokens come back as the same fakes.
    let refreshed = ask(
        &proxy,
        &post(
            port,
            &format!(r#"{{"grant_type":"refresh_token","refresh_token":"{refresh}"}}"#),
        ),
    );
    let request = seen.recv().unwrap();
    assert!(
        request.body.contains("refresh-real-1-abcdefghijklmnopq"),
        "{}",
        request.body
    );
    let json = body(&refreshed);
    assert_eq!(json["access_token"].as_str().unwrap(), access);
    assert_eq!(json["refresh_token"].as_str().unwrap(), refresh);
    let api = ask(
        &proxy,
        &format!(
            "GET http://localhost:{port}/v1/me HTTP/1.1\r\nHost: localhost:{port}\r\n\
             Authorization: Bearer {access}\r\n\r\n"
        ),
    );
    seen.recv().unwrap();
    assert!(
        api.ends_with("Bearer access-real-2-abcdefghijklmnopq"),
        "{api}"
    );

    // An error answer passes as it is.
    let refused = ask(
        &proxy,
        &post(port, r#"{"grant_type":"authorization_code","code":"bad"}"#),
    );
    seen.recv().unwrap();
    assert!(refused.starts_with("HTTP/1.1 400"), "{refused}");
    assert!(refused.contains("invalid_grant"), "{refused}");

    // A proxy started later takes the kept tokens back with their fakes.
    let tokens = kept.lock().unwrap().clone();
    let again =
        NetworkProxy::start(&dir.path().join("again.sock"), vec!["localhost".into()]).unwrap();
    for token in &tokens {
        again.learn(token);
    }
    let api = ask(
        &again,
        &format!(
            "GET http://localhost:{port}/v1/me HTTP/1.1\r\nHost: localhost:{port}\r\n\
             Authorization: Bearer {access}\r\n\r\n"
        ),
    );
    seen.recv().unwrap();
    assert!(
        api.ends_with("Bearer access-real-2-abcdefghijklmnopq"),
        "{api}"
    );
}
