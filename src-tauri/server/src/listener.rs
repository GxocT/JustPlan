//! The routed loopback listener: one port, three routes, one token.
//!
//! The accept loop follows the pattern proven by `McpRuntime` — thread per
//! connection, an in-flight registry, and a stop that joins everything — but
//! it lives here because authentication and routing must happen before the
//! MCP parser runs. Each connection's first bytes are buffered, the
//! `Authorization` header is checked, and `/mcp` is then handed to
//! `mcp::http::serve_buffered`, which replays the buffered bytes into the
//! untouched request parser. The accept socket is polled instead of woken
//! with a stray connection: stop never depends on the listener still being
//! able to accept, so a stop right after start costs one poll tick.
//!
//! `/api/health` is the only unauthenticated route: it is the client's
//! liveness probe and the version source, so it answers from memory and never
//! touches the database or the token.

use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use justplan_core::attachments::MAX_ATTACHMENT_BODY_BYTES;
use justplan_core::mcp::http::{
    self, ENDPOINT_PATH, MAX_BODY_BYTES, MAX_HEADER_BYTES, SOCKET_TIMEOUT,
};
use justplan_core::mcp::{ServerConfig, ToolHandler};

use crate::api;
use crate::state::ServerState;

/// The liveness probe: unauthenticated, version-bearing, data-free.
pub const HEALTH_PATH: &str = "/api/health";
/// Every client RPC operation lives under this prefix.
pub const API_PREFIX: &str = "/api/";

/// How much the router reads at a time while looking for the blank line that
/// ends the request head.
const HEAD_CHUNK: usize = 1024;

/// How long the accept loop sleeps between polls of the listening socket.
const ACCEPT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(5);

/// A bound listener, the thread accepting on it and the connection threads it
/// handed out. `stop` joins both the accept thread and every in-flight
/// connection, so a slow client cannot outlive the stop.
pub struct ServerHandle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    in_flight: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl ServerHandle {
    /// The address the listener is bound to (the requested port unless it was
    /// `0`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Sets the stop flag, then joins the accept thread and every connection
    /// thread. The listener is dropped exactly once, when the accept thread
    /// returns.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let handles =
            std::mem::take(&mut *self.in_flight.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in handles {
            let _ = handle.join();
        }
    }
}

