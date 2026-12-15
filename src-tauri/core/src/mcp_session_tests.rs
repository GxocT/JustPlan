//! End-to-end MCP session over HTTP against a temporary database.
//!
//! Exercises the generic transport, the protocol layer and the JustPlan tool
//! catalog together: discover, tools/list, tool calls and the change reports
//! the adapter turns into frontend events.

use std::sync::Mutex;

use serde_json::json;

use crate::db::{open_database, temp_dir};
use crate::mcp::McpRuntime;
use crate::mcp::{RequestContext, ToolDefinition, ToolFailure, ToolHandler, ToolOutput};
use crate::mcp_tools::{self, Change};

/// A handler over a temporary database that records every reported change;
/// it stands in for the app adapter without an `AppHandle`.
struct RecordingHandler {
    conn: Mutex<rusqlite::Connection>,
    changes: Mutex<Vec<Change>>,
}

impl ToolHandler for RecordingHandler {
    fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
        let conn = self.conn.lock().map_err(|e| ToolFailure {
            message: e.to_string(),
        })?;
        let statuses =
            crate::tasks::list_statuses(&conn).map_err(|message| ToolFailure { message })?;
        Ok(mcp_tools::catalog(&statuses))
    }

    fn call_tool(
        &self,
        name: &str,
        arguments: &serde_json::Value,
        _ctx: &RequestContext,
    ) -> Result<ToolOutput, ToolFailure> {
        let conn = self.conn.lock().map_err(|e| ToolFailure {
            message: e.to_string(),
        })?;
        let (value, change) =
            mcp_tools::dispatch(&conn, name, arguments).map_err(|message| ToolFailure { message })?;
        drop(conn);
        if let Some(change) = change {
            self.changes.lock().unwrap().push(change);
        }
        Ok(ToolOutput { value })
    }
}

/// The per-request `_meta` the 2026-07-28 wire format carries inside
/// `params` (this is where real clients such as the OpenCode SDK put it).
fn mcp_meta() -> serde_json::Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// One MCP request over a real socket with an explicit `params` object;
/// returns the status line and the parsed JSON body.
fn mcp_params_round_trip(
    addr: std::net::SocketAddr,
    method: &str,
    params: serde_json::Value,
    method_header_override: Option<&str>,
) -> (String, serde_json::Value) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let raw_body = serde_json::to_string(&body).unwrap();
    let mut raw = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {}\r\n",
        raw_body.len(),
        method_header_override.unwrap_or(method),
    );
    if let Some(name) = params["name"].as_str() {
        raw.push_str(&format!("Mcp-Name: {name}\r\n"));
    }
    raw.push_str(&format!("\r\n{raw_body}"));

    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, payload) = response.split_once("\r\n\r\n").unwrap();
    (
        head.lines().next().unwrap().to_string(),
        serde_json::from_str(payload).unwrap(),
    )
}

/// One MCP request over a real socket; returns the status line and the
/// parsed JSON body. `method_header_override` desynchronizes the
/// `Mcp-Method` header from the request method.
fn mcp_round_trip(
    addr: std::net::SocketAddr,
    method: &str,
    tool: Option<(&str, serde_json::Value)>,
    method_header_override: Option<&str>,
) -> (String, serde_json::Value) {
    let params = match &tool {
        Some((name, arguments)) => json!({
            "name": name,
            "arguments": arguments,
            "_meta": mcp_meta(),
        }),
        None => json!({ "_meta": mcp_meta() }),
    };
    mcp_params_round_trip(addr, method, params, method_header_override)
}

