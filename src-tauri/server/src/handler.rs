//! The server's MCP adapter: the JustPlan catalog and dispatch over the
//! database the server owns.
//!
//! Mirrors the recording handler the integration test always used, minus the
//! recording: the catalog is rebuilt per request so a status change is visible
//! immediately, and every mutating call goes through
//! [`mcp_tools::dispatch`], which advances the change revision in the same
//! transaction. The server has no OpenCode registration to interrupt, so it
//! uses the default no-op delete hook; the client interrupts its own runs
//! before it asks the server to delete (design D12).

use std::sync::Arc;

use justplan_core::db::DbHandle;
use justplan_core::mcp::{RequestContext, ServerConfig, ToolDefinition, ToolFailure, ToolHandler, ToolOutput};
use justplan_core::{mcp_tools, tasks};
use serde_json::Value;

use crate::database::Database;

/// The listener identity for a port: the name, version and guidance an MCP
/// client sees on `server/discover`.
pub fn server_config(port: u16) -> ServerConfig {
    ServerConfig {
        port,
        server_name: "justplan".to_string(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        instructions: Some(mcp_tools::INSTRUCTIONS.to_string()),
    }
}

/// Serves the JustPlan tool catalog from the server database.
pub struct PlannerHandler {
    db: Arc<Database>,
}

impl PlannerHandler {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Convenience for the listener: the shared handler the process serves
    /// with.
    pub fn shared(db: Arc<Database>) -> Arc<Self> {
        Arc::new(Self::new(db))
    }
}

impl ToolHandler for PlannerHandler {
    fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
        // The status rows are part of the catalog; a failed read is a
        // protocol error, never a degraded list.
        let statuses = self
            .db
            .with(tasks::list_statuses)
            .map_err(|message| ToolFailure { message })?;
        Ok(mcp_tools::catalog(&statuses))
    }

    fn call_tool(
        &self,
        name: &str,
        arguments: &Value,
        _ctx: &RequestContext,
    ) -> Result<ToolOutput, ToolFailure> {
        // The mutating tools commit their own revision bump inside this lock,
        // so the revision a client polls never disagrees with the data it
        // reads next.
        let (value, _change) = self
            .db
            .with(|conn| mcp_tools::dispatch(conn, name, arguments))
            .map_err(|message| ToolFailure { message })?;
        Ok(ToolOutput { value })
    }
}

