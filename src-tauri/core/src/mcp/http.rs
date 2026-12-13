//! HTTP/1.1 transport for the MCP endpoint.
//!
//! Owns the wire framing: the request parser with hard caps, `Origin`
//! validation, the mirrored MCP headers (including the Base64-sentinel
//! `Mcp-Name` form) and the response writer. The JSON-RPC layer
//! ([`crate::mcp::protocol`]) runs only after this module has accepted a
//! request. Imports `std` only.

use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use crate::mcp::{ServerConfig, ToolHandler};

/// The single endpoint path the server answers on.
pub const ENDPOINT_PATH: &str = "/mcp";
/// Request line plus headers must not exceed this many bytes.
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Request body must not exceed this many bytes (`Content-Length` only).
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Per-socket read and write timeout. One request per connection keeps the
/// worst-case delay at a single timeout.
pub const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

/// Headers that must appear at most once; a duplicate is a malformed request.
const CRITICAL_HEADERS: [&str; 6] = [
    "Content-Length",
    "Transfer-Encoding",
    "MCP-Protocol-Version",
    "Mcp-Method",
    "Mcp-Name",
    "Origin",
];

/// A parsed request: method, path, headers and the full body.
#[derive(Debug)]
pub(crate) struct HttpRequest {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// First value of `name`, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Whether `name` appears more than once. The parser already rejects
    /// duplicates of critical headers; this stays available for callers.
    #[allow(dead_code)]
    pub fn duplicate_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .count()
            > 1
    }

    /// `MCP-Protocol-Version` header value.
    pub fn protocol_version(&self) -> Option<&str> {
        self.header("MCP-Protocol-Version")
    }

    /// `Mcp-Method` header value.
    pub fn method_name(&self) -> Option<&str> {
        self.header("Mcp-Method")
    }

    /// `Origin` header value.
    pub fn origin(&self) -> Option<&str> {
        self.header("Origin")
    }

    /// `Mcp-Name` header, decoded from the Base64-sentinel form when present.
    /// `None` when the header is absent; `Err(())` when a sentinel payload is
    /// not valid Base64 or not valid UTF-8.
    pub fn tool_name(&self) -> Option<Result<String, ()>> {
        self.header("Mcp-Name").map(decode_tool_name)
    }
}

/// Sentinel markers from the 2026-07-28 spec's Value Encoding rules; a
/// header-unsafe value arrives as `=?base64?<payload>?=` with these exact,
/// case-sensitive markers. The markers themselves contain no Base64
/// alphabet characters, so suffix stripping is unambiguous.
const SENTINEL_PREFIX: &str = "=?base64?";
const SENTINEL_SUFFIX: &str = "?=";

/// Tool names are plain ASCII in the common case; a client may send the
/// Base64-sentinel form `=?base64?<payload>?=` for names that are not
/// header-safe. A complete sentinel form is decoded before comparison;
/// everything else — including values that merely start with `base64:` or
/// an unterminated `=?base64?` prefix — is taken literally.
pub(crate) fn decode_tool_name(value: &str) -> Result<String, ()> {
    if let Some(rest) = value.strip_prefix(SENTINEL_PREFIX)
        && let Some(payload) = rest.strip_suffix(SENTINEL_SUFFIX)
    {
        let bytes = base64_decode(payload).ok_or(())?;
        return String::from_utf8(bytes).map_err(|_| ());
    }
    Ok(value.to_string())
}

/// Strict standard Base64 decode: canonical padding, no whitespace, no
/// non-alphabet characters.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut padding = 0;
    if bytes[bytes.len() - 1] == b'=' {
        padding += 1;
        if bytes[bytes.len() - 2] == b'=' {
            padding += 1;
        }
    }
    let body_len = bytes.len() - padding;
    let mut out = Vec::with_capacity(body_len / 4 * 3 + 2);
    let mut chunk = [0u8; 4];
    let mut chars = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if index >= body_len {
            break;
        }
        chunk[chars] = value(*byte)?;
        chars += 1;
        if chars == 4 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
            out.push((chunk[2] << 6) | chunk[3]);
            chars = 0;
        }
    }
    match (chars, padding) {
        (0, _) => {}
        (2, 2) => out.push(chunk[0] << 2),
        (3, 1) => {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        _ => return None,
    }
    Some(out)
}

