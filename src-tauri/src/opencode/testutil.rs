//! Shared stub-server fixtures for the `opencode` module's tests.
//!
//! A stub is a scripted HTTP server: one request per connection, canned
//! responses in order. It records every request it saw — method, path,
//! headers and body — so a test can assert the wire contract, and it runs
//! an optional hook before each answer so a test can mutate the world
//! between attempts (a service restart rotating the password, say).
//! Imports `std` only.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// One request the stub saw, as it arrived on the wire.
#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// First value of `name`, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A scripted stub server: one request per connection, popping the canned
/// responses in order (500 once the script runs out).
pub(crate) struct Stub {
    /// The stub's base URL, `http://127.0.0.1:<port>`.
    pub url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Stub {
    /// Starts a stub serving `script`: one canned response per request, in
    /// order; once the script runs out it answers 500.
    pub fn start(script: Vec<Vec<u8>>) -> Self {
        Self::start_with_hook(script, Arc::new(|_| {}))
    }

    /// [`Stub::start`] with a hook run after each request is recorded, with
    /// the 1-based request number.
    pub fn start_with_hook(
        script: Vec<Vec<u8>>,
        hook: Arc<dyn Fn(usize) + Send + Sync>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let script = Arc::new(Mutex::new(script));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (script2, requests2, count2, stop2) = (
            script.clone(),
            requests.clone(),
            count.clone(),
            stop.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let request = read_request(&mut stream);
                requests2.lock().unwrap().push(request);
                let number = count2.fetch_add(1, Ordering::SeqCst) + 1;
                hook(number);
                let response = script2
                    .lock()
                    .unwrap()
                    .get(number - 1)
                    .cloned()
                    .unwrap_or_else(|| status_response(500, ""));
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        Self {
            url,
            requests,
            count,
            stop,
        }
    }

    /// Every request the stub saw, in arrival order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    /// How many requests the stub served.
    pub fn request_count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// The `Authorization` header of every request, in arrival order.
    pub fn authorizations(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|request| request.header("Authorization").map(str::to_string))
            .collect()
    }

    /// Stops the stub: one connection wakes the blocked accept loop, which
    /// discards it.
    pub fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(addr) = self
            .url
            .strip_prefix("http://")
            .unwrap()
            .parse::<SocketAddr>()
        {
            let _ = TcpStream::connect(addr);
        }
    }
}

/// Reads one request head plus its body (when `Content-Length` declares
/// one); the client sends one request per connection. `pub(crate)` so the
/// app-side fixtures can reuse the same reader.
pub(crate) fn read_request(stream: &mut TcpStream) -> RecordedRequest {
    let mut reader = BufReader::new(&*stream);
    let mut request_line = String::new();
    let _ = reader.read_line(&mut request_line);
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 {
        let _ = std::io::Read::read_exact(&mut reader, &mut body);
    }
    RecordedRequest {
        method,
        path,
        headers,
        body,
    }
}

/// A canned HTTP response with the given status and a small body.
pub(crate) fn status_response(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// A registration JSON pointing at `url` with the given password.
pub(crate) fn registration_json(url: &str, password: &str) -> String {
    format!(
        r#"{{"id":"test-instance","version":"2.5.0","url":"{url}","pid":1,"password":"{password}"}}"#
    )
}

/// A fresh temp directory holding a registration file, removed on drop;
/// the unique suffix keeps parallel tests apart.
pub(crate) struct TempRegistration {
    pub path: PathBuf,
}

impl TempRegistration {
    pub fn new(tag: &str, json: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-stub-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        std::fs::write(&path, json).unwrap();
        Self { path }
    }
}

impl Drop for TempRegistration {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
    }
}
