use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use secrecy::SecretString;

use super::{Api, Server};

/// A server that gives each answer in `answers` to one connection in turn,
/// and returns the request lines it saw.
pub(crate) fn serve(answers: Vec<String>) -> (Api, std::thread::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for answer in answers {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.push(req.lines().next().unwrap_or_default().to_string());
            s.write_all(answer.as_bytes()).unwrap();
        }
        seen
    });
    let server = Server {
        url,
        token: None,
        org: None,
        tls: hod_api::TlsArgs::default(),
        from: "the test",
    };
    let api = Api::with_token(&server, SecretString::from("t")).unwrap();
    (api, t)
}

/// An HTTP/1.1 answer that closes the connection.
pub(crate) fn answer(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}connection: close\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A 429 that asks to wait `seconds`.
pub(crate) fn limited(seconds: u32) -> String {
    answer(
        "429 Too Many Requests",
        &format!("retry-after: {seconds}\r\ncontent-type: application/problem+json\r\n"),
        &format!(
            r#"{{"title":"Too Many Requests","status":429,"detail":"try again in {seconds} s"}}"#
        ),
    )
}

fn ok() -> String {
    answer("200 OK", "content-type: application/json\r\n", "{}")
}

#[test]
fn a_read_refused_for_a_moment_is_sent_again() {
    let (api, t) = serve(vec![limited(1), ok()]);
    let start = Instant::now();
    let v: serde_json::Value = api.send(api.get("/things")).unwrap();
    assert_eq!(v, serde_json::json!({}));
    assert!(start.elapsed() >= Duration::from_secs(1), "it waited");
    assert_eq!(t.join().unwrap().len(), 2);
}

#[test]
fn a_change_or_a_long_wait_is_not_sent_again() {
    let (api, t) = serve(vec![limited(1)]);
    let err = api
        .send::<serde_json::Value>(api.post("/things"))
        .unwrap_err();
    assert!(err.to_string().contains("try again in 1 s"), "{err}");
    assert_eq!(t.join().unwrap(), ["POST /api/v1/things HTTP/1.1"]);

    let (api, t) = serve(vec![limited(60)]);
    assert!(api.send::<serde_json::Value>(api.get("/things")).is_err());
    assert_eq!(t.join().unwrap().len(), 1);
}
