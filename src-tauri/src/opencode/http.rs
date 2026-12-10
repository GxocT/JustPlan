//! HTTP/1.1 client transport for the OpenCode service.
//!
//! Mirrors the framing discipline of `crate::mcp::http`: the request writer,
//! the response reader with `Content-Length` and chunked decoding, hard caps
//! and socket timeouts, one request per connection. Loopback only — no TLS,
//! no connection pooling. Imports `std` only.

use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// Response status line plus headers must not exceed this many bytes.
pub(crate) const MAX_HEADER_BYTES: usize = 16 * 1024;
/// A buffered response body must not exceed this many bytes.
pub(crate) const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// A single decoded SSE line must not exceed this many bytes.
pub(crate) const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
/// Per-socket read and write timeout for ordinary requests. The event stream
/// clears the read timeout after connecting: heartbeats are not a liveness
/// contract, and a timeout there would break a healthy connection.
pub(crate) const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);
/// Chunk size, terminator and trailer lines are short; this caps one of them.
const MAX_FRAMING_LINE_BYTES: usize = 1024;

/// Why reading the response failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// Status line or headers are malformed.
    Malformed,
    /// Headers or the buffered body exceed the cap.
    TooLarge,
    /// Socket I/O failed, timed out, or the peer disconnected early.
    Io,
}

/// Opens a loopback connection with the ordinary-request timeouts.
pub(crate) fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    let stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    Ok(stream)
}

/// Writes one HTTP/1.1 request. `body` of `Some` adds the `Content-Length`
/// header; the caller supplies every other header (`Host`, `Authorization`,
/// `Accept`, ...).
pub(crate) fn write_request<W: Write>(
    out: &mut W,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> io::Result<()> {
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    if let Some(body) = body {
        out.write_all(body)?;
    }
    out.flush()
}

/// A parsed response head: the status line plus the headers.
#[derive(Debug)]
struct ResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

impl ResponseHead {
    /// First value of `name`, matched case-insensitively.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A fully buffered response: the head plus the whole decoded body.
#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// First value of `name`, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body as JSON; a non-JSON body is [`ReadError::Malformed`].
    pub fn json(&self) -> Result<serde_json::Value, ReadError> {
        serde_json::from_slice(&self.body).map_err(|_| ReadError::Malformed)
    }
}

/// A response whose body is still being streamed (the `/api/event` SSE).
pub(crate) struct StreamedResponse<R> {
    pub status: u16,
    headers: Vec<(String, String)>,
    body: BodyReader<R>,
}

impl<R: Read> StreamedResponse<R> {
    /// First value of `name`, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The decoded body: a byte and line source for the SSE parser.
    pub fn body(&mut self) -> &mut BodyReader<R> {
        &mut self.body
    }

    /// Moves the decoded body out: the event handle owns it from here.
    pub fn into_body(self) -> BodyReader<R> {
        self.body
    }
}

/// Assembles SSE lines into event payloads: `data:` field lines accumulate
/// (joined with a newline, per the SSE spec), comment lines (`: heartbeat`)
/// and every other field are skipped, and a blank line dispatches whatever
/// accumulated. Lines arrive CR-stripped from [`BodyReader::read_line`].
#[derive(Debug, Default)]
pub(crate) struct SseParser {
    data: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one decoded line. `Some(payload)` when the line closes an
    /// event that carried data; `None` for comments, other fields and
    /// blank lines without accumulated data.
    pub fn feed(&mut self, line: &str) -> Option<String> {
        if line.is_empty() {
            if self.data.is_empty() {
                return None;
            }
            return Some(std::mem::take(&mut self.data).join("\n"));
        }
        if line.starts_with(':') {
            // Comment or heartbeat: skipped, never dispatched.
            return None;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            // A single leading space after the colon is framing, not value.
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            self.data.push(value.to_string());
        }
        // Any other field (`event:`, `id:`, `retry:`, …) is ignored: the
        // service carries everything inside the data payload.
        None
    }
}

/// How the body is framed on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// `Content-Length`: exactly that many bytes.
    Length(usize),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// No framing header: the body ends when the peer closes.
    UntilEof,
}

