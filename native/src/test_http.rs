//! 単体テスト用の小さな HTTP サーバー。1 接続ごとに応答を順に返し、受け取った要求を記録する。

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 受け取った要求（`{"path": ..., "body": ...}`）の記録。
pub type Requests = Arc<Mutex<Vec<Value>>>;

/// `responses` を 1 接続に 1 つずつ返す。各要求が `Authorization: Bearer <api_key>` を持つことを確かめる。
/// 応答の `"__status"` は HTTP ステータスの指定で、本文には含めない（既定は 200）。
pub fn serve(responses: Vec<Value>, api_key: &str) -> (String, JoinHandle<()>, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let authorization = format!("authorization: bearer {}", api_key.to_lowercase());
    let requests = Arc::new(Mutex::new(vec![]));
    let received = requests.clone();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for mut response in responses {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "fake server deadline");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            let mut buffer = [0; 4096];
            loop {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&bytes[..end]).into_owned();
                let length = headers
                    .lines()
                    .find_map(|l| {
                        l.split_once(':')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    assert!(headers.to_lowercase().contains(&authorization));
                    let body = serde_json::from_slice::<Value>(&bytes[end + 4..end + 4 + length])
                        .unwrap_or(Value::Null);
                    let path = headers
                        .lines()
                        .next()
                        .unwrap()
                        .split_whitespace()
                        .nth(1)
                        .unwrap();
                    received
                        .lock()
                        .unwrap()
                        .push(json!({"path": path, "body": body}));
                    break;
                }
            }
            let status = response
                .as_object_mut()
                .and_then(|o| o.remove("__status"))
                .and_then(|s| s.as_u64())
                .unwrap_or(200);
            let body = response.to_string();
            write!(
                stream,
                "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (base_url, handle, requests)
}