/// Why reading the request failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// Request line or headers are malformed, a critical header is
    /// duplicated, or `Content-Length` is missing or unusable.
    Malformed,
    /// `Transfer-Encoding` is present; chunked bodies are not supported.
    Chunked,
    /// `Content-Length` exceeds the body cap.
    TooLarge,
    /// Socket I/O failed, timed out, or the peer disconnected early.
    Io,
}

/// Reads one request from `reader` under the header and body caps. Only
/// `Content-Length` framing is accepted; `Transfer-Encoding` is rejected.
pub(crate) fn read_request<R: Read>(reader: &mut BufReader<R>) -> Result<HttpRequest, ReadError> {
    let mut head_bytes = 0usize;
    let request_line = read_line(reader, &mut head_bytes)?;
    let mut parts = request_line.split(' ');
    let (method, path) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(path), Some(version), None)
            if !method.is_empty() && !path.is_empty() && version.starts_with("HTTP/1.") =>
        {
            (method, path)
        }
        _ => return Err(ReadError::Malformed),
    };

    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let line = read_line(reader, &mut head_bytes)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or(ReadError::Malformed)?;
        let name = name.trim();
        if name.is_empty() {
            return Err(ReadError::Malformed);
        }
        headers.push((name.to_string(), value.trim().to_string()));
    }

    for name in CRITICAL_HEADERS {
        let occurrences = headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .count();
        if occurrences > 1 {
            return Err(ReadError::Malformed);
        }
    }
    if headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("Transfer-Encoding"))
    {
        return Err(ReadError::Chunked);
    }

    // Only POST carries a body, and it must declare its length.
    let mut body = Vec::new();
    if method == "POST" {
        let length = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
            .map(|(_, value)| value)
            .ok_or(ReadError::Malformed)?;
        let length: usize = length.parse().map_err(|_| ReadError::Malformed)?;
        if length > MAX_BODY_BYTES {
            return Err(ReadError::TooLarge);
        }
        body = vec![0u8; length];
        reader.read_exact(&mut body).map_err(|_| ReadError::Io)?;
    }

    Ok(HttpRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers,
        body,
    })
}

/// Reads one CRLF-terminated line, counting it against the header cap.
fn read_line<R: Read>(
    reader: &mut BufReader<R>,
    head_bytes: &mut usize,
) -> Result<String, ReadError> {
    let mut raw = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => return Err(ReadError::Io),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(ReadError::Io),
        }
        if byte[0] == b'\n' {
            break;
        }
        raw.push(byte[0]);
        *head_bytes += 1;
        if raw.len() > MAX_HEADER_BYTES || *head_bytes > MAX_HEADER_BYTES {
            return Err(ReadError::Malformed);
        }
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    String::from_utf8(raw).map_err(|_| ReadError::Malformed)
}

/// What to do with a parsed request before the JSON-RPC layer sees it.
#[derive(Debug, PartialEq)]
pub(crate) enum PreDispatch {
    /// Hand the body to the protocol layer.
    Accept,
    /// Reject with this HTTP status; no JSON body is written.
    Reject { status: u16, allow_post: bool },
}

/// Fixed pre-dispatch order: `Origin` first, then method, then path. A
/// non-POST is always 405 (with `Allow: POST`); a POST to another path is
/// 404.
pub(crate) fn classify(req: &HttpRequest) -> PreDispatch {
    if let Some(origin) = req.origin()
        && !is_allowed_origin(origin)
    {
        return PreDispatch::Reject {
            status: 403,
            allow_post: false,
        };
    }
    if req.method != "POST" {
        return PreDispatch::Reject {
            status: 405,
            allow_post: true,
        };
    }
    if req.path != ENDPOINT_PATH {
        return PreDispatch::Reject {
            status: 404,
            allow_post: false,
        };
    }
    PreDispatch::Accept
}

/// Loopback origins only: `http://127.0.0.1[:port]` and
/// `http://localhost[:port]`. Anything else — other schemes, other hosts,
/// paths, credentials — is rejected.
pub(crate) fn is_allowed_origin(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    let Some(rest) = lowered.strip_prefix("http://") else {
        return false;
    };
    if rest.contains(['/', '\\', '@', ' ']) {
        return false;
    }
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    if !host.eq_ignore_ascii_case("127.0.0.1") && !host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    match port {
        None => true,
        Some(port) => {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        }
    }
}

