//! The JustPlan adapter: the only file that knows both worlds.
//!
//! Implements [`ToolHandler`] over the live [`AppState`], maps dispatch
//! errors to [`ToolFailure`] and emits `mcp:changed` after a mutation the
//! dispatch reported. Everything protocol- or transport-specific stays in
//! `crate::mcp`; the generic module never learns about Tauri.

use std::sync::Arc;

use justplan_core::mcp::{
    McpRuntime, RequestContext, ToolDefinition, ToolFailure, ToolHandler, ToolOutput,
};
use justplan_core::{mcp_tools, settings, tasks};
use justplan_protocol::McpStatusDto;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};

use crate::AppState;

/// Event name the frontend listens on; the payload invalidates caches, it
/// never mutates frontend state directly.
pub(crate) const CHANGED_EVENT: &str = "mcp:changed";

/// Bridges the generic server to the live application. One instance is
/// shared by the listener thread through `Arc`; every call resolves the
/// current [`AppState`], so a database switch is picked up by the next
/// request instead of being cached here.
pub(crate) struct JustPlanHandler {
    app: AppHandle,
}

impl JustPlanHandler {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

/// The client-owned pre-delete hook: interrupts the mapped OpenCode run while
/// the mapping still exists, before the delete cascades it away. The
/// registration lives on the client machine, so the hook belongs here, not in
/// the shared core.
struct ClientDeleteHook;

impl mcp_tools::DeleteHook for ClientDeleteHook {
    fn before_project_delete(&self, conn: &rusqlite::Connection, project_id: i64) {
        if let Ok(registration) = crate::opencode::service::registration_path() {
            crate::agent_dispatch::before_project_delete(conn, &registration, project_id);
        }
    }

    fn before_task_delete(&self, conn: &rusqlite::Connection, task_id: i64) {
        if let Ok(registration) = crate::opencode::service::registration_path() {
            crate::agent_dispatch::before_task_delete(conn, &registration, task_id);
        }
    }
}

impl ToolHandler for JustPlanHandler {
    fn list_tools(&self, _ctx: &RequestContext) -> Result<Vec<ToolDefinition>, ToolFailure> {
        let state = self.app.state::<AppState>();
        // The catalog is rebuilt per request: a database switch or a status
        // change is picked up by the next `tools/list`, and a failed status
        // read surfaces as a protocol error instead of a degraded catalog.
        state
            .with_conn(|conn| Ok(mcp_tools::catalog(&tasks::list_statuses(conn)?)))
            .map_err(|message| ToolFailure { message })
    }

