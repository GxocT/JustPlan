//! The client's minimal loopback HTTP/1.1 client.
//!
//! The client only ever talks to the JustPlan server on 127.0.0.1, so this is
//! the whole wire contract: one request per connection, `Connection: close`,
//! short connect/read timeouts, `Content-Length` bodies and the server's own
//! `{"error": message}` failure shape. No HTTP dependency, no keep-alive, no
//! chunked — anything the server cannot produce is a malformed answer.
//!
//! This module is the only place in the client that opens a socket; the
//! connection service ([`crate::server_client`]) is the only caller.

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::Duration;

/// How long the client waits for the connection and for the answer. The
/// server is on the loopback interface; anything slower is a dead server,
/// which the connection service turns into the unavailable state.
pub const TIMEOUT: Duration = Duration::from_millis(500);

/// The server's answer: the status-line code and the body bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// What a failed request means. Every variant is a state the caller surfaces
/// as unavailable; none of them panics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// The connection, the request or the answer exceeded [`TIMEOUT`].
    Timeout,
    /// The socket refused, reset or died: the server is not there.
    Unreachable,
    /// The answer was not an HTTP/1.1 response this client can read.
    Malformed,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::Timeout => write!(f, "the server did not answer in time"),
            HttpError::Unreachable => write!(f, "the server is not reachable"),
            HttpError::Malformed => write!(f, "the server answered with a malformed response"),
        }
    }
}

/// Sends one request to `127.0.0.1:<port>` and reads the whole answer.
pub fn request(
    port: u16,
    method: &str,
    path: &str,
    authorization: Option<&str>,
    body: Option<&[u8]>,
) -> Result<Response, HttpError> {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let mut stream = TcpStream::connect_timeout(&addr.into(), TIMEOUT).map_err(classify)?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .map_err(classify)?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .map_err(classify)?;

    let payload = body.unwrap_or(&[]);
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if let Some(token) = authorization {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if method == "POST" {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    ));
    stream.write_all(head.as_bytes()).map_err(classify)?;
    stream.write_all(payload).map_err(classify)?;
    stream.flush().map_err(classify)?;

    read_response(&mut stream)
}

fn read_response(stream: &mut TcpStream) -> Result<Response, HttpError> {
    let mut reader = BufReader::new(&*stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        // The peer closed before any status line: the server is not there.
        Ok(0) => return Err(HttpError::Unreachable),
        Ok(_) => {}
        Err(error) => return Err(classify(error)),
    }
    let status = parse_status(&line).ok_or(HttpError::Malformed)?;

    let mut content_length: Option<usize> = None;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(classify)?;
        if read == 0 {
            return Err(HttpError::Malformed);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length =
                    Some(value.trim().parse().map_err(|_| HttpError::Malformed)?);
            }
        }
    }

    let mut body = Vec::new();
    match content_length {
        Some(length) => {
            reader
                .take(length as u64)
                .read_to_end(&mut body)
                .map_err(classify)?;
            if body.len() != length {
                return Err(HttpError::Malformed);
            }
        }
        // The server always writes `Content-Length`; a bodyless answer reads
        // to the close rather than guessing.
        None => {
            reader.read_to_end(&mut body).map_err(classify)?;
        }
    }
    Ok(Response { status, body })
}

/// The status code of an `HTTP/1.x nnn reason` line.
fn parse_status(line: &str) -> Option<u16> {
    let mut parts = line.split(' ');
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Socket failures that are not timeouts mean the server is not there; a
/// timeout is a slow or hung server, which the caller reports the same way.
fn classify(error: std::io::Error) -> HttpError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        HttpError::Timeout
    } else {
        HttpError::Unreachable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_test_stub::{Behavior, Stub, response};

    /// A port nobody listens on: bind, read, drop.
    fn dead_port() -> u16 {
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        port
    }

    #[test]
    fn a_healthy_server_answers_the_probe() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"alive":true,"version":"0.0.1"}"#,
        )));
        let response = request(stub.port(), "GET", "/api/health", None, None).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            String::from_utf8_lossy(&response.body),
            r#"{"alive":true,"version":"0.0.1"}"#
        );
        stub.stop();
    }

    #[test]
    fn a_post_carries_the_token_and_the_body() {
        let stub = Stub::start(Behavior::Respond(response(200, r#"{"id":1}"#)));
        let response = request(
            stub.port(),
            "POST",
            "/api/project_add",
            Some("token-123"),
            Some(br#"{"name":"Garden"}"#),
        )
        .unwrap();
        assert_eq!(response.status, 200);
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(request.starts_with("POST /api/project_add HTTP/1.1"), "{request}");
        assert!(request.contains("Authorization: Bearer token-123"), "{request}");
        assert!(request.contains("Content-Type: application/json"), "{request}");
        assert!(request.ends_with(r#"{"name":"Garden"}"#), "{request}");
        stub.stop();
    }

    #[test]
    fn a_dead_port_fails_the_request_without_panicking() {
        let error = request(dead_port(), "GET", "/api/health", None, None).unwrap_err();
        // Windows may answer an immediate refusal or let the connect time
        // out (a silently dropped SYN); either way it is a "the server is
        // down" error, which is the contract the caller relies on.
        assert!(
            matches!(error, HttpError::Timeout | HttpError::Unreachable),
            "{error:?}"
        );
    }

    #[test]
    fn a_server_that_closes_without_answering_is_unreachable() {
        let stub = Stub::start(Behavior::Silence);
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Unreachable);
        stub.stop();
    }

    #[test]
    fn a_hanging_server_times_out_instead_of_blocking_forever() {
        let stub = Stub::start(Behavior::Stall);
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Timeout);
        stub.stop();
    }

    #[test]
    fn a_malformed_status_line_is_rejected() {
        let stub = Stub::start(Behavior::Respond("NOT-HTTP\r\n\r\n".to_string()));
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Malformed);
        stub.stop();
    }

    #[test]
    fn headers_without_the_blank_line_are_rejected() {
        let stub = Stub::start(Behavior::Respond(
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n".to_string(),
        ));
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Malformed);
        stub.stop();
    }

    #[test]
    fn a_body_shorter_than_its_content_length_is_rejected() {
        let stub = Stub::start(Behavior::Respond(
            "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nshort".to_string(),
        ));
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Malformed);
        stub.stop();
    }

    #[test]
    fn an_unparseable_content_length_is_rejected() {
        let stub = Stub::start(Behavior::Respond(
            "HTTP/1.1 200 OK\r\nContent-Length: lots\r\n\r\n".to_string(),
        ));
        let error = request(stub.port(), "GET", "/api/health", None, None).unwrap_err();
        assert_eq!(error, HttpError::Malformed);
        stub.stop();
    }
}
