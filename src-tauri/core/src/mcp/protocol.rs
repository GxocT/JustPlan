//! JSON-RPC protocol layer for MCP revision 2026-07-28.
//!
//! Handles one accepted request: envelope parsing, the per-request `_meta`
//! rules, the mirrored-header checks and the three methods this revision
//! mandates (`server/discover`, `tools/list`, `tools/call`). It knows nothing
//! about HTTP framing or the application; the future stdio transport could
//! reuse it unchanged. Imports `serde_json` only.

use serde_json::{Map, Value, json};

use crate::mcp::http::HttpRequest;
use crate::mcp::{RequestContext, ServerConfig, ToolHandler};

/// The only protocol revision this server speaks.
pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

/// `_meta` keys required on every request.
const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// Optional `_meta` key carrying client identity.
const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
/// `_meta` key carrying server identity in every result.
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC 2.0 standard error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
/// Internal server error: the tool catalog could not be built. Reported
/// instead of a partial, empty or degraded tool list.
const INTERNAL_ERROR: i64 = -32603;
/// Mirrored-header validation failure (protocol version, method, tool name).
const HEADER_MISMATCH: i64 = -32020;
/// Protocol revision not supported.
const VERSION_NOT_SUPPORTED: i64 = -32022;

/// Cache hints: the catalog is static for a given build, so results may be
/// cached publicly for an hour.
const CACHE_TTL_MS: u64 = 3_600_000;
const CACHE_SCOPE: &str = "public";