/// The chunked state machine. Framing bytes (size lines, terminators,
/// trailers) are read raw from the socket; only `Data` bytes go through the
/// cap count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    /// The CRLF that terminates the previous chunk's data is next.
    Terminator,
    /// A chunk-size line is next.
    Size,
    /// `left` data bytes of the current chunk remain.
    Data { left: usize },
    /// The zero-size chunk was read: trailer headers follow, ending with an
    /// empty line.
    Trailers,
}

/// Decodes the response body framing on the fly, so callers read a
/// `Content-Length`, chunked or close-delimited body as an ordinary byte
/// stream. `max_total` caps the decoded bytes; `None` streams without a cap
/// (the SSE body).
pub(crate) struct BodyReader<R> {
    reader: BufReader<R>,
    /// Remaining bytes of a `Content-Length` body; `None` when absent.
    length: Option<usize>,
    /// The chunk state machine while chunked framing is in flight; `None`
    /// outside it (framing lines are read raw, never through `read`).
    chunk: Option<ChunkState>,
    done: bool,
    total: usize,
    max_total: Option<usize>,
    /// Decoded bytes past the last `\n` of the previous [`BodyReader::read_line`]
    /// call: one chunk can carry several lines (the service packs a `data`
    /// line and its dispatching blank line into a single chunk), and those
    /// bytes must survive into the next call. Only `read_line` touches it.
    pending: Vec<u8>,
}

impl<R: Read> BodyReader<R> {
    fn new(reader: BufReader<R>, framing: Framing, max_total: Option<usize>) -> Self {
        let mut length = None;
        let mut chunk = None;
        match framing {
            Framing::Length(n) => length = Some(n),
            Framing::Chunked => chunk = Some(ChunkState::Size),
            Framing::UntilEof => {}
        }
        Self {
            reader,
            length,
            chunk,
            done: false,
            total: 0,
            max_total,
            pending: Vec::new(),
        }
    }

    /// One socket read with the `Interrupted` retry.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.reader.read(buf) {
                Ok(n) => return Ok(n),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn count(&mut self, n: usize) -> io::Result<()> {
        self.total += n;
        if let Some(max) = self.max_total
            && self.total > max
        {
            return Err(too_large());
        }
        Ok(())
    }

    /// Reads one raw framing line (chunk size, terminator or trailer) from
    /// the socket, capped and CRLF-stripped.
    fn read_framing_line(&mut self) -> io::Result<String> {
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match self.reader.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if byte[0] == b'\n' {
                break;
            }
            raw.push(byte[0]);
            if raw.len() > MAX_FRAMING_LINE_BYTES {
                return Err(malformed());
            }
        }
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        String::from_utf8(raw).map_err(|_| malformed())
    }

    /// Advances the chunk state machine until it produces data or reaches a
    /// conclusion. Framing lines are consumed raw; data bytes go through
    /// [`BodyReader::count`]. The caller keeps the advanced state.
    fn read_chunk(
        &mut self,
        state: &mut ChunkState,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        loop {
            match *state {
                ChunkState::Size => {
                    let line = self.read_framing_line()?;
                    *state = match parse_chunk_size(&line) {
                        Some(0) => ChunkState::Trailers,
                        Some(size) => ChunkState::Data { left: size },
                        None => return Err(malformed()),
                    };
                }
                ChunkState::Data { left } => {
                    let take = left.min(buf.len());
                    let n = self.fill(&mut buf[..take])?;
                    if n == 0 {
                        // The peer dropped mid-chunk.
                        return Err(unexpected_eof());
                    }
                    self.count(n)?;
                    *state = if left == n {
                        ChunkState::Terminator
                    } else {
                        ChunkState::Data { left: left - n }
                    };
                    return Ok(n);
                }
                ChunkState::Terminator => {
                    // The CRLF after the chunk data; its content is framing.
                    self.read_framing_line()?;
                    *state = ChunkState::Size;
                }
                ChunkState::Trailers => {
                    let line = self.read_framing_line()?;
                    if line.is_empty() {
                        self.done = true;
                        return Ok(0);
                    }
                    // A non-empty trailer header: skip and keep reading.
                }
            }
        }
    }

    /// Reads one decoded line, `None` at a clean end of stream. A line
    /// longer than [`MAX_SSE_LINE_BYTES`] is malformed. The SSE parser
    /// drives this. Bytes read past the line's `\n` are kept in `pending`
    /// for the next call: one chunk can carry several lines.
    pub(crate) fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut raw: Vec<u8> = std::mem::take(&mut self.pending);
        let mut window = [0u8; 4096];
        loop {
            // A `\n` already in hand (from `pending`): the line is complete.
            if let Some(pos) = raw.iter().position(|byte| *byte == b'\n') {
                let line = raw[..pos].to_vec();
                self.pending = raw[pos + 1..].to_vec();
                return finish_line(line);
            }
            let n = self.read(&mut window)?;
            if let Some(pos) = window[..n].iter().position(|byte| *byte == b'\n') {
                if raw.len() + pos > MAX_SSE_LINE_BYTES {
                    return Err(malformed());
                }
                raw.extend_from_slice(&window[..pos]);
                self.pending = window[pos + 1..n].to_vec();
                return finish_line(raw);
            }
            raw.extend_from_slice(&window[..n]);
            if raw.len() > MAX_SSE_LINE_BYTES {
                return Err(malformed());
            }
            if n == 0 {
                // End of stream: hand back a trailing partial line, if any.
                return if raw.is_empty() {
                    Ok(None)
                } else {
                    finish_line(raw)
                };
            }
        }
    }
}

