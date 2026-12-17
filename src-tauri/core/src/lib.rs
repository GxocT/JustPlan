//! JustPlan core: everything the application can run without Tauri behind it.
//!
//! The database, the server config, the domain operations and the generic MCP
//! server live here, so the standalone `justplan-server` binary and the thin
//! Tauri client share one implementation. The wire types both sides exchange
//! live in `justplan-protocol` and are re-exported as [`dto`].

pub mod agent_mappings;
pub mod attachments;
pub mod config;
pub mod db;
pub mod mcp;
pub mod mcp_tools;
pub mod oneshot_log;
pub mod projects;
pub mod revision;
pub mod server_config;
pub mod settings;
pub mod task_messages;
pub mod tasks;

#[cfg(test)]
mod migrations;
#[cfg(test)]
mod mcp_session_tests;

pub use justplan_protocol as dto;

#[cfg(test)]
mod tests {
    /// The generic MCP module stays a self-contained crate: it may grow into
    /// its own package, so it must not reach into the application.
    #[test]
    fn the_generic_mcp_module_stays_free_of_application_and_host_dependencies() {
        // Match import paths and the host handle type, not bare words, so
        // comments explaining the boundary stay legal.
        let forbidden = [
            "use tauri",
            "use rusqlite",
            "use rand",
            "use chrono",
            "use crate::projects",
            "use crate::tasks",
            "use crate::dto",
            "AppHandle",
        ];
        let files = [
            ("mcp/mod.rs", include_str!("mcp/mod.rs")),
            ("mcp/protocol.rs", include_str!("mcp/protocol.rs")),
            ("mcp/http.rs", include_str!("mcp/http.rs")),
            ("mcp/runtime.rs", include_str!("mcp/runtime.rs")),
        ];
        for (file, source) in files {
            for token in forbidden {
                assert!(
                    !source.contains(token),
                    "{file} must not contain {token:?}: the mcp/ module is a \
                     self-contained server and only imports std and serde_json"
                );
            }
        }
    }
}