#[test]
fn a_full_agent_session_runs_over_http_against_a_temporary_database() {
    let root = temp_dir("mcp-integration");
    let handle = open_database(&root, &root).unwrap();
    let handler = std::sync::Arc::new(RecordingHandler {
        conn: Mutex::new(handle.conn),
        changes: Mutex::new(vec![]),
    });
    let runtime = McpRuntime::new();
    let addr = runtime
        .start(
            &crate::mcp::ServerConfig {
                port: 0,
                server_name: "justplan-test".to_string(),
                server_version: "0.0.0".to_string(),
                instructions: Some(mcp_tools::INSTRUCTIONS.to_string()),
            },
            handler.clone(),
        )
        .expect("the ephemeral bind must succeed");

    // server/discover announces the revision and the identity.
    let (status, body) = mcp_round_trip(addr, "server/discover", None, None);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let result = &body["result"];
    assert_eq!(result["resultType"], json!("complete"));
    assert_eq!(result["supportedVersions"][0], json!("2026-07-28"));
    // Identity is `_meta`-only; no top-level `serverInfo` field.
    assert!(result.get("serverInfo").is_none());
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        json!("justplan-test")
    );
    // The guidance the model reads: terse, and naming the application.
    let instructions = result["instructions"].as_str().unwrap();
    assert!(
        instructions.split_whitespace().count() <= 60,
        "the instructions run to {} words",
        instructions.split_whitespace().count()
    );
    assert!(instructions.contains("JustPlan"));

    // tools/list reports the eleven-tool catalog in its stable order.
    let (status, body) = mcp_round_trip(addr, "tools/list", None, None);
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let tools = body["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 11);
    assert_eq!(tools[0]["name"], json!("project_list"));
    assert_eq!(tools[9]["name"], json!("task_delete"));
    assert_eq!(tools[10]["name"], json!("agent_ask"));
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(
            tool["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty()),
            "{name} has no title"
        );
        assert_eq!(
            tool["outputSchema"]["type"],
            json!("object"),
            "{name} declares no output schema"
        );
        let annotations = &tool["annotations"];
        assert_eq!(
            annotations["openWorldHint"],
            json!(false),
            "{name} is not closed-world"
        );
        assert_eq!(
            annotations["readOnlyHint"].as_bool().unwrap(),
            name.ends_with("_list"),
            "{name} read-only hint"
        );
        assert_eq!(
            annotations["destructiveHint"].as_bool().unwrap_or(false),
            name.ends_with("_delete"),
            "{name} destructive hint"
        );
    }

    // A pagination cursor is refused: the catalog never paginates.
    for cursor in [json!("page-2"), serde_json::Value::Null] {
        let (status, body) = mcp_params_round_trip(
            addr,
            "tools/list",
            json!({ "cursor": cursor, "_meta": mcp_meta() }),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}");
        assert_eq!(body["error"]["code"], json!(-32602));
    }

    // project_create
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some(("project_create", json!({ "name": "Integration" }))),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(body["result"]["isError"], json!(false));
    let project_id = body["result"]["structuredContent"]["id"].as_i64().unwrap();
    assert_eq!(
        body["result"]["structuredContent"]["has_image"],
        json!(false)
    );

    // task_create into Propose
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some((
            "task_create",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Session task",
                "description": "End to end",
            }),
        )),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let task_id = body["result"]["structuredContent"]["id"].as_i64().unwrap();
    assert_eq!(
        body["result"]["structuredContent"]["status"],
        json!("propose")
    );

    // task_move into Backlog
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some((
            "task_move",
            json!({ "task_id": task_id, "status": "backlog", "index": 0 }),
        )),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(
        body["result"]["structuredContent"]["status"],
        json!("backlog")
    );

    // task_list shows the board: the project id and the columns in
    // table order; the task sits in Backlog, Propose is empty.
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some(("task_list", json!({ "project_id": project_id }))),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let board = &body["result"]["structuredContent"];
    assert_eq!(board["project_id"], json!(project_id));
    let columns = board["columns"].as_array().unwrap();
    let keys: Vec<&str> = columns
        .iter()
        .map(|column| column["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        ["backlog", "explore", "propose", "apply", "verify", "archive", "done"]
    );
    assert_eq!(columns[0]["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(columns[1]["tasks"].as_array().unwrap().len(), 0);

    // task_delete
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some(("task_delete", json!({ "id": task_id }))),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(body["result"]["structuredContent"]["deleted"], json!(true));

    // project_delete cascades
    let (status, body) = mcp_round_trip(
        addr,
        "tools/call",
        Some(("project_delete", json!({ "id": project_id }))),
        None,
    );
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(body["result"]["structuredContent"]["deleted"], json!(true));

    // A desynchronized Mcp-Method header is refused before routing.
    let (status, body) = mcp_round_trip(addr, "tools/list", None, Some("tools/call"));
    assert!(status.starts_with("HTTP/1.1 400"), "{status}");
    assert_eq!(body["error"]["code"], json!(-32020));

    // Exactly one change per mutation, in order; reads stay silent.
    let changes = handler.changes.lock().unwrap();
    let recorded: Vec<(&str, i64)> = changes
        .iter()
        .map(|c| (c.kind.as_str(), c.project_id))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("project", project_id),
            ("task", project_id),
            ("task-move", project_id),
            ("task", project_id),
            ("project", project_id),
        ]
    );

    runtime.stop();
}