impl<R: Read> Read for BodyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if let Some(mut state) = self.chunk.take() {
            let result = self.read_chunk(&mut state, buf);
            match result {
                Ok(_) => self.chunk = Some(state),
                // A framing failure poisons the stream: the caller
                // reconnects with a fresh reader instead.
                Err(_) => self.done = true,
            }
            return result;
        }
        if let Some(remaining) = self.length {
            if remaining == 0 {
                self.done = true;
                return Ok(0);
            }
            let take = remaining.min(buf.len());
            let n = self.fill(&mut buf[..take])?;
            if n == 0 {
                return Err(unexpected_eof());
            }
            self.count(n)?;
            self.length = Some(remaining - n);
            if remaining == n {
                self.done = true;
            }
            return Ok(n);
        }
        // No framing: the body ends when the peer closes.
        let n = self.fill(buf)?;
        self.count(n)?;
        if n == 0 {
            self.done = true;
        }
        Ok(n)
    }
}

/// The hex chunk size of a size line, tolerating `;extensions`; `None` when
/// the line is not a valid size.
fn parse_chunk_size(line: &str) -> Option<usize> {
    let (head, _) = line.split_once(';').unwrap_or((line, ""));
    let head = head.trim();
    if head.is_empty() || head.starts_with(['+', '-']) {
        return None;
    }
    usize::from_str_radix(head, 16).ok()
}

fn malformed() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "malformed HTTP framing")
}

/// Strips the trailing CR and decodes one line's bytes into a `String`.
fn finish_line(mut raw: Vec<u8>) -> io::Result<Option<String>> {
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    String::from_utf8(raw).map(Some).map_err(|_| malformed())
}

fn too_large() -> io::Error {
    io::Error::new(
        ErrorKind::FileTooLarge,
        "response body exceeds the cap",
    )
}

fn unexpected_eof() -> io::Error {
    io::Error::new(
        ErrorKind::UnexpectedEof,
        "peer disconnected before the body ended",
    )
}

fn map_io(error: io::Error) -> ReadError {
    match error.kind() {
        ErrorKind::InvalidData => ReadError::Malformed,
        ErrorKind::FileTooLarge => ReadError::TooLarge,
        _ => ReadError::Io,
    }
}

/// Reads one head line, counting it against the header cap.
fn read_head_line<R: Read>(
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

/// Reads the response head: the status line plus the headers, under the
/// header cap.
fn read_head<R: Read>(reader: &mut BufReader<R>) -> Result<ResponseHead, ReadError> {
    let mut head_bytes = 0usize;
    let status_line = read_head_line(reader, &mut head_bytes)?;
    let mut parts = status_line.split(' ');
    let status = match (parts.next(), parts.next()) {
        (Some(version), Some(status)) if version.starts_with("HTTP/1.") => status,
        _ => return Err(ReadError::Malformed),
    };
    if status.len() != 3 || !status.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ReadError::Malformed);
    }
    let status: u16 = status.parse().map_err(|_| ReadError::Malformed)?;
    let mut headers = Vec::new();
    loop {
        let line = read_head_line(reader, &mut head_bytes)?;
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
    Ok(ResponseHead { status, headers })
}

