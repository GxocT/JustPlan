//! Listener lifecycle: synchronous bind, inline accept loop, wake-up stop.
//!
//! The runtime owns at most one [`ServerHandle`]. `start` binds in the
//! calling thread, so a busy or invalid port is reported to the caller
//! immediately instead of failing silently on a worker thread; `stop` sets a
//! flag and connects a throwaway stream to unblock `accept()` before joining.
//! A port change is stop-then-start under the runtime mutex. Imports `std`
//! and `serde_json` only.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::mcp::{ServerConfig, ToolHandler};

/// A bound listener plus the thread serving it.
pub(crate) struct ServerHandle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// The address the listener is bound to.
    #[allow(dead_code)]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Sets the stop flag, wakes the accept loop with a throwaway connection
    /// and joins the thread. Consuming `self` drops the listener exactly once.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        // The connect unblocks `accept()`; dropping the stream immediately
        // makes an in-flight `serve()` see EOF and return.
        drop(TcpStream::connect(self.addr));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Owns the single MCP listener. The mutex serialises start/stop/restart;
/// the accept thread never touches it, so `stop()` can join without a
/// deadlock. Managed state: `Send + Sync + 'static`.
#[derive(Default)]
pub(crate) struct McpRuntime {
    inner: Mutex<Option<ServerHandle>>,
}

impl McpRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `127.0.0.1:<config.port>` and starts serving on it. The bind
    /// happens in the calling thread, so a busy or invalid port is an `Err`
    /// here. Any previous listener is stopped first; this is also how a port
    /// change restarts the server. Returns the bound address (which differs
    /// from the requested one only when port `0` was requested).
    pub fn start(
        &self,
        config: &ServerConfig,
        handler: Arc<dyn ToolHandler>,
    ) -> Result<SocketAddr, String> {
        let mut inner = self.lock();
        if let Some(previous) = inner.take() {
            previous.stop();
        }
        let bind = SocketAddrV4::new(Ipv4Addr::LOCALHOST, config.port);
        let listener = TcpListener::bind(bind)
            .map_err(|e| format!("could not bind 127.0.0.1:{}: {e}", config.port))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("could not resolve the bound address: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        // Clone the config up front: `&ServerConfig` is itself `Clone`, so a
        // clone inside the closure would capture the borrowed reference.
        let owned_config = ServerConfig::clone(config);
        let thread = std::thread::Builder::new()
            .name("mcp-listener".to_string())
            .spawn(move || accept_loop(listener, thread_stop, handler, owned_config))
            .map_err(|e| format!("could not start the listener thread: {e}"))?;
        inner.replace(ServerHandle {
            addr,
            stop,
            thread: Some(thread),
        });
        Ok(addr)
    }

    /// Stops the listener if one is running; a no-op otherwise.
    pub fn stop(&self) {
        if let Some(handle) = self.lock().take() {
            handle.stop();
        }
    }

    /// Whether a listener is currently running.
    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    /// The bound address, when a listener is running.
    #[allow(dead_code)]
    pub fn addr(&self) -> Option<SocketAddr> {
        self.lock().as_ref().map(|handle| handle.addr)
    }

    /// A poisoned mutex still holds a consistent state here: the guard only
    /// guards listener ownership, and no panic path touches it mid-operation.
    fn lock(&self) -> MutexGuard<'_, Option<ServerHandle>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Accepts connections until the stop flag is set. Each connection is served
/// inline — one request per connection, no thread per connection — so a slow
/// client delays the next request only for the socket timeout.
fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    handler: Arc<dyn ToolHandler>,
    config: ServerConfig,
) {
    while !stop.load(Ordering::Acquire) {
        let Ok((mut stream, _)) = listener.accept() else {
            // The wake-up connect or a dead listener ends the loop; the stop
            // flag was already checked, so this is the failure path.
            break;
        };
        crate::mcp::http::serve(&mut stream, &handler, &config);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{RequestContext, ToolDefinition, ToolFailure, ToolOutput};
    use serde_json::json;
    use std::io::{Read, Write};

    /// A handler with one tool; the protocol layer answers `tools/list`
    /// without touching any application state.
    struct Echo;

    impl ToolHandler for Echo {
        fn list_tools(&self, _ctx: &RequestContext) -> Vec<ToolDefinition> {
            vec![ToolDefinition {
                name: "echo".to_string(),
                description: "Echoes its arguments".to_string(),
                input_schema: json!({ "type": "object" }),
                title: None,
                output_schema: None,
                annotations: None,
            }]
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

    fn config(port: u16) -> ServerConfig {
        ServerConfig {
            port,
            server_name: "test".to_string(),
            server_version: "0.0.0".to_string(),
            instructions: None,
        }
    }

    /// A fully valid `tools/list` request with the mirrored headers.
    fn tools_list_request() -> String {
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
        format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/list\r\n\r\n{}",
            body.len(),
            body
        )
    }

    /// One request over a real socket; the server closes after answering.
    fn round_trip(addr: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn a_real_socket_request_is_answered_then_the_port_is_rebound() {
        let runtime = McpRuntime::new();
        let addr = runtime
            .start(&config(0), Arc::new(Echo))
            .expect("ephemeral bind must succeed");
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert!(runtime.is_running());
        assert_eq!(runtime.addr(), Some(addr));

        let response = round_trip(addr, &tools_list_request());
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("Connection: close"), "{response}");
        assert!(response.contains("\"name\":\"echo\""), "{response}");

        runtime.stop();
        assert!(!runtime.is_running());
        assert_eq!(runtime.addr(), None);

        // The same port is free again: stop-then-start under the mutex.
        let rebound = runtime
            .start(&config(addr.port()), Arc::new(Echo))
            .expect("the stopped listener must release the port");
        assert_eq!(rebound.port(), addr.port());
        let response = round_trip(rebound, &tools_list_request());
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        runtime.stop();
    }

    #[test]
    fn a_busy_port_is_reported_to_the_caller_immediately() {
        let blocker =
            TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = blocker.local_addr().unwrap().port();

        let runtime = McpRuntime::new();
        let error = runtime
            .start(&config(port), Arc::new(Echo))
            .expect_err("a taken port must fail the synchronous bind");
        assert!(error.contains("could not bind"), "unexpected error: {error}");
        assert!(!runtime.is_running());
    }

    #[test]
    fn stop_without_a_listener_is_a_no_op() {
        McpRuntime::new().stop();
    }
}