    fn call_tool(
        &self,
        name: &str,
        arguments: &Value,
        _ctx: &RequestContext,
    ) -> Result<ToolOutput, ToolFailure> {
        let state = self.app.state::<AppState>();
        // The mutex is released when `with_conn` returns; serialization and
        // the event happen after that, never under the lock.
        let (value, change) = state
            .with_conn(|conn| mcp_tools::dispatch_with(conn, name, arguments, &ClientDeleteHook))
            .map_err(|message| ToolFailure { message })?;
        if let Some(change) = change {
            let payload = json!({
                "kind": change.kind.as_str(),
                "projectId": change.project_id,
            });
            // An emit failure is logged, not returned: the mutation is
            // committed and must not turn into a tool error.
            if let Err(error) = self.app.emit(CHANGED_EVENT, payload) {
                eprintln!("mcp: could not emit {CHANGED_EVENT}: {error}");
            }
        }
        Ok(ToolOutput { value })
    }
}

/// Builds the listener configuration for a port: the identity the server
/// advertises plus the advertised endpoint path from the generic layer.
pub(crate) fn server_config(port: u16) -> justplan_core::mcp::ServerConfig {
    justplan_core::mcp::ServerConfig {
        port,
        server_name: "justplan".to_string(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        instructions: Some(mcp_tools::INSTRUCTIONS.to_string()),
    }
}

/// Convenience for the runtime and the settings commands: the shared handler
/// the listener serves with.
pub(crate) fn shared_handler(app: &AppHandle) -> Arc<dyn ToolHandler> {
    Arc::new(JustPlanHandler::new(app.clone()))
}

/// Settings keys for the MCP listener; defaults are disabled on 47821.
pub(crate) const MCP_ENABLED_KEY: &str = "mcp.enabled";
pub(crate) const MCP_PORT_KEY: &str = "mcp.port";
pub(crate) const DEFAULT_MCP_PORT: u16 = 47821;
/// Ports below the registered range are refused.
const MIN_MCP_PORT: u16 = 1024;

/// Reads the stored `mcp.enabled` / `mcp.port` preferences. A missing or
/// malformed port falls back to the default; no rows means disabled.
pub(crate) fn read_mcp_settings(state: &AppState) -> Result<(bool, u16), String> {
    state.with_conn(|conn| {
        let enabled = settings::get_setting(conn, MCP_ENABLED_KEY)?.as_deref() == Some("1");
        let port = settings::get_setting(conn, MCP_PORT_KEY)?
            .and_then(|value| value.parse().ok())
            .filter(|port| *port >= MIN_MCP_PORT)
            .unwrap_or(DEFAULT_MCP_PORT);
        Ok((enabled, port))
    })
}

/// The status snapshot the settings screen renders. `error` carries a bind
/// failure as a normal outcome; `enabled` and `running` then agree on false.
pub(crate) fn mcp_status(
    state: &AppState,
    runtime: &McpRuntime,
    error: Option<String>,
) -> Result<McpStatusDto, String> {
    let (enabled, port) = read_mcp_settings(state)?;
    Ok(McpStatusDto {
        enabled,
        port,
        running: runtime.is_running(),
        endpoint: server_config(port).endpoint(),
        error,
    })
}

/// Persists `mcp.enabled = "0"`; used when a bind failure leaves the
/// listener off so the next launch does not retry a broken port silently.
pub(crate) fn persist_mcp_disabled(state: &AppState) -> Result<(), String> {
    state.with_conn(|conn| settings::set_setting(conn, MCP_ENABLED_KEY, "0"))
}

/// Enables or disables the listener. The bind happens synchronously, so a
/// busy port is a normal outcome: the preference is switched off and the
/// error is returned inside the status instead of failing the command.
pub(crate) fn set_mcp_enabled(
    state: &AppState,
    runtime: &McpRuntime,
    handler: Arc<dyn ToolHandler>,
    enabled: bool,
) -> Result<McpStatusDto, String> {
    let (_, port) = read_mcp_settings(state)?;
    if enabled {
        match runtime.start(&server_config(port), handler) {
            Ok(_) => {
                state.with_conn(|conn| settings::set_setting(conn, MCP_ENABLED_KEY, "1"))?;
                mcp_status(state, runtime, None)
            }
            Err(error) => {
                persist_mcp_disabled(state)?;
                mcp_status(state, runtime, Some(error))
            }
        }
    } else {
        runtime.stop();
        state.with_conn(|conn| settings::set_setting(conn, MCP_ENABLED_KEY, "0"))?;
        mcp_status(state, runtime, None)
    }
}

/// Changes the port. While enabled the listener restarts on the new port; a
/// failed rebind switches the preference off and reports the error inline.
/// While disabled the value is only persisted.
pub(crate) fn set_mcp_port(
    state: &AppState,
    runtime: &McpRuntime,
    handler: Arc<dyn ToolHandler>,
    port: u16,
) -> Result<McpStatusDto, String> {
    if port < MIN_MCP_PORT {
        return Err(format!("port must be between {MIN_MCP_PORT} and 65535"));
    }
    state.with_conn(|conn| settings::set_setting(conn, MCP_PORT_KEY, &port.to_string()))?;
    let (enabled, _) = read_mcp_settings(state)?;
    if !enabled {
        return mcp_status(state, runtime, None);
    }
    match runtime.start(&server_config(port), handler) {
        Ok(_) => mcp_status(state, runtime, None),
        Err(error) => {
            persist_mcp_disabled(state)?;
            mcp_status(state, runtime, Some(error))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instructions_stay_short_and_name_the_domain() {
        let instructions = mcp_tools::INSTRUCTIONS;
        let words = instructions.split_whitespace().count();
        assert!(words <= 60, "the instructions run to {words} words");
        for needle in ["JustPlan", "project_list", "task_list", "planner.db"] {
            assert!(
                instructions.contains(needle),
                "the instructions never mention {needle}"
            );
        }
        assert_eq!(
            server_config(1).instructions.as_deref(),
            Some(instructions)
        );
    }
}