/// The body framing a head declares; a non-numeric `Content-Length` is
/// malformed.
fn framing_of(head: &ResponseHead) -> Result<Framing, ReadError> {
    if head
        .header("Transfer-Encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        return Ok(Framing::Chunked);
    }
    if let Some(value) = head.header("Content-Length") {
        let length: usize = value.trim().parse().map_err(|_| ReadError::Malformed)?;
        return Ok(Framing::Length(length));
    }
    Ok(Framing::UntilEof)
}

/// Reads one fully buffered response under the header and body caps.
pub(crate) fn read_response<R: Read>(reader: BufReader<R>) -> Result<HttpResponse, ReadError> {
    let mut reader = reader;
    let head = read_head(&mut reader)?;
    let framing = framing_of(&head)?;
    // The cap is rejected before the body is read, mirroring the server.
    if let Framing::Length(length) = framing
        && length > MAX_BODY_BYTES
    {
        return Err(ReadError::TooLarge);
    }
    let mut body = BodyReader::new(reader, framing, Some(MAX_BODY_BYTES));
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes).map_err(map_io)?;
    Ok(HttpResponse {
        status: head.status,
        headers: head.headers,
        body: bytes,
    })
}

/// Reads one response head and hands back the still-streaming decoded body.
/// The SSE consumer drives [`BodyReader::read_line`] until the connection
/// drops, then reconnects through the service layer.
pub(crate) fn open_stream<R: Read>(
    reader: BufReader<R>,
) -> Result<StreamedResponse<R>, ReadError> {
    let mut reader = reader;
    let head = read_head(&mut reader)?;
    let framing = framing_of(&head)?;
    let body = BodyReader::new(reader, framing, None);
    Ok(StreamedResponse {
        status: head.status,
        headers: head.headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn reader(raw: &[u8]) -> BufReader<Cursor<&[u8]>> {
        BufReader::new(Cursor::new(raw))
    }

    // ---- request writer ----

    #[test]
    fn the_request_writer_emits_the_line_headers_and_the_body() {
        let mut out = Vec::new();
        write_request(
            &mut out,
            "POST",
            "/api/session",
            &[("Host", "127.0.0.1:1"), ("Authorization", "Basic eHk=")],
            Some(b"{\"a\":1}"),
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("POST /api/session HTTP/1.1\r\n"));
        assert!(text.contains("Host: 127.0.0.1:1\r\n"));
        assert!(text.contains("Authorization: Basic eHk=\r\n"));
        assert!(text.contains("Content-Length: 7\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"a\":1}"));
    }

    #[test]
    fn the_request_writer_omits_content_length_without_a_body() {
        let mut out = Vec::new();
        write_request(&mut out, "GET", "/api/info", &[("Host", "x")], None).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("GET /api/info HTTP/1.1\r\n"));
        assert!(!text.contains("Content-Length"));
        assert!(text.ends_with("\r\n\r\n"));
    }

    // ---- head parsing ----

    #[test]
    fn a_content_length_response_is_parsed_with_headers_and_body() {
        let response = read_response(reader(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
        ))
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert_eq!(response.body, b"{\"ok\":true}");
        assert_eq!(response.json().unwrap()["ok"], serde_json::json!(true));
    }

    #[test]
    fn header_lookup_is_case_insensitive_and_absent_reads_as_none() {
        let response = read_response(
            reader(b"HTTP/1.1 200 OK\r\nX-One: a\r\nContent-Length: 0\r\n\r\n"),
        )
        .unwrap();
        assert_eq!(response.header("x-one"), Some("a"));
        assert_eq!(response.header("X-ONE"), Some("a"));
        assert_eq!(response.header("x-missing"), None);
    }

    #[test]
    fn a_non_json_body_is_malformed() {
        let response = read_response(
            reader(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnope"),
        )
        .unwrap();
        assert_eq!(response.json().unwrap_err(), ReadError::Malformed);
    }

    #[test]
    fn a_malformed_status_line_is_rejected() {
        for raw in [
            b"NOT-HTTP\r\n\r\n".as_slice(),
            b"HTTP/1.1 abc OK\r\n\r\n",
            b"HTTP/1.1 20 OK\r\n\r\n",
            b"HTTP/1.1 2000 OK\r\n\r\n",
            b"HTTP/2 200 OK\r\n\r\n",
        ] {
            let error = read_response(reader(raw)).unwrap_err();
            assert_eq!(error, ReadError::Malformed, "accepted {raw:?}");
        }
    }

    #[test]
    fn a_header_without_a_colon_is_malformed() {
        let error =
            read_response(reader(b"HTTP/1.1 200 OK\r\nbroken header\r\n\r\n")).unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn a_non_numeric_content_length_is_malformed() {
        let error = read_response(
            reader(b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n"),
        )
        .unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    #[test]
    fn headers_over_the_cap_are_rejected() {
        let mut raw = String::from("HTTP/1.1 200 OK\r\n");
        raw.push_str(&format!("X-Big: {}\r\n", "a".repeat(MAX_HEADER_BYTES)));
        raw.push_str("\r\n");
        let error = read_response(reader(raw.as_bytes())).unwrap_err();
        assert_eq!(error, ReadError::Malformed);
    }

    // ---- body framing ----

    #[test]
    fn a_chunked_response_is_decoded_across_chunks() {
        let response = read_response(
            reader(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
            ),
        )
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"hello world");
    }

    #[test]
    fn chunk_extensions_and_trailers_are_skipped() {
        let response = read_response(
            reader(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n0\r\nX-Trail: v\r\n\r\n",
            ),
        )
        .unwrap();
        assert_eq!(response.body, b"hello");
    }

    #[test]
    fn a_chunk_can_be_split_across_reads() {
        // The reader sits at the body start (the head is already parsed):
        // one 11-byte chunk, read in small pieces through the decoder.
        let mut body = BodyReader::new(
            reader(b"b\r\nhello world\r\n0\r\n\r\n"),
            Framing::Chunked,
            None,
        );
        let mut out = Vec::new();
        body.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn a_body_without_framing_runs_to_end_of_stream() {
        let response =
            read_response(reader(b"HTTP/1.1 200 OK\r\n\r\nbare body")).unwrap();
        assert_eq!(response.body, b"bare body");
    }

    #[test]
    fn an_oversized_content_length_is_rejected_before_the_body_is_read() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let error = read_response(reader(raw.as_bytes())).unwrap_err();
        assert_eq!(error, ReadError::TooLarge);
    }

    #[test]
    fn a_chunked_body_over_the_cap_is_rejected() {
        // The cap lives in the decoder: a stream whose decoded total grows
        // past it fails mid-read. The reader sits at the body start.
        let mut body = BodyReader::new(
            reader(b"4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n"),
            Framing::Chunked,
            Some(6),
        );
        let mut out = Vec::new();
        let error = body.read_to_end(&mut out).unwrap_err();
        assert_eq!(map_io(error), ReadError::TooLarge);
    }

    #[test]
    fn a_malformed_chunk_size_is_rejected() {
        for raw in [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+5\r\nhello\r\n",
        ] {
            let error = read_response(reader(raw)).unwrap_err();
            assert_eq!(error, ReadError::Malformed, "accepted {raw:?}");
        }
    }

    #[test]
    fn a_truncated_body_is_an_io_error() {
        // Content-Length promises 5 bytes, only 2 arrive.
        let error = read_response(
            reader(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab"),
        )
        .unwrap_err();
        assert_eq!(error, ReadError::Io);
        // A chunk whose data never arrives.
        let error = read_response(
            reader(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel"),
        )
        .unwrap_err();
        assert_eq!(error, ReadError::Io);
    }

    // ---- streamed responses (the SSE source) ----

    #[test]
    fn a_streamed_response_exposes_the_head_and_decoded_lines() {
        // Chunk data carries the SSE line endings; the chunked framing CRLF
        // between chunks is decoded away.
        let mut stream = open_stream(reader(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/event-stream\r\n\r\n9\r\ndata: 1\r\n\r\n9\r\ndata: 2\r\n\r\n0\r\n\r\n",
        ))
        .unwrap();
        assert_eq!(stream.status, 200);
        assert_eq!(stream.header("content-type"), Some("text/event-stream"));
        assert_eq!(stream.body().read_line().unwrap().as_deref(), Some("data: 1"));
        assert_eq!(stream.body().read_line().unwrap().as_deref(), Some("data: 2"));
        assert_eq!(stream.body().read_line().unwrap(), None);
    }

    #[test]
    fn a_chunk_carrying_several_lines_yields_them_all_in_order() {
        // The live service packs a `data` line and its dispatching blank
        // line into one chunk (and may pack several events too); the bytes
        // past each `\n` must survive into the next read, not be dropped.
        let mut body = BodyReader::new(
            reader(b"12\r\ndata: 1\n\ndata: 2\n\n\r\n0\r\n\r\n"),
            Framing::Chunked,
            None,
        );
        let mut lines = Vec::new();
        while let Some(line) = body.read_line().unwrap() {
            lines.push(line);
        }
        assert_eq!(lines, vec!["data: 1", "", "data: 2", ""]);
    }

    #[test]
    fn an_oversized_sse_line_is_malformed() {
        // One chunk line far past the cap, without a newline: the decoder
        // fails instead of growing the line buffer without bound.
        let raw = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            MAX_SSE_LINE_BYTES + 1,
            "x".repeat(MAX_SSE_LINE_BYTES + 1),
        );
        let mut stream = open_stream(reader(raw.as_bytes())).unwrap();
        let error = stream.body().read_line().unwrap_err();
        assert_eq!(map_io(error), ReadError::Malformed);
    }

    #[test]
    fn chunk_size_parsing_follows_the_hex_convention() {
        assert_eq!(parse_chunk_size("a"), Some(10));
        assert_eq!(parse_chunk_size("1F"), Some(31));
        assert_eq!(parse_chunk_size(" 20 "), Some(32));
        assert_eq!(parse_chunk_size("5;ext=1"), Some(5));
        assert_eq!(parse_chunk_size(""), None);
        assert_eq!(parse_chunk_size("zz"), None);
        assert_eq!(parse_chunk_size("+5"), None);
        assert_eq!(parse_chunk_size("-5"), None);
        assert_eq!(parse_chunk_size("ffffffffffffffffffff"), None);
    }

    // ---- SSE line assembly ----

    #[test]
    fn heartbeats_and_comments_never_dispatch() {
        let mut parser = SseParser::new();
        assert_eq!(parser.feed(": heartbeat"), None);
        // A blank line without accumulated data dispatches nothing.
        assert_eq!(parser.feed(""), None);
        assert_eq!(parser.feed(": another comment"), None);
    }

    #[test]
    fn a_data_line_dispatches_on_the_following_blank_line() {
        let mut parser = SseParser::new();
        assert_eq!(parser.feed("data: hello"), None);
        assert_eq!(parser.feed(""), Some("hello".to_string()));
        // The dispatched event is cleared: another blank line is empty.
        assert_eq!(parser.feed(""), None);
    }

    #[test]
    fn multiple_data_lines_join_with_newlines() {
        let mut parser = SseParser::new();
        assert_eq!(parser.feed("data: one"), None);
        assert_eq!(parser.feed("data: two"), None);
        assert_eq!(parser.feed(""), Some("one\ntwo".to_string()));
    }

    #[test]
    fn one_leading_space_after_the_colon_is_framing() {
        let mut parser = SseParser::new();
        assert_eq!(parser.feed("data:  spaced"), None);
        assert_eq!(parser.feed(""), Some(" spaced".to_string()));
        // Without the space the value is taken literally.
        assert_eq!(parser.feed("data:tight"), None);
        assert_eq!(parser.feed(""), Some("tight".to_string()));
    }

    #[test]
    fn other_fields_are_skipped() {
        let mut parser = SseParser::new();
        assert_eq!(parser.feed("event: message"), None);
        assert_eq!(parser.feed("id: 42"), None);
        assert_eq!(parser.feed("retry: 1000"), None);
        assert_eq!(parser.feed("data: payload"), None);
        assert_eq!(parser.feed(""), Some("payload".to_string()));
    }
}