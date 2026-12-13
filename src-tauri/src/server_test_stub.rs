//! A stub server for the client tests: one loopback listener whose answer is
//! switchable, so a test can drive the client through healthy, silent and
//! hanging servers without the real `justplan-server`.
//!
//! Test-only by construction — the module is declared behind `#[cfg(test)]`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the stub does with every new connection, until the test switches it.
#[derive(Clone)]
pub enum Behavior {
    /// Answer with this exact raw HTTP response.
    Respond(String),
    /// Accept the connection and close it without answering.
    Silence,
    /// Accept, then hang past the client's timeout before answering.
    Stall,
}

impl Default for Behavior {
    fn default() -> Self {
        Behavior::Respond(response(200, r#"{"alive":true,"version":"0.0.1"}"#))
    }
}

/// A well-formed HTTP response with a correct `Content-Length`; the stub only
/// ever produces the shapes the real server produces.
pub fn response(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

pub struct Stub {
    port: u16,
    behavior: Arc<Mutex<Behavior>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Stub {
    /// Binds an ephemeral loopback port and starts serving.
    pub fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let behavior = Arc::new(Mutex::new(behavior));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread = {
            let (listener, behavior, requests, stop) = (
                listener,
                Arc::clone(&behavior),
                Arc::clone(&requests),
                Arc::clone(&stop),
            );
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let request = read_request(&mut stream);
                            requests.lock().unwrap().push(request);
                            let behavior = behavior.lock().unwrap().clone();
                            serve(&behavior, &mut stream, &stop);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };

        Self {
            port,
            behavior,
            requests,
            stop,
            thread,
        }
    }

    /// Switches the answer for every connection from now on.
    pub fn set_behavior(&self, behavior: Behavior) {
        *self.behavior.lock().unwrap() = behavior;
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Every request the stub received, head and body, in order.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// Stops the stub and joins its thread.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.thread.join();
    }
}

/// Reads one request: the head up to the blank line plus the declared body.
/// The stub records what it read, which is what the assertions look at.
fn read_request(stream: &mut TcpStream) -> String {
    let mut reader = BufReader::new(&*stream);
    let mut request = String::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let blank = line == "\r\n" || line == "\n";
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
        request.push_str(&line);
        if blank {
            break;
        }
    }
    if content_length > 0 {
        let mut body = vec![0u8; content_length];
        let _ = reader.read_exact(&mut body);
        request.push_str(&String::from_utf8_lossy(&body));
    }
    request
}

fn serve(behavior: &Behavior, stream: &mut TcpStream, stop: &AtomicBool) {
    match behavior {
        Behavior::Respond(answer) => {
            let _ = stream.write_all(answer.as_bytes());
            let _ = stream.flush();
        }
        Behavior::Silence => {}
        Behavior::Stall => {
            // Hang past the client's timeout, but still let the test stop
            // the stub without waiting out the full stall.
            for _ in 0..60 {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}