/// The reason phrase for a status code; unknown codes get the generic one.
fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        _ => "Internal Server Error",
    }
}

/// Writes one HTTP/1.1 response. Every response carries `Content-Length`
/// and `Connection: close`: the endpoint serves exactly one request per
/// connection.
pub fn write_response<W: Write>(
    out: &mut W,
    status: u16,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", status, reason_phrase(status));
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    out.write_all(head.as_bytes())?;
    out.write_all(body)?;
    out.flush()
}

/// Serves exactly one request on `stream`: read it, classify it, hand the
/// body to the protocol layer, write the response and close. Read and write
/// failures degrade to the HTTP rejections the design fixes for them.
pub fn serve(stream: &mut TcpStream, handler: &Arc<dyn ToolHandler>, config: &ServerConfig) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let request = {
        let mut reader = BufReader::with_capacity(MAX_HEADER_BYTES, &mut *stream);
        read_request(&mut reader)
    };
    respond(stream, request, handler, config);
}

/// [`serve`] for a router that already buffered the first bytes of the
/// connection to check the bearer token: those bytes are replayed ahead of the
/// stream, so the parser sees the wire exactly as the client sent it. The
/// buffer may run past the blank line; the excess is body the parser must
/// still read.
pub fn serve_buffered(
    stream: &mut TcpStream,
    buffered: &[u8],
    handler: &Arc<dyn ToolHandler>,
    config: &ServerConfig,
) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let request = {
        let source = std::io::Cursor::new(buffered).chain(&mut *stream);
        let mut reader = BufReader::with_capacity(MAX_HEADER_BYTES, source);
        read_request(&mut reader)
    };
    respond(stream, request, handler, config);
}