/// Binds `127.0.0.1:<config.port>` and starts serving route-dispatched
/// requests. The bind happens in the calling thread, so a busy or invalid port
/// is an `Err` here.
pub fn start(
    config: &ServerConfig,
    handler: Arc<dyn ToolHandler>,
    token: String,
    state: Arc<ServerState>,
) -> Result<ServerHandle, String> {
    let bind = SocketAddrV4::new(Ipv4Addr::LOCALHOST, config.port);
    let listener = TcpListener::bind(bind)
        .map_err(|e| format!("could not bind 127.0.0.1:{}: {e}", config.port))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("could not resolve the bound address: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let in_flight: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let registry_for_thread = Arc::clone(&in_flight);
    let owned_config = ServerConfig::clone(config);
    let thread = std::thread::Builder::new()
        .name("justplan-listener".to_string())
        .spawn(move || {
            accept_loop(
                listener,
                thread_stop,
                handler,
                owned_config,
                token.into(),
                registry_for_thread,
                state,
            )
        })
        .map_err(|e| format!("could not start the listener thread: {e}"))?;
    Ok(ServerHandle {
        addr,
        stop,
        thread: Some(thread),
        in_flight,
    })
}

/// The listener owner used by the process: at most one handle, stop-then-start
/// under the mutex. Mirrors `McpRuntime`'s shape so the port-change path stays
/// a stop followed by a start.
#[derive(Default)]
pub struct Listener {
    inner: Mutex<Option<ServerHandle>>,
}

impl Listener {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(
        &self,
        config: &ServerConfig,
        handler: Arc<dyn ToolHandler>,
        token: String,
        state: Arc<ServerState>,
    ) -> Result<SocketAddr, String> {
        let mut inner = self.lock();
        if let Some(previous) = inner.take() {
            previous.stop();
        }
        let handle = start(config, handler, token, state)?;
        let addr = handle.addr();
        inner.replace(handle);
        Ok(addr)
    }

    pub fn stop(&self) {
        if let Some(handle) = self.lock().take() {
            handle.stop();
        }
    }

    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    fn lock(&self) -> MutexGuard<'_, Option<ServerHandle>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    handler: Arc<dyn ToolHandler>,
    config: ServerConfig,
    token: Arc<str>,
    in_flight: Arc<Mutex<Vec<JoinHandle<()>>>>,
    state: Arc<ServerState>,
) {
    // Non-blocking accept plus a short sleep: `stop` only sets the flag and
    // joins, so it never needs the listener to be able to accept.
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    while !stop.load(Ordering::Acquire) {
        let (mut stream, _) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
                continue;
            }
            Err(_) => break,
        };
        // Every connection is served in blocking mode whatever the listener
        // mode was; one request per connection.
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let connection_handler = Arc::clone(&handler);
        let connection_config = ServerConfig::clone(&config);
        let connection_token = Arc::clone(&token);
        let connection_state = Arc::clone(&state);
        let Ok(duplicate) = stream.try_clone() else {
            serve_connection(&mut stream, &handler, &config, &token, &state);
            continue;
        };
        let spawned = std::thread::Builder::new()
            .name("justplan-connection".to_string())
            .spawn(move || {
                let mut stream = duplicate;
                serve_connection(
                    &mut stream,
                    &connection_handler,
                    &connection_config,
                    &connection_token,
                    &connection_state,
                )
            });
        match spawned {
            Ok(handle) => {
                let mut registry = in_flight.lock().unwrap_or_else(|e| e.into_inner());
                registry.retain(|handle| !handle.is_finished());
                registry.push(handle);
            }
            Err(_) => serve_connection(&mut stream, &handler, &config, &token, &state),
        }
    }
}

/// One request on one connection: buffer the head, route it, answer, close.
fn serve_connection(
    stream: &mut TcpStream,
    handler: &Arc<dyn ToolHandler>,
    config: &ServerConfig,
    token: &str,
    state: &ServerState,
) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let buffered = match read_head(stream) {
        Ok(buffered) => buffered,
        // A wake-up connection, a dead peer or a timeout: nothing to answer.
        Err(HeadError::Io) => return,
        Err(HeadError::Malformed) => {
            let _ = http::write_response(stream, 400, None, &[], b"");
            return;
        }
    };
    let head = match RequestHead::parse(&buffered) {
        Ok(head) => head,
        Err(()) => {
            let _ = http::write_response(stream, 400, None, &[], b"");
            return;
        }
    };

    // Liveness is checked before auth and before any body is read.
    if head.path == HEALTH_PATH {
        respond_health(stream, &head);
        return;
    }

    if !head.is_authorized(token) {
        // Read the declared body away so closing does not reset the socket
        // before the 401 reaches the client. Bytes the head read already
        // carried are skipped, not waited for again.
        drain_body(stream, &head, &buffered);
        let _ = http::write_response(stream, 401, None, &[], b"");
        return;
    }

    if head.path == ENDPOINT_PATH {
        // The MCP transport re-parses the wire from the buffered head and the
        // stream, so its own validation and `Origin` rules still apply.
        http::serve_buffered(stream, &buffered, handler, config);
        return;
    }

    if head.path.starts_with(API_PREFIX) {
        let operation = head.path[API_PREFIX.len()..]
            .split('?')
            .next()
            .unwrap_or_default();
        if operation.is_empty() || operation.contains('/') {
            let (status, payload) = api::rejection(404, "unknown operation");
            let _ = http::write_response(stream, status, Some("application/json"), &[], &payload);
            return;
        }
        if head.method != "POST" {
            let _ = http::write_response(stream, 405, None, &[("Allow", "POST")], b"");
            return;
        }
        let (status, payload) = match read_body(stream, &head, &buffered, body_cap(operation)) {
            Ok(body) => api::handle(state, operation, &body),
            Err((status, message)) => api::rejection(status, &message),
        };
        let _ = http::write_response(stream, status, Some("application/json"), &[], &payload);
        return;
    }

    let _ = http::write_response(stream, 404, None, &[], b"");
}