/// Handles one accepted request and returns the HTTP status plus the
/// JSON-RPC response body. The request `id` is echoed exactly whenever it
/// could be determined.
pub(crate) fn handle_request(
    handler: &dyn ToolHandler,
    config: &ServerConfig,
    req: &HttpRequest,
) -> (u16, Value) {
    // Envelope: parse, object shape, jsonrpc version, method, id.
    let parsed: Value = match serde_json::from_slice(&req.body) {
        Ok(value) => value,
        Err(_) => {
            return rpc_error(
                400,
                Value::Null,
                PARSE_ERROR,
                "request body is not valid JSON",
                None,
            );
        }
    };
    if parsed.is_array() {
        return rpc_error(
            400,
            Value::Null,
            INVALID_REQUEST,
            "batch requests are not supported",
            None,
        );
    }
    let body = match parsed.as_object() {
        Some(body) => body,
        None => {
            return rpc_error(
                400,
                Value::Null,
                INVALID_REQUEST,
                "request must be a JSON object",
                None,
            );
        }
    };
    if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(
            400,
            echo_id(body),
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
            None,
        );
    }
    let method = match body.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            return rpc_error(
                400,
                echo_id(body),
                INVALID_REQUEST,
                "method must be a string",
                None,
            );
        }
    };
    // This revision defines no client-to-server notifications: a request
    // without `id` is rejected, and `id: null` is not a valid id.
    match body.get("id") {
        None => {
            return rpc_error(
                400,
                Value::Null,
                INVALID_REQUEST,
                "this revision defines no notifications; every request needs an id",
                None,
            );
        }
        Some(id) if id.is_string() || id.is_number() => {}
        Some(_) => {
            return rpc_error(
                400,
                echo_id(body),
                INVALID_REQUEST,
                "id must be a string or a number",
                None,
            );
        }
    }
    let id = echo_id(body);

    // Legacy clients get an actionable rejection instead of a metadata error.
    // The legacy handshake carries its revision in `params.protocolVersion`;
    // the error schema requires it echoed as `data.requested`.
    if method == "initialize" {
        let requested = body
            .get("params")
            .and_then(|params| params.get("protocolVersion"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        return rpc_error(
            400,
            id,
            VERSION_NOT_SUPPORTED,
            &format!(
                "initialize is not part of protocol revision {PROTOCOL_VERSION}; \
                 this server is stateless and speaks {PROTOCOL_VERSION} only"
            ),
            Some(json!({
                "supported": [PROTOCOL_VERSION],
                "requested": requested,
            })),
        );
    }

    // Per-request metadata: both keys are mandatory on every request. The
    // revision's wire format carries `_meta` inside `params` — that is where
    // real clients (e.g. the OpenCode SDK) put it — so `params._meta` wins;
    // a top-level `_meta` is accepted as a fallback.
    let meta = body
        .get("params")
        .and_then(Value::as_object)
        .and_then(|params| params.get("_meta"))
        .or_else(|| body.get("_meta"))
        .and_then(Value::as_object);
    let meta = match meta {
        Some(meta) => meta,
        None => {
            return rpc_error(
                400,
                id,
                INVALID_PARAMS,
                &format!(
                    "request must carry _meta with {META_PROTOCOL_VERSION} and \
                     {META_CLIENT_CAPABILITIES}"
                ),
                None,
            );
        }
    };
    let meta_version = match meta.get(META_PROTOCOL_VERSION).and_then(Value::as_str) {
        Some(version) => version,
        None => {
            return rpc_error(
                400,
                id.clone(),
                INVALID_PARAMS,
                &format!("missing {META_PROTOCOL_VERSION} in _meta"),
                None,
            );
        }
    };
    let client_capabilities = match meta.get(META_CLIENT_CAPABILITIES) {
        Some(Value::Object(_)) => meta[META_CLIENT_CAPABILITIES].clone(),
        _ => {
            return rpc_error(
                400,
                id.clone(),
                INVALID_PARAMS,
                &format!("missing or invalid {META_CLIENT_CAPABILITIES} in _meta"),
                None,
            );
        }
    };
    let client_info = meta.get(META_CLIENT_INFO).cloned();

    // Mirrored protocol-version header: present, equal to `_meta`, and the
    // revision this server supports.
    let header_version = match req.protocol_version() {
        Some(version) => version,
        None => {
            return rpc_error(
                400,
                id.clone(),
                HEADER_MISMATCH,
                "missing MCP-Protocol-Version header",
                None,
            );
        }
    };
    if header_version != meta_version {
        return rpc_error(
            400,
            id.clone(),
            HEADER_MISMATCH,
            "MCP-Protocol-Version header does not match the _meta protocolVersion",
            None,
        );
    }
    if meta_version != PROTOCOL_VERSION {
        return rpc_error(
            400,
            id.clone(),
            VERSION_NOT_SUPPORTED,
            &format!("protocol version {meta_version} is not supported"),
            Some(json!({
                "supported": [PROTOCOL_VERSION],
                "requested": meta_version,
            })),
        );
    }

    // Mirrored method header.
    match req.method_name() {
        Some(name) if name == method => {}
        Some(_) => {
            return rpc_error(
                400,
                id.clone(),
                HEADER_MISMATCH,
                "Mcp-Method header does not match the request method",
                None,
            );
        }
        None => {
            return rpc_error(
                400,
                id.clone(),
                HEADER_MISMATCH,
                "missing Mcp-Method header",
                None,
            );
        }
    }

    // Mirrored tool name for `tools/call`, decoded from the Base64-sentinel
    // form before comparison.
    if method == "tools/call" {
        let header_name = match req.tool_name() {
            Some(Ok(name)) => name,
            Some(Err(())) => {
                return rpc_error(
                    400,
                    id.clone(),
                    HEADER_MISMATCH,
                    "Mcp-Name header is not valid",
                    None,
                );
            }
            None => {
                return rpc_error(
                    400,
                    id.clone(),
                    HEADER_MISMATCH,
                    "missing Mcp-Name header for tools/call",
                    None,
                );
            }
        };
        let param_name = body
            .get("params")
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str);
        if param_name != Some(header_name.as_str()) {
            return rpc_error(
                400,
                id.clone(),
                HEADER_MISMATCH,
                "Mcp-Name header does not match params.name",
                None,
            );
        }
    }

    let ctx = RequestContext {
        protocol_version: meta_version.to_string(),
        client_info,
        client_capabilities,
    };
    match method {
        "server/discover" => rpc_result(id, discover_result(config)),
        "tools/list" => {
            // The catalog always fits one page and the server never issues
            // cursors, so any cursor is a client mistake worth naming.
            if has_cursor(body.get("params")) {
                return rpc_error(
                    400,
                    id,
                    INVALID_PARAMS,
                    "tools/list does not paginate; the result is always one complete page",
                    None,
                );
            }
            tools_list_result(handler, config, &ctx, id)
        }
        "tools/call" => call_tool(handler, config, &ctx, id, body.get("params")),
        _ => rpc_error(
            404,
            id,
            METHOD_NOT_FOUND,
            &format!("unknown method {method}"),
            None,
        ),
    }
}

/// The request `id` for error responses: echoed exactly when present,
/// `null` otherwise.
fn echo_id(body: &Map<String, Value>) -> Value {
    body.get("id").cloned().unwrap_or(Value::Null)
}

/// Whether `params` carries a `cursor` key, whatever its value.
fn has_cursor(params: Option<&Value>) -> bool {
    params
        .and_then(Value::as_object)
        .is_some_and(|params| params.contains_key("cursor"))
}