/// Takes an already opened handle and builds the handler the listener serves.
pub fn shared_handler(handle: DbHandle) -> Arc<PlannerHandler> {
    PlannerHandler::shared(Arc::new(Database::from_handle(handle)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::db::{self, temp_dir};
    use justplan_core::revision;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn serve(tag: &str) -> (crate::listener::ServerHandle, Arc<Database>) {
        let root = temp_dir(tag);
        let db = Arc::new(Database::open_at(&root.join("data").join(db::DB_FILE_NAME)).unwrap());
        let state = Arc::new(crate::state::ServerState::new(
            Arc::clone(&db),
            crate::state::Mode::Portable,
        ));
        let handle = crate::listener::start(
            &server_config(0),
            PlannerHandler::shared(Arc::clone(&db)),
            TOKEN.to_string(),
            state,
        )
        .expect("the ephemeral bind must succeed");
        (handle, db)
    }

    /// One MCP request over a real socket with the bearer token the routed
    /// listener requires; returns the status line and the parsed body.
    fn mcp_round_trip(
        addr: SocketAddr,
        method: &str,
        tool: Option<(&str, Value)>,
    ) -> (String, Value) {
        let params = match &tool {
            Some((name, arguments)) => json!({
                "name": name,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            }),
            None => json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            }),
        };
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let raw_body = serde_json::to_string(&body).unwrap();
        let mut raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Length: {}\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\n",
            raw_body.len(),
        );
        if let Some((name, _)) = tool {
            raw.push_str(&format!("Mcp-Name: {name}\r\n"));
        }
        raw.push_str(&format!("\r\n{raw_body}"));

        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, payload) = response.split_once("\r\n\r\n").unwrap();
        (
            head.lines().next().unwrap().to_string(),
            serde_json::from_str(payload).unwrap(),
        )
    }

    #[test]
    fn a_full_agent_session_runs_against_the_routed_listener() {
        let (handle, db) = serve("server-mcp-session");

        // server/discover announces the identity and the guidance.
        let (status, body) = mcp_round_trip(handle.addr(), "server/discover", None);
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let result = &body["result"];
        assert_eq!(result["supportedVersions"][0], json!("2026-07-28"));
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            json!("justplan")
        );
        assert!(
            result["instructions"]
                .as_str()
                .is_some_and(|text| text.contains("JustPlan"))
        );

        // tools/list reports the eleven-tool catalog in its stable order.
        let (status, body) = mcp_round_trip(handle.addr(), "tools/list", None);
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let tools = body["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 11);
        assert_eq!(tools[0]["name"], json!("project_list"));
        assert_eq!(tools[9]["name"], json!("task_delete"));
        assert_eq!(tools[10]["name"], json!("agent_ask"));

        // A mutation commits through the server database and advances the
        // revision; the read that follows leaves it alone.
        let before = db.with(revision::current).unwrap();
        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("project_create", json!({ "name": "Served" }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(body["result"]["isError"], json!(false));
        let project_id = body["result"]["structuredContent"]["id"].as_i64().unwrap();
        assert_eq!(db.with(revision::current).unwrap(), before + 1);

        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some((
                "task_create",
                json!({ "project_id": project_id, "status": "propose", "title": "Served task", "description": "End to end" }),
            )),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let task_id = body["result"]["structuredContent"]["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("task_create returned {body}"));
        assert_eq!(db.with(revision::current).unwrap(), before + 2);

        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("task_list", json!({ "project_id": project_id }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let columns = body["result"]["structuredContent"]["columns"]
            .as_array()
            .unwrap();
        assert_eq!(columns[2]["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(
            db.with(revision::current).unwrap(),
            before + 2,
            "a read must not advance the revision"
        );

        // The ask tool records a question in the task's thread over the
        // wire: the result carries the question id and the revision moves
        // with the row, the change notification the client polls.
        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("agent_ask", json!({ "task_id": task_id, "question": "Which roses?" }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(body["result"]["isError"], json!(false));
        let question_id = body["result"]["structuredContent"]["question_id"]
            .as_str()
            .unwrap_or_else(|| panic!("agent_ask returned {body}"));
        assert!(!question_id.is_empty());
        let thread = db
            .with(|conn| justplan_core::task_messages::list(conn, task_id))
            .unwrap();
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].id, question_id);
        assert_eq!(thread[0].kind.as_deref(), Some("ask_question"));
        assert_eq!(thread[0].answered_at, None);
        assert_eq!(db.with(revision::current).unwrap(), before + 3);

        // An unknown task fails visibly and records nothing.
        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("agent_ask", json!({ "task_id": 999, "question": "x" }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(body["result"]["isError"], json!(true));
        assert_eq!(db.with(revision::current).unwrap(), before + 3);

        // A rejected mutation rolls back without touching the revision.
        let (status, body) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("task_create", json!({ "project_id": project_id, "status": "propose", "title": "  ", "description": "ignored" }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(body["result"]["isError"], json!(true));
        assert_eq!(db.with(revision::current).unwrap(), before + 3);

        // Deletes run server-side: the cascade and the revision still hold.
        let (status, _) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("task_delete", json!({ "id": task_id }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, _) = mcp_round_trip(
            handle.addr(),
            "tools/call",
            Some(("project_delete", json!({ "id": project_id }))),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(db.with(revision::current).unwrap(), before + 5);

        handle.stop();
    }
}