fn respond_health(stream: &mut TcpStream, head: &RequestHead) {
    if head.method != "GET" {
        let _ = http::write_response(stream, 405, None, &[("Allow", "GET")], b"");
        return;
    }
    // Only liveness and the version: no planner data, no token.
    let body = serde_json::json!({
        "alive": true,
        "version": env!("CARGO_PKG_VERSION"),
    });
    let payload = serde_json::to_vec(&body).unwrap_or_default();
    let _ = http::write_response(stream, 200, Some("application/json"), &[], &payload);
}

fn drain_body(stream: &mut TcpStream, head: &RequestHead, buffered: &[u8]) {
    let Some(length) = head
        .header("Content-Length")
        .and_then(|value| value.parse::<usize>().ok())
    else {
        return;
    };
    if length == 0 || length > MAX_BODY_BYTES {
        return;
    }
    let buffered_body = head_end(buffered)
        .map(|end| buffered.len().saturating_sub(end))
        .unwrap_or(0);
    let remaining = length.saturating_sub(buffered_body);
    if remaining == 0 {
        return;
    }
    let mut limited = (&mut *stream).take(remaining as u64);
    let _ = std::io::copy(&mut limited, &mut std::io::sink());
}

/// The body cap for one API operation: the 2 MiB default everywhere, and the
/// attachment-derived cap on the two operations that carry image batches. The
/// cap comes from the same core constant the storage validation uses, so the
/// wire limit and the rule can never drift apart.
fn body_cap(operation: &str) -> usize {
    match operation {
        "task_add" | "task_attachment_add" => MAX_ATTACHMENT_BODY_BYTES,
        _ => MAX_BODY_BYTES,
    }
}

/// Reads the declared body for the API route. The bytes the head reader
/// already buffered are consumed first; anything past `Content-Length` is
/// ignored, because one request per connection is the only contract.
fn read_body(
    stream: &mut TcpStream,
    head: &RequestHead,
    buffered: &[u8],
    cap: usize,
) -> Result<Vec<u8>, (u16, String)> {
    let length = match head.header("Content-Length") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| (400, "invalid Content-Length".to_string()))?,
        None => 0,
    };
    if length > cap {
        return Err((413, "request body too large".to_string()));
    }
    let body_start = head_end(buffered).unwrap_or(buffered.len());
    let mut body: Vec<u8> = buffered.get(body_start..).unwrap_or_default().to_vec();
    if body.len() > length {
        body.truncate(length);
    }
    let mut remaining = length - body.len();
    let mut chunk = [0u8; HEAD_CHUNK];
    while remaining > 0 {
        let wanted = remaining.min(HEAD_CHUNK);
        let read = stream
            .read(&mut chunk[..wanted])
            .map_err(|_| (400, "could not read the request body".to_string()))?;
        if read == 0 {
            return Err((400, "the request body ended early".to_string()));
        }
        body.extend_from_slice(&chunk[..read]);
        remaining -= read;
    }
    Ok(body)
}

/// Why reading the head failed. `Io` covers EOF, a timeout and a closed peer;
/// none of them deserves a response.
#[derive(Debug, PartialEq, Eq)]
enum HeadError {
    Io,
    Malformed,
}

/// Reads until the blank line ends the head, returning everything that was
/// read. The buffer may include the first body bytes; they are replayed to the
/// parser with the head, never dropped.
fn read_head(stream: &mut TcpStream) -> Result<Vec<u8>, HeadError> {
    let mut buffered = Vec::new();
    let mut chunk = [0u8; HEAD_CHUNK];
    loop {
        let read = stream.read(&mut chunk).map_err(|_| HeadError::Io)?;
        if read == 0 {
            return Err(HeadError::Io);
        }
        buffered.extend_from_slice(&chunk[..read]);
        if head_end(&buffered).is_some() {
            return Ok(buffered);
        }
        if buffered.len() > MAX_HEADER_BYTES {
            return Err(HeadError::Malformed);
        }
    }
}