fn respond(
    stream: &mut TcpStream,
    request: Result<HttpRequest, ReadError>,
    handler: &Arc<dyn ToolHandler>,
    config: &ServerConfig,
) {
    match request {
        Ok(req) => match classify(&req) {
            PreDispatch::Accept => {
                let (status, body) = crate::mcp::protocol::handle_request(&**handler, config, &req);
                let payload = serde_json::to_vec(&body).unwrap_or_default();
                let _ = write_response(stream, status, Some("application/json"), &[], &payload);
            }
            PreDispatch::Reject { status, allow_post } => {
                let extra = if allow_post {
                    vec![("Allow", "POST")]
                } else {
                    vec![]
                };
                let _ = write_response(stream, status, None, &extra, b"");
            }
        },
        // Oversized body: 413. Malformed HTTP and chunked encoding: 400
        // without a JSON body.
        Err(ReadError::TooLarge) => {
            let _ = write_response(stream, 413, None, &[], b"");
        }
        Err(_) => {
            let _ = write_response(stream, 400, None, &[], b"");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn reader(raw: &[u8]) -> BufReader<Cursor<&[u8]>> {
        BufReader::new(Cursor::new(raw))
    }

    fn request(raw: &str) -> HttpRequest {
        read_request(&mut reader(raw.as_bytes())).unwrap()
    }

    #[test]
    fn a_valid_post_is_parsed_with_headers_and_body() {
        let req = request(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:47821\r\nContent-Length: 12\r\n\r\n{\"a\": 12345}",
        );
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/mcp");
        assert_eq!(req.header("content-length"), Some("12"));
        assert_eq!(req.body, b"{\"a\": 12345}");
    }

    #[test]
    fn a_get_without_a_body_is_parsed_with_an_empty_body() {
        let req = request("GET /mcp HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(req.method, "GET");
        assert!(req.body.is_empty());
    }

    #[test]
    fn a_missing_content_length_on_post_is_malformed() {
        let error =
            read_request(&mut reader(b"POST /mcp HTTP/1.1\r\nHost: x\r\n\r\n")).unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn a_non_numeric_content_length_is_malformed() {
        let error = read_request(&mut reader(
            b"POST /mcp HTTP/1.1\r\nContent-Length: abc\r\n\r\n",
        ))
        .unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn duplicate_critical_headers_are_rejected() {
        for raw in [
            "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "POST /mcp HTTP/1.1\r\nMcp-Method: tools/list\r\nMcp-Method: tools/list\r\nContent-Length: 2\r\n\r\n{}",
            "POST /mcp HTTP/1.1\r\nOrigin: http://localhost\r\nOrigin: http://localhost\r\nContent-Length: 2\r\n\r\n{}",
        ] {
            let error = read_request(&mut reader(raw.as_bytes())).unwrap_err();
            assert_eq!(error, ReadError::Malformed, "accepted {raw:?}");
        }
    }

    #[test]
    fn a_header_without_a_colon_is_malformed() {
        let error =
            read_request(&mut reader(b"POST /mcp HTTP/1.1\r\nbroken header\r\n\r\n")).unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn a_malformed_request_line_is_rejected() {
        for raw in [
            b"NOT-A-REQUEST\r\n\r\n".as_slice(),
            b"POST /mcp\r\n\r\n",
            b"POST /mcp HTTP/2\r\n\r\n",
        ] {
            let error = read_request(&mut reader(raw)).unwrap_err();
            assert_eq!(error, ReadError::Malformed, "accepted {raw:?}");
        }
    }

    #[test]
    fn chunked_transfer_encoding_is_rejected() {
        let error = read_request(&mut reader(
            b"POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        ))
        .unwrap_err();
        assert_eq!(error, ReadError::Chunked);
    }

    #[test]
    fn an_oversized_body_is_rejected_before_it_is_read() {
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let error = read_request(&mut reader(raw.as_bytes())).unwrap_err();
        assert_eq!(error, ReadError::TooLarge);
    }

    #[test]
    fn headers_over_the_cap_are_rejected() {
        let mut raw = String::from("POST /mcp HTTP/1.1\r\n");
        // One oversized header line.
        raw.push_str(&format!("X-Big: {}\r\n", "a".repeat(MAX_HEADER_BYTES)));
        raw.push_str("\r\n");
        let error = read_request(&mut reader(raw.as_bytes())).unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn header_lookup_is_case_insensitive() {
        let req =
            request("POST /mcp HTTP/1.1\r\nmcp-method: tools/list\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(req.method_name(), Some("tools/list"));
        assert!(!req.duplicate_header("Mcp-Method"));
    }

    #[test]
    fn absent_mirrored_headers_read_as_none() {
        let req = request("POST /mcp HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(req.protocol_version(), None);
        assert_eq!(req.method_name(), None);
        assert_eq!(req.origin(), None);
        assert_eq!(req.tool_name(), None);
    }

    #[test]
    fn a_plain_mcp_name_is_taken_literally() {
        let req =
            request("POST /mcp HTTP/1.1\r\nMcp-Name: project_list\r\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(req.tool_name(), Some(Ok("project_list".to_string())));
    }

    #[test]
    fn a_base64_sentinel_mcp_name_is_decoded() {
        // A header-unsafe name arrives Base64-encoded between the spec's
        // case-sensitive markers; the sentinel must decode to the literal
        // name before comparison.
        let req = request(
            "POST /mcp HTTP/1.1\r\nMcp-Name: =?base64?dGFza19tb3Zl?=\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert_eq!(req.tool_name(), Some(Ok("task_move".to_string())));
    }

    #[test]
    fn a_broken_sentinel_mcp_name_is_an_error() {
        let req = request(
            "POST /mcp HTTP/1.1\r\nMcp-Name: =?base64?!!!!?=\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert_eq!(req.tool_name(), Some(Err(())));
        // A sentinel payload that decodes to invalid UTF-8 also fails.
        let req = request(
            "POST /mcp HTTP/1.1\r\nMcp-Name: =?base64?/w==?=\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert_eq!(req.tool_name(), Some(Err(())));
    }

    #[test]
    fn base64_decode_follows_the_standard_alphabet_and_padding() {
        assert_eq!(
            base64_decode("aGVsbG8=").as_deref(),
            Some(b"hello".as_slice())
        );
        // Length must be a multiple of four; padding must be canonical.
        assert!(base64_decode("aGVsbG8").is_none());
        assert!(base64_decode("").is_none());
        assert!(base64_decode("a===").is_none());
        assert_eq!(
            base64_decode("YWJjZA==").as_deref(),
            Some(b"abcd".as_slice())
        );
        assert_eq!(base64_decode("YWJj").as_deref(), Some(b"abc".as_slice()));
        assert_eq!(
            base64_decode("YWJjZGVm").as_deref(),
            Some(b"abcdef".as_slice())
        );
    }

    #[test]
    fn decode_tool_name_accepts_plain_and_sentinel_forms() {
        assert_eq!(
            decode_tool_name("task_delete"),
            Ok("task_delete".to_string())
        );
        assert_eq!(
            decode_tool_name("=?base64?dGFza19kZWxldGU=?="),
            Ok("task_delete".to_string())
        );
        // A complete sentinel with an empty payload is still an error.
        assert!(decode_tool_name("=?base64??=").is_err());
    }

    #[test]
    fn only_the_spec_sentinel_form_is_decoded() {
        // A literal that merely starts with the old `base64:` prefix is a
        // name, not a sentinel: clients only know their own markers.
        assert_eq!(
            decode_tool_name("base64:dGFza19tb3Zl"),
            Ok("base64:dGFza19tb3Zl".to_string())
        );
        // An unterminated spec sentinel is malformed, not a value to decode.
        assert_eq!(
            decode_tool_name("=?base64?dGFza19tb3Zl"),
            Ok("=?base64?dGFza19tb3Zl".to_string())
        );
    }

    #[test]
    fn only_loopback_origins_are_allowed() {
        for allowed in [
            "http://127.0.0.1",
            "http://127.0.0.1:47821",
            "http://localhost",
            "http://localhost:1",
            "http://LOCALHOST:8080",
        ] {
            assert!(is_allowed_origin(allowed), "rejected {allowed}");
        }
        for rejected in [
            "https://localhost",
            "http://evil.com",
            "http://127.0.0.1.evil.com",
            "http://localhost.evil.com",
            "http://localhost/path",
            "http://user@localhost",
            "http://localhost:abc",
            "http://localhost:",
            "file://localhost",
            "http://[::1]",
        ] {
            assert!(!is_allowed_origin(rejected), "allowed {rejected}");
        }
    }

    #[test]
    fn classify_rejects_foreign_origin_before_anything_else() {
        let req = request("GET /elsewhere HTTP/1.1\r\nOrigin: https://evil.com\r\n\r\n");
        assert_eq!(
            classify(&req),
            PreDispatch::Reject {
                status: 403,
                allow_post: false
            }
        );
    }

    #[test]
    fn classify_rejects_non_post_with_allow_post_and_unknown_paths_with_404() {
        let get = request("GET /mcp HTTP/1.1\r\n\r\n");
        assert_eq!(
            classify(&get),
            PreDispatch::Reject {
                status: 405,
                allow_post: true
            }
        );
        let delete = request("DELETE /mcp HTTP/1.1\r\n\r\n");
        assert_eq!(
            classify(&delete),
            PreDispatch::Reject {
                status: 405,
                allow_post: true
            }
        );
        let other = request("POST /other HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(
            classify(&other),
            PreDispatch::Reject {
                status: 404,
                allow_post: false
            }
        );
    }

    #[test]
    fn classify_accepts_post_to_the_endpoint_with_or_without_origin() {
        let plain = request("POST /mcp HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(classify(&plain), PreDispatch::Accept);
        let with_origin = request(
            "POST /mcp HTTP/1.1\r\nOrigin: http://127.0.0.1:5173\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(classify(&with_origin), PreDispatch::Accept);
    }

    #[test]
    fn the_response_writer_emits_status_headers_and_body() {
        let mut out = Vec::new();
        write_response(
            &mut out,
            200,
            Some("application/json"),
            &[],
            b"{\"ok\":true}",
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
        assert!(text.contains("Content-Length: 11\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"ok\":true}"));
    }

    #[test]
    fn the_response_writer_carries_extra_headers_and_empty_bodies() {
        let mut out = Vec::new();
        write_response(&mut out, 405, None, &[("Allow", "POST")], b"").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
        assert!(text.contains("Allow: POST\r\n"));
        assert!(text.contains("Content-Length: 0\r\n"));
        assert!(!text.contains("Content-Type"));
    }

    #[test]
    fn every_status_in_the_design_has_a_reason_phrase() {
        assert_eq!(reason_phrase(401), "Unauthorized");
        assert_eq!(reason_phrase(400), "Bad Request");
        assert_eq!(reason_phrase(403), "Forbidden");
        assert_eq!(reason_phrase(404), "Not Found");
        assert_eq!(reason_phrase(405), "Method Not Allowed");
        assert_eq!(reason_phrase(413), "Content Too Large");
        assert_eq!(reason_phrase(599), "Internal Server Error");
    }
}
