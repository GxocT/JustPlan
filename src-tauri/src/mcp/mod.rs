//! Generic MCP v2 server: protocol, transport and runtime.
//!
//! This module is the future crate root. It imports only `std` and
//! `serde_json` (enforced by the boundary test in `lib.rs`), knows nothing
//! about JustPlan, Tauri or SQLite, and talks to applications through the
//! [`ToolHandler`] contract. Extracting it into a crate is a folder move plus
//! a visibility flip; nothing here may import application code.

pub(crate) mod http;
pub(crate) mod protocol;
pub(crate) mod runtime;

use serde_json::Value;

/// Listener settings plus the identity the server advertises. The endpoint
/// path, protocol revision and all wire constants live in the transport
/// layer, not here.
#[derive(Clone, Debug)]
pub(crate) struct ServerConfig {
    /// TCP port to bind on the loopback interface.
    pub port: u16,
    /// Server name advertised in `_meta.serverInfo` on every result.
    pub server_name: String,
    /// Server version advertised in `_meta.serverInfo` on every result.
    pub server_version: String,
    /// Natural-language guidance for the model, advertised by `server/discover`;
    /// omitted from the result when `None`.
    pub instructions: Option<String>,
}

impl ServerConfig {
    /// The endpoint URL shown in settings and handed to agent clients.
    pub fn endpoint(&self) -> String {
        format!(
            "http://127.0.0.1:{}{}",
            self.port,
            crate::mcp::http::ENDPOINT_PATH
        )
    }
}

/// Per-request caller metadata. Revision 2026-07-28 delivers the protocol
/// version, identity and capabilities on every request, so the contract
/// carries them from the start. The JustPlan adapter ignores them for now;
/// a future consumer may vary behavior by authorization.
#[allow(dead_code)]
pub(crate) struct RequestContext {
    /// Protocol version declared by the client for this request.
    pub protocol_version: String,
    /// Optional `clientInfo` object from `_meta`.
    pub client_info: Option<Value>,
    /// The `clientCapabilities` object from `_meta`.
    pub client_capabilities: Value,
}

/// One catalog entry as it appears in `tools/list`. The optional fields are
/// emitted only when the handler provides them, so a minimal catalog stays a
/// valid `tools/list` result.
#[derive(Clone, Debug)]
pub(crate) struct ToolDefinition {
    pub name: String,
    pub description: String,
    /// JSON Schema 2020-12 object schema for the tool arguments.
    pub input_schema: Value,
    /// Human-readable display name; clients prefer it over `name`.
    pub title: Option<String>,
    /// JSON Schema 2020-12 object schema for `structuredContent`.
    pub output_schema: Option<Value>,
    /// Behavior hints (`readOnlyHint` & co.) exactly as they travel on the
    /// wire; a JSON object, not a typed struct, to stay content-agnostic.
    pub annotations: Option<Value>,
}

/// The structured payload of a successful tool call.
#[derive(Clone, Debug)]
pub(crate) struct ToolOutput {
    /// Machine-readable result; serialized into both `structuredContent`
    /// and the duplicated text block.
    pub value: Value,
}

/// A tool-level failure: invalid arguments, a missing entity or a violated
/// business rule. Rendered as `isError: true`, never as a JSON-RPC error.
#[derive(Clone, Debug)]
pub(crate) struct ToolFailure {
    pub message: String,
}

/// The application's surface: which tools exist and how they run. The
/// protocol layer scans [`ToolHandler::list_tools`] before every `tools/call`
/// so unknown-tool detection cannot be forgotten by an adapter. Building the
/// catalog can fail — reading the status rows is part of it — and the
/// protocol layer renders that failure as a JSON-RPC error instead of
/// answering with a partial, empty or degraded catalog.
pub(crate) trait ToolHandler: Send + Sync + 'static {
    fn list_tools(&self, ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure>;

    fn call_tool(
        &self,
        name: &str,
        arguments: &Value,
        ctx: &RequestContext,
    ) -> Result<ToolOutput, ToolFailure>;
}

pub(crate) use runtime::McpRuntime;
// Part of the extraction facade; consumed once the crate boundary exists.
#[allow(unused_imports)]
pub(crate) use runtime::ServerHandle;