/// The index just past the blank line that ends the request head, for CRLF and
/// bare-LF heads alike.
fn head_end(buffered: &[u8]) -> Option<usize> {
    let crlf = buffered
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4);
    let lf = buffered
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| index + 2);
    match (crlf, lf) {
        (Some(crlf), Some(lf)) => Some(crlf.min(lf)),
        (crlf, lf) => crlf.or(lf),
    }
}

/// The request line and headers the router needs. The body is not touched.
struct RequestHead {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl RequestHead {
    fn parse(buffered: &[u8]) -> Result<Self, ()> {
        let text = std::str::from_utf8(buffered).map_err(|_| ())?;
        let mut lines = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        let request_line = lines.next().ok_or(())?;
        let mut parts = request_line.split(' ');
        let (method, path) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(method), Some(path), Some(version), None)
                if !method.is_empty()
                    && !path.is_empty()
                    && version.starts_with("HTTP/1.") =>
            {
                (method, path)
            }
            _ => return Err(()),
        };
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or(())?;
            let name = name.trim();
            if name.is_empty() {
                return Err(());
            }
            headers.push((name.to_string(), value.trim().to_string()));
        }
        Ok(Self {
            method: method.to_string(),
            path: path.to_string(),
            headers,
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn header_count(&self, name: &str) -> usize {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .count()
    }

    /// One `Authorization: Bearer <token>` exactly; a duplicated header is
    /// ambiguous and never authenticates.
    fn is_authorized(&self, token: &str) -> bool {
        if self.header_count("Authorization") != 1 {
            return false;
        }
        self.header("Authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|value| value == token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::mcp::{RequestContext, ToolDefinition, ToolFailure, ToolOutput};
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A handler with one tool; `tools/list` never touches application state.
    struct Echo;

    impl ToolHandler for Echo {
        fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
            Ok(vec![ToolDefinition {
                name: "echo".to_string(),
                description: "Echoes its arguments".to_string(),
                input_schema: json!({ "type": "object" }),
                title: None,
                output_schema: None,
                annotations: None,
            }])
        }

        fn call_tool(
            &self,
            name: &str,
            arguments: &serde_json::Value,
            _ctx: &RequestContext,
        ) -> Result<ToolOutput, ToolFailure> {
            Ok(ToolOutput {
                value: json!({ "echo": name, "arguments": arguments }),
            })
        }
    }

    /// Takes 200 ms per catalog read and counts completions, so a test can
    /// tell concurrent from serialized serving and whether a request had
    /// finished when `stop` returned.
    struct SlowCounting {
        calls: Arc<AtomicUsize>,
    }

    impl ToolHandler for SlowCounting {
        fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
            std::thread::sleep(std::time::Duration::from_millis(200));
            self.calls.fetch_add(1, Ordering::Release);
            Echo.list_tools(_ctx)
        }

        fn call_tool(
            &self,
            name: &str,
            arguments: &serde_json::Value,
            ctx: &RequestContext,
        ) -> Result<ToolOutput, ToolFailure> {
            Echo.call_tool(name, arguments, ctx)
        }
    }

    fn config(port: u16) -> ServerConfig {
        ServerConfig {
            port,
            server_name: "test".to_string(),
            server_version: "0.0.0".to_string(),
            instructions: None,
        }
    }

    /// A fresh server state the API route can answer from; the listener tests
    /// exercise MCP and auth, so an empty planner is enough.
    fn state() -> Arc<ServerState> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let tag = format!("listener-db-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let root = justplan_core::db::temp_dir(&tag);
        let db = Arc::new(
            crate::database::Database::open_at(&root.join(justplan_core::db::DB_FILE_NAME))
                .expect("the temporary database must open"),
        );
        Arc::new(ServerState::new(db, crate::state::Mode::Portable))
    }

    fn start_with(handler: Arc<dyn ToolHandler>) -> ServerHandle {
        start(&config(0), handler, TOKEN.to_string(), state())
            .expect("the ephemeral bind must succeed")
    }

    fn round_trip(addr: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn tools_list_request(authorization: Option<&str>) -> String {
        let body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        }))
        .unwrap();
        let auth = authorization
            .map(|value| format!("Authorization: {value}\r\n"))
            .unwrap_or_default();
        format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/list\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn a_request_without_a_token_is_rejected_with_401() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(handle.addr(), &tools_list_request(None));
        assert!(response.starts_with("HTTP/1.1 401 Unauthorized"), "{response}");
        assert!(!response.contains("\"echo\""), "{response}");
        handle.stop();
    }

    #[test]
    fn a_request_with_a_wrong_token_is_rejected_with_401() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(
            handle.addr(),
            &tools_list_request(Some("Bearer not-the-token")),
        );
        assert!(response.starts_with("HTTP/1.1 401 Unauthorized"), "{response}");
        handle.stop();
    }

    #[test]
    fn a_duplicated_authorization_header_never_authenticates() {
        let handle = start_with(Arc::new(Echo));
        let body = "{}";
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 2\r\n\r\n{body}"
        );
        let response = round_trip(handle.addr(), &raw);
        assert!(response.starts_with("HTTP/1.1 401 Unauthorized"), "{response}");
        handle.stop();
    }

    #[test]
    fn a_token_carrying_request_reaches_the_mcp_endpoint() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(
            handle.addr(),
            &tools_list_request(Some(&format!("Bearer {TOKEN}"))),
        );
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("\"name\":\"echo\""), "{response}");
        handle.stop();
    }

    #[test]
    fn the_health_probe_answers_without_a_token_and_leaks_nothing() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(
            handle.addr(),
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        // Exactly the liveness state and the version: no planner data, no
        // token, nothing that could grow into a data leak.
        let fields = payload.as_object().unwrap();
        assert_eq!(fields.len(), 2, "unexpected probe fields: {payload}");
        assert_eq!(payload["alive"], json!(true));
        assert_eq!(payload["version"], json!(env!("CARGO_PKG_VERSION")));
        assert!(!response.contains(TOKEN), "the probe leaked the token");
        assert!(!response.contains("planner"), "the probe leaked a path");
        handle.stop();
    }

    #[test]
    fn the_health_probe_refuses_other_methods() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(
            handle.addr(),
            "POST /api/health HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(
            response.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{response}"
        );
        assert!(response.contains("Allow: GET"), "{response}");
        handle.stop();
    }

    #[test]
    fn api_routes_require_the_token() {
        let handle = start_with(Arc::new(Echo));
        let denied = round_trip(
            handle.addr(),
            "POST /api/project_list HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(denied.starts_with("HTTP/1.1 401 Unauthorized"), "{denied}");

        // Authenticated: the operation runs against the listener's database.
        let allowed = round_trip(
            handle.addr(),
            &format!(
                "POST /api/project_list HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 2\r\n\r\n{{}}"
            ),
        );
        assert!(allowed.starts_with("HTTP/1.1 200 OK"), "{allowed}");
        assert!(allowed.ends_with("[]"), "{allowed}");
        handle.stop();
    }

    #[test]
    fn an_unknown_path_needs_the_token_before_it_is_404() {
        let handle = start_with(Arc::new(Echo));
        let denied = round_trip(handle.addr(), "GET /elsewhere HTTP/1.1\r\n\r\n");
        assert!(denied.starts_with("HTTP/1.1 401 Unauthorized"), "{denied}");
        let allowed = round_trip(
            handle.addr(),
            &format!("GET /elsewhere HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"),
        );
        assert!(allowed.starts_with("HTTP/1.1 404 Not Found"), "{allowed}");
        handle.stop();
    }

    #[test]
    fn a_malformed_request_line_is_rejected_with_400() {
        let handle = start_with(Arc::new(Echo));
        let response = round_trip(handle.addr(), "NOT-A-REQUEST\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 400 Bad Request"), "{response}");
        handle.stop();
    }

    #[test]
    fn two_connections_are_served_at_the_same_time() {
        let handle = start_with(Arc::new(SlowCounting {
            calls: Arc::new(AtomicUsize::new(0)),
        }));
        let addr = handle.addr();
        let started = std::time::Instant::now();
        let first = std::thread::spawn(move || {
            round_trip(addr, &tools_list_request(Some(&format!("Bearer {TOKEN}"))))
        });
        let second = std::thread::spawn(move || {
            round_trip(addr, &tools_list_request(Some(&format!("Bearer {TOKEN}"))))
        });
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
        assert!(second.starts_with("HTTP/1.1 200 OK"), "{second}");
        // Two 200 ms reads: serialized they would take at least 400 ms.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(380),
            "the connections were served serially: {:?}",
            started.elapsed()
        );
        handle.stop();
    }

    #[test]
    fn stop_joins_a_request_that_is_still_being_served() {
        let calls = Arc::new(AtomicUsize::new(0));
        let handle = start_with(Arc::new(SlowCounting {
            calls: Arc::clone(&calls),
        }));
        let addr = handle.addr();
        let client = std::thread::spawn(move || {
            round_trip(addr, &tools_list_request(Some(&format!("Bearer {TOKEN}"))))
        });
        // Let the request reach the server, then stop mid-flight.
        std::thread::sleep(std::time::Duration::from_millis(50));
        handle.stop();
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "stop returned before the in-flight request finished"
        );
        assert!(client.join().unwrap().starts_with("HTTP/1.1 200 OK"));
    }

    #[test]
    fn the_body_cap_is_per_operation() {
        let handle = start_with(Arc::new(Echo));
        let addr = handle.addr();

        // A normal operation still stops at the 2 MiB default: the cap is
        // checked against the declared length, so the head alone is enough
        // to trigger the 413 — and keeping the body unwritten keeps the
        // connection clean instead of resetting a mid-flight write.
        let response = round_trip(
            addr,
            &format!(
                "POST /api/project_list HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
                2 * 1024 * 1024 + 1
            ),
        );
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");

        // The array-carrying operations get the attachment-derived cap: a
        // 15 MiB body passes the cap and reaches the dispatch (rejected as
        // a malformed call, but not as oversized).
        let under = format!(r#"{{"pad":"{}"}}"#, "x".repeat(15 * 1024 * 1024));
        let response = round_trip(
            addr,
            &format!(
                "POST /api/task_add HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n{under}",
                under.len()
            ),
        );
        assert!(
            !response.starts_with("HTTP/1.1 413"),
            "a 15 MiB body must pass the task_add cap: {}",
            &response[..response.len().min(120)]
        );

        // The same operation over the cap is still rejected with 413, again
        // on the declared length alone.
        let response = round_trip(
            addr,
            &format!(
                "POST /api/task_attachment_add HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
                17 * 1024 * 1024
            ),
        );
        assert!(response.starts_with("HTTP/1.1 413"), "{response}");
        handle.stop();
    }

    #[test]
    fn a_busy_port_is_reported_to_the_caller_immediately() {
        let blocker = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = blocker.local_addr().unwrap().port();

        let error = match start(
            &config(port),
            Arc::new(Echo),
            TOKEN.to_string(),
            state(),
        ) {
            Ok(_) => panic!("a taken port must fail the synchronous bind"),
            Err(error) => error,
        };
        assert!(
            error.contains("could not bind"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn stop_releases_the_port_for_a_restart() {
        let listener = Listener::new();
        let addr = listener
            .start(&config(0), Arc::new(Echo), TOKEN.to_string(), state())
            .unwrap();
        assert!(listener.is_running());
        listener.stop();
        assert!(!listener.is_running());

        let rebound = listener
            .start(
                &config(addr.port()),
                Arc::new(Echo),
                TOKEN.to_string(),
                state(),
            )
            .expect("the stopped listener must release the port");
        assert_eq!(rebound.port(), addr.port());
        listener.stop();
    }
}