fn rpc_result(id: Value, result: Value) -> (u16, Value) {
    (200, json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn rpc_error(
    status: u16,
    id: Value,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> (u16, Value) {
    let error = match data {
        Some(data) => json!({ "code": code, "message": message, "data": data }),
        None => json!({ "code": code, "message": message }),
    };
    (
        status,
        json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    )
}

/// The `_meta` object carrying server identity in every result.
fn server_info_meta(config: &ServerConfig) -> Value {
    let mut meta = Map::new();
    meta.insert(
        META_SERVER_INFO.to_string(),
        json!({ "name": config.server_name, "version": config.server_version }),
    );
    Value::Object(meta)
}

fn discover_result(config: &ServerConfig) -> Value {
    let mut result = Map::new();
    result.insert("resultType".to_string(), json!("complete"));
    result.insert("supportedVersions".to_string(), json!([PROTOCOL_VERSION]));
    result.insert(
        "capabilities".to_string(),
        json!({
            "tools": { "listChanged": false }
        }),
    );
    // Identity lives only here: DiscoverResult defines no top-level
    // `serverInfo` field.
    result.insert("_meta".to_string(), server_info_meta(config));
    if let Some(instructions) = &config.instructions {
        result.insert("instructions".to_string(), json!(instructions));
    }
    result.insert("ttlMs".to_string(), json!(CACHE_TTL_MS));
    result.insert("cacheScope".to_string(), json!(CACHE_SCOPE));
    Value::Object(result)
}

fn tools_list_result(
    handler: &dyn ToolHandler,
    config: &ServerConfig,
    ctx: &RequestContext,
    id: Value,
) -> (u16, Value) {
    // The catalog order is whatever the handler returns, unchanged: stable
    // for a given build and identical across calls. A catalog that cannot be
    // built is a protocol error: no partial, empty or degraded tool list is
    // ever answered.
    let tools = match handler.list_tools(ctx) {
        Ok(tools) => tools,
        Err(failure) => {
            return rpc_error(500, id, INTERNAL_ERROR, &failure.message, None);
        }
    };
    let tools: Vec<Value> = tools
        .into_iter()
        .map(|tool| {
            let mut entry = Map::new();
            entry.insert("name".to_string(), json!(tool.name));
            entry.insert("description".to_string(), json!(tool.description));
            if let Some(title) = &tool.title {
                entry.insert("title".to_string(), json!(title));
            }
            entry.insert("inputSchema".to_string(), tool.input_schema);
            if let Some(output_schema) = &tool.output_schema {
                entry.insert("outputSchema".to_string(), output_schema.clone());
            }
            if let Some(annotations) = &tool.annotations {
                entry.insert("annotations".to_string(), annotations.clone());
            }
            Value::Object(entry)
        })
        .collect();
    rpc_result(
        id,
        json!({
            "resultType": "complete",
            "ttlMs": CACHE_TTL_MS,
            "cacheScope": CACHE_SCOPE,
            "tools": tools,
            "_meta": server_info_meta(config),
        }),
    )
}

fn call_tool(
    handler: &dyn ToolHandler,
    config: &ServerConfig,
    ctx: &RequestContext,
    id: Value,
    params: Option<&Value>,
) -> (u16, Value) {
    let params = match params.and_then(Value::as_object) {
        Some(params) => params,
        None => {
            return rpc_error(
                400,
                id,
                INVALID_PARAMS,
                "tools/call requires a params object",
                None,
            );
        }
    };
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Unknown tool: a protocol error, not a tool failure. The catalog scan
    // lives here so an adapter cannot forget it; a catalog that cannot be
    // built fails the same way `tools/list` fails, never a degraded scan.
    let tools = match handler.list_tools(ctx) {
        Ok(tools) => tools,
        Err(failure) => {
            return rpc_error(500, id, INTERNAL_ERROR, &failure.message, None);
        }
    };
    if !tools.iter().any(|tool| tool.name == name) {
        return rpc_error(
            400,
            id,
            INVALID_PARAMS,
            &format!("unknown tool {name}"),
            None,
        );
    }
    let arguments = match params.get("arguments") {
        None => json!({}),
        Some(value) if value.is_object() => value.clone(),
        Some(_) => return rpc_error(400, id, INVALID_PARAMS, "arguments must be an object", None),
    };

    match handler.call_tool(name, &arguments, ctx) {
        Ok(output) => {
            // The same JSON travels twice: as the machine-readable
            // `structuredContent` and as a text block for clients that only
            // read `content`.
            let text = serde_json::to_string(&output.value).unwrap_or_default();
            rpc_result(
                id,
                json!({
                    "resultType": "complete",
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": output.value,
                    "isError": false,
                    "_meta": server_info_meta(config),
                }),
            )
        }
        Err(failure) => rpc_result(
            id,
            json!({
                "resultType": "complete",
                "content": [{ "type": "text", "text": failure.message }],
                "isError": true,
                "_meta": server_info_meta(config),
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{ToolDefinition, ToolFailure, ToolOutput};
    use std::io::{BufReader, Cursor};

    struct FakeHandler {
        tools: Vec<ToolDefinition>,
        /// When set, the named tool fails with this message instead of
        /// succeeding.
        failure_for: Option<(&'static str, &'static str)>,
        /// When set, building the catalog fails with this message: the
        /// protocol layer must answer a JSON-RPC error, never a tool list.
        catalog_failure: Option<&'static str>,
    }

    impl FakeHandler {
        fn new() -> Self {
            Self {
                tools: vec![
                    ToolDefinition {
                        name: "project_list".to_string(),
                        description: "List projects".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        title: None,
                        output_schema: None,
                        annotations: None,
                    },
                    ToolDefinition {
                        name: "task_create".to_string(),
                        description: "Create a task".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        title: None,
                        output_schema: None,
                        annotations: None,
                    },
                ],
                failure_for: None,
                catalog_failure: None,
            }
        }

        fn failing(mut self, tool: &'static str, message: &'static str) -> Self {
            self.failure_for = Some((tool, message));
            self
        }

        fn failing_catalog(mut self, message: &'static str) -> Self {
            self.catalog_failure = Some(message);
            self
        }
    }

    impl ToolHandler for FakeHandler {
        fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
            match self.catalog_failure {
                Some(message) => Err(ToolFailure {
                    message: message.to_string(),
                }),
                None => Ok(self.tools.clone()),
            }
        }

        fn call_tool(
            &self,
            name: &str,
            _arguments: &Value,
            _ctx: &RequestContext,
        ) -> Result<ToolOutput, ToolFailure> {
            if let Some((tool, message)) = &self.failure_for
                && *tool == name
            {
                return Err(ToolFailure {
                    message: (*message).to_string(),
                });
            }
            Ok(ToolOutput {
                value: json!({ "echo": name }),
            })
        }
    }

    fn config() -> ServerConfig {
        ServerConfig {
            port: 47821,
            server_name: "justplan".to_string(),
            server_version: "0.2.0".to_string(),
            instructions: Some("Lists the projects.".to_string()),
        }
    }

    /// A request body for `method` with fully valid per-request metadata.
    fn body_for(method: &str, id: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        })
    }

    /// The mirrored headers of a fully valid request; `tool` adds `Mcp-Name`.
    fn headers(method: &str, tool: Option<&str>) -> Vec<(String, String)> {
        let mut headers = vec![
            (
                "MCP-Protocol-Version".to_string(),
                PROTOCOL_VERSION.to_string(),
            ),
            ("Mcp-Method".to_string(), method.to_string()),
        ];
        if let Some(tool) = tool {
            headers.push(("Mcp-Name".to_string(), tool.to_string()));
        }
        headers
    }

    fn call(handler: &FakeHandler, body: &Value, headers: &[(String, String)]) -> (u16, Value) {
        call_with(&config(), handler, body, headers)
    }

    /// The same request against an explicit config, for the tests that vary
    /// the advertised server identity or instructions.
    fn call_with(
        config: &ServerConfig,
        handler: &FakeHandler,
        body: &Value,
        headers: &[(String, String)],
    ) -> (u16, Value) {
        let text = serde_json::to_string(body).unwrap();
        let mut raw = String::from("POST /mcp HTTP/1.1\r\n");
        for (name, value) in headers {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        raw.push_str(&format!("Content-Length: {}\r\n\r\n{}", text.len(), text));
        let mut reader = BufReader::new(Cursor::new(raw.into_bytes()));
        let req = crate::mcp::http::read_request(&mut reader).unwrap();
        handle_request(handler, config, &req)
    }

    fn error_code(body: &Value) -> i64 {
        body["error"]["code"].as_i64().unwrap()
    }

    #[test]
    fn invalid_json_is_a_parse_error_with_a_null_id() {
        let mut reader = BufReader::new(Cursor::new(
            b"POST /mcp HTTP/1.1\r\nContent-Length: 5\r\n\r\n{bad}".to_vec(),
        ));
        let req = crate::mcp::http::read_request(&mut reader).unwrap();
        let (status, body) = handle_request(&FakeHandler::new(), &config(), &req);
        assert_eq!(status, 400);
        assert_eq!(error_code(&body), PARSE_ERROR);
        assert_eq!(body["id"], Value::Null);
    }

    #[test]
    fn arrays_and_non_objects_are_rejected_as_invalid_requests() {
        for body in [
            json!([{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}]),
            json!("hi"),
            json!(42),
        ] {
            let (status, body) = call(&FakeHandler::new(), &body, &headers("tools/list", None));
            assert_eq!(status, 400);
            assert_eq!(error_code(&body), INVALID_REQUEST);
        }
    }

    #[test]
    fn a_wrong_jsonrpc_version_or_missing_method_is_rejected() {
        let mut body = body_for("tools/list", json!(1));
        body["jsonrpc"] = json!("1.0");
        let (status, body) = call(&FakeHandler::new(), &body, &headers("tools/list", None));
        assert_eq!((status, error_code(&body)), (400, INVALID_REQUEST));

        let mut body = body_for("tools/list", json!(1));
        body.as_object_mut().unwrap().remove("method");
        let (status, body) = call(&FakeHandler::new(), &body, &headers("tools/list", None));
        assert_eq!((status, error_code(&body)), (400, INVALID_REQUEST));
    }

    #[test]
    fn a_null_or_missing_id_is_rejected_and_valid_ids_are_echoed_exactly() {
        let method = "server/discover";
        // `id: null` is not a valid id.
        let body = body_for(method, Value::Null);
        let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!((status, error_code(&body)), (400, INVALID_REQUEST));
        // A missing id is a notification: this revision defines none.
        let mut body = body_for(method, json!(1));
        body.as_object_mut().unwrap().remove("id");
        let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!((status, error_code(&body)), (400, INVALID_REQUEST));
        // Valid ids are echoed exactly, including non-integer numbers.
        for id in [json!(42), json!("abc"), json!(1.5)] {
            let body = body_for(method, id.clone());
            let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
            assert_eq!(status, 200);
            assert_eq!(body["id"], id);
        }
    }

    #[test]
    fn initialize_is_rejected_naming_the_supported_revision() {
        let method = "initialize";
        let body = body_for(method, json!(1));
        let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!(status, 400);
        assert_eq!(error_code(&body), VERSION_NOT_SUPPORTED);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains(PROTOCOL_VERSION)
        );
        // The error schema requires `data.requested`; the legacy handshake
        // carries it in `params.protocolVersion`.
        let legacy = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": { "protocolVersion": "2025-11-25" },
        });
        let (status, body) = call(&FakeHandler::new(), &legacy, &headers(method, None));
        assert_eq!((status, error_code(&body)), (400, VERSION_NOT_SUPPORTED));
        assert_eq!(body["error"]["data"]["requested"], json!("2025-11-25"));
        assert_eq!(
            body["error"]["data"]["supported"],
            json!([PROTOCOL_VERSION])
        );
        // The special case wins even when `_meta` is missing entirely.
        let bare = json!({ "jsonrpc": "2.0", "id": 1, "method": method });
        let (status, body) = call(&FakeHandler::new(), &bare, &headers(method, None));
        assert_eq!((status, error_code(&body)), (400, VERSION_NOT_SUPPORTED));
        assert_eq!(body["error"]["data"]["requested"], json!(""));
    }

    #[test]
    fn missing_meta_fields_are_invalid_params() {
        let method = "server/discover";
        let mut body = body_for(method, json!(1));
        body.as_object_mut().unwrap().remove("_meta");
        assert_eq!(
            error_code(&call(&FakeHandler::new(), &body, &headers(method, None)).1),
            INVALID_PARAMS
        );

        let mut body = body_for(method, json!(1));
        body["_meta"]
            .as_object_mut()
            .unwrap()
            .remove("io.modelcontextprotocol/protocolVersion");
        assert_eq!(
            error_code(&call(&FakeHandler::new(), &body, &headers(method, None)).1),
            INVALID_PARAMS
        );

        let mut body = body_for(method, json!(1));
        body["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!("none");
        assert_eq!(
            error_code(&call(&FakeHandler::new(), &body, &headers(method, None)).1),
            INVALID_PARAMS
        );
    }

    #[test]
    fn meta_inside_params_is_the_wire_format_and_wins_over_the_top_level() {
        // The OpenCode SDK carries `_meta` inside `params` on every request,
        // including the `server/discover` probe. That shape must succeed.
        let method = "server/discover";
        let probe = json!({
            "jsonrpc": "2.0",
            "id": "server-discover-probe-1",
            "method": method,
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientInfo": { "name": "opencode", "version": "2.4.6" },
                    "io.modelcontextprotocol/clientCapabilities": {
                        "elicitation": { "form": {}, "url": {} },
                        "roots": {},
                    },
                },
            },
        });
        let (status, resp) = call(&FakeHandler::new(), &probe, &headers(method, None));
        assert_eq!(status, 200);
        assert_eq!(resp["id"], json!("server-discover-probe-1"));
        assert_eq!(
            resp["result"]["supportedVersions"],
            json!([PROTOCOL_VERSION])
        );

        // `params._meta` wins when both locations are present.
        let mut both = body_for(method, json!(1));
        both["params"] = json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": { "roots": {} },
            },
        });
        both["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!("none");
        let (status, _) = call(&FakeHandler::new(), &both, &headers(method, None));
        assert_eq!(status, 200);

        // A `params` object without `_meta` still falls back to the top level.
        let mut fallback = body_for(method, json!(1));
        fallback["params"] = json!({ "unrelated": true });
        let (status, _) = call(&FakeHandler::new(), &fallback, &headers(method, None));
        assert_eq!(status, 200);
    }

    #[test]
    fn the_version_header_must_be_present_match_and_supported() {
        let method = "server/discover";
        let body = body_for(method, json!(1));
        // Missing header.
        let (status, resp) = call(
            &FakeHandler::new(),
            &body,
            &[("Mcp-Method".to_string(), method.to_string())],
        );
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
        // Mismatched header.
        let mismatch = [
            ("MCP-Protocol-Version".to_string(), "2025-03-26".to_string()),
            ("Mcp-Method".to_string(), method.to_string()),
        ];
        let (status, resp) = call(&FakeHandler::new(), &body, &mismatch);
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
        // Unsupported but consistent version.
        let mut both = body_for(method, json!(1));
        both["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-03-26");
        let (status, body) = call(&FakeHandler::new(), &both, &mismatch);
        assert_eq!((status, error_code(&body)), (400, VERSION_NOT_SUPPORTED));
        assert_eq!(
            body["error"]["data"]["supported"],
            json!([PROTOCOL_VERSION])
        );
        assert_eq!(body["error"]["data"]["requested"], json!("2025-03-26"));
    }

    #[test]
    fn the_method_header_must_be_present_and_match() {
        let body = body_for("tools/list", json!(1));
        let only_version = [(
            "MCP-Protocol-Version".to_string(),
            PROTOCOL_VERSION.to_string(),
        )];
        let (status, resp) = call(&FakeHandler::new(), &body, &only_version);
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
        let mismatch = [
            (
                "MCP-Protocol-Version".to_string(),
                PROTOCOL_VERSION.to_string(),
            ),
            ("Mcp-Method".to_string(), "server/discover".to_string()),
        ];
        let (status, resp) = call(&FakeHandler::new(), &body, &mismatch);
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
    }

    #[test]
    fn tools_call_requires_a_matching_mcp_name_header() {
        let method = "tools/call";
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": { "name": "project_list", "arguments": {} },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        });
        let base = [
            (
                "MCP-Protocol-Version".to_string(),
                PROTOCOL_VERSION.to_string(),
            ),
            ("Mcp-Method".to_string(), method.to_string()),
        ];
        // Missing header.
        let (status, resp) = call(&FakeHandler::new(), &body, &base);
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
        // Mismatched name.
        let mismatch = [
            (
                "MCP-Protocol-Version".to_string(),
                PROTOCOL_VERSION.to_string(),
            ),
            ("Mcp-Method".to_string(), method.to_string()),
            ("Mcp-Name".to_string(), "task_create".to_string()),
        ];
        let (status, resp) = call(&FakeHandler::new(), &body, &mismatch);
        assert_eq!((status, error_code(&resp)), (400, HEADER_MISMATCH));
        // The Base64-sentinel form decodes before comparison.
        let sentinel = [
            (
                "MCP-Protocol-Version".to_string(),
                PROTOCOL_VERSION.to_string(),
            ),
            ("Mcp-Method".to_string(), method.to_string()),
            (
                "Mcp-Name".to_string(),
                "=?base64?cHJvamVjdF9saXN0?=".to_string(),
            ),
        ];
        let (status, body) = call(&FakeHandler::new(), &body, &sentinel);
        assert_eq!(status, 200);
        assert_eq!(
            body["result"]["structuredContent"],
            json!({ "echo": "project_list" })
        );
    }

    #[test]
    fn unknown_methods_get_404_method_not_found() {
        let method = "resources/list";
        let body = body_for(method, json!(1));
        let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!(status, 404);
        assert_eq!(error_code(&body), METHOD_NOT_FOUND);
    }

    #[test]
    fn tools_list_rejects_any_cursor_and_accepts_a_plain_list() {
        let method = "tools/list";
        let headers = headers(method, None);
        for cursor in [json!("page-2"), Value::Null] {
            let mut body = body_for(method, json!(1));
            body["params"] = json!({ "cursor": cursor, "_meta": body["_meta"] });
            let (status, body) = call(&FakeHandler::new(), &body, &headers);
            assert_eq!(status, 400, "cursor {cursor} was accepted");
            assert_eq!(error_code(&body), INVALID_PARAMS);
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("does not paginate")
            );
        }
        // No params at all, and params without a cursor, list unchanged.
        for params in [None, Some(json!({ "limit": 5 }))] {
            let mut body = body_for(method, json!(2));
            if let Some(params) = params {
                body["params"] = params;
            }
            let (status, body) = call(&FakeHandler::new(), &body, &headers);
            assert_eq!(status, 200);
            assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 2);
        }
    }

    #[test]
    fn a_fully_valid_request_is_answered() {
        let method = "server/discover";
        let body = body_for(method, json!(1));
        let (status, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!(status, 200);
        assert_eq!(body["jsonrpc"], json!("2.0"));
        assert_eq!(body["id"], json!(1));
        assert!(body.get("error").is_none());
        assert!(body.get("result").is_some());
    }

    #[test]
    fn discover_reports_versions_capabilities_and_cache_fields() {
        let method = "server/discover";
        let body = body_for(method, json!(1));
        let (_, body) = call(&FakeHandler::new(), &body, &headers(method, None));
        let result = &body["result"];
        assert_eq!(result["resultType"], json!("complete"));
        assert_eq!(result["supportedVersions"], json!([PROTOCOL_VERSION]));
        assert!(result["capabilities"]["tools"].is_object());
        // No top-level `serverInfo`: identity is `_meta`-only.
        assert!(result.get("serverInfo").is_none());
        assert!(result["ttlMs"].as_u64().unwrap() > 0);
        assert_eq!(result["cacheScope"], json!("public"));
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            json!("justplan")
        );
    }

    #[test]
    fn discover_carries_instructions_only_when_the_config_provides_them() {
        let method = "server/discover";
        let body = body_for(method, json!(1));
        let (_, with) = call(&FakeHandler::new(), &body, &headers(method, None));
        assert_eq!(with["result"]["instructions"], json!("Lists the projects."));

        let mut silent = config();
        silent.instructions = None;
        let (_, without) = call_with(&silent, &FakeHandler::new(), &body, &headers(method, None));
        assert!(without["result"].get("instructions").is_none());
    }

    #[test]
    fn tools_list_is_deterministic_and_complete() {
        let method = "tools/list";
        let handler = FakeHandler::new();
        let body = body_for(method, json!(1));
        let (_, first) = call(&handler, &body, &headers(method, None));
        let (_, second) = call(&handler, &body, &headers(method, None));
        assert_eq!(first["result"]["tools"], second["result"]["tools"]);
        let tools = first["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], json!("project_list"));
        assert_eq!(tools[1]["name"], json!("task_create"));
        for tool in tools {
            assert!(!tool["description"].as_str().unwrap().is_empty());
            assert_eq!(tool["inputSchema"]["type"], json!("object"));
        }
        assert_eq!(first["result"]["resultType"], json!("complete"));
        assert!(first["result"]["ttlMs"].as_u64().unwrap() > 0);
        assert_eq!(first["result"]["cacheScope"], json!("public"));
    }

    #[test]
    fn a_catalog_build_failure_is_a_protocol_error_without_a_tool_array() {
        let handler = FakeHandler::new().failing_catalog("status rows are unreadable");
        // `tools/list`: the error names the failure and carries no tools.
        let (status, body) = call(
            &handler,
            &body_for("tools/list", json!(1)),
            &headers("tools/list", None),
        );
        assert_eq!(status, 500);
        assert_eq!(error_code(&body), INTERNAL_ERROR);
        assert_eq!(body["id"], json!(1));
        assert!(body.get("result").is_none());
        assert_eq!(
            body["error"]["message"],
            json!("status rows are unreadable")
        );
        // The pre-call catalog scan hits the same wall: no degraded answer.
        let mut body = body_for("tools/call", json!(2));
        body["params"] = json!({ "name": "project_list", "arguments": {} });
        let (status, body) = call(
            &handler,
            &body,
            &headers("tools/call", Some("project_list")),
        );
        assert_eq!(status, 500);
        assert_eq!(error_code(&body), INTERNAL_ERROR);
        assert!(body.get("result").is_none());
    }

    /// A handler whose first tool carries all three optional catalog fields.
    fn handler_with_metadata() -> FakeHandler {
        let mut handler = FakeHandler::new();
        let tool = &mut handler.tools[0];
        tool.title = Some("List projects".to_string());
        tool.output_schema = Some(json!({ "type": "object" }));
        tool.annotations = Some(json!({ "readOnlyHint": true }));
        handler
    }

    #[test]
    fn tools_list_emits_the_optional_fields_only_when_the_handler_provides_them() {
        let (_, enriched) = call(
            &handler_with_metadata(),
            &body_for("tools/list", json!(1)),
            &headers("tools/list", None),
        );
        let first = &enriched["result"]["tools"][0];
        assert_eq!(first["title"], json!("List projects"));
        assert_eq!(first["outputSchema"], json!({ "type": "object" }));
        assert_eq!(first["annotations"], json!({ "readOnlyHint": true }));

        // The default handler leaves all three out of every entry.
        let (_, plain) = call(
            &FakeHandler::new(),
            &body_for("tools/list", json!(2)),
            &headers("tools/list", None),
        );
        for tool in plain["result"]["tools"].as_array().unwrap() {
            assert!(tool.get("title").is_none(), "{tool}");
            assert!(tool.get("outputSchema").is_none(), "{tool}");
            assert!(tool.get("annotations").is_none(), "{tool}");
        }
    }

    #[test]
    fn a_successful_call_duplicates_json_into_content_and_structured_content() {
        let tool = "project_list";
        let mut body = body_for("tools/call", json!(1));
        body["params"] = json!({ "name": tool, "arguments": {} });
        let (status, body) = call(
            &FakeHandler::new(),
            &body,
            &headers("tools/call", Some(tool)),
        );
        assert_eq!(status, 200);
        let result = &body["result"];
        assert_eq!(result["resultType"], json!("complete"));
        assert_eq!(result["isError"], json!(false));
        assert_eq!(result["content"][0]["type"], json!("text"));
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["structuredContent"]
        );
        assert_eq!(result["structuredContent"], json!({ "echo": tool }));
    }

    #[test]
    fn a_business_failure_sets_is_error_not_a_jsonrpc_error() {
        let tool = "project_list";
        let mut body = body_for("tools/call", json!(1));
        body["params"] = json!({ "name": tool, "arguments": {} });
        let handler = FakeHandler::new().failing(tool, "project 7 not found");
        let (status, body) = call(&handler, &body, &headers("tools/call", Some(tool)));
        assert_eq!(status, 200);
        assert!(body.get("error").is_none());
        let result = &body["result"];
        assert_eq!(result["isError"], json!(true));
        assert_eq!(result["content"][0]["text"], json!("project 7 not found"));
        assert!(result.get("structuredContent").is_none());
    }

    #[test]
    fn an_unknown_tool_is_invalid_params() {
        let mut body = body_for("tools/call", json!(1));
        body["params"] = json!({ "name": "nope", "arguments": {} });
        let (status, body) = call(
            &FakeHandler::new(),
            &body,
            &headers("tools/call", Some("nope")),
        );
        assert_eq!(status, 400);
        assert_eq!(error_code(&body), INVALID_PARAMS);
    }

    #[test]
    fn non_object_arguments_are_invalid_params_and_absent_arguments_default_to_empty() {
        let tool = "project_list";
        let mut body = body_for("tools/call", json!(1));
        body["params"] = json!({ "name": tool, "arguments": "none" });
        let (status, body) = call(
            &FakeHandler::new(),
            &body,
            &headers("tools/call", Some(tool)),
        );
        assert_eq!(status, 400);
        assert_eq!(error_code(&body), INVALID_PARAMS);

        // Absent arguments behave like an empty object.
        let mut body = body_for("tools/call", json!(1));
        body["params"] = json!({ "name": tool });
        let (status, body) = call(
            &FakeHandler::new(),
            &body,
            &headers("tools/call", Some(tool)),
        );
        assert_eq!(status, 200);
        assert_eq!(body["result"]["structuredContent"], json!({ "echo": tool }));
    }
}
