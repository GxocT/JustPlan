//! The standalone JustPlan server.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. [`startup`] resolves the config and
//! opens the database; [`database`] is the shared connection; [`handler`] is
//! the MCP adapter over it; [`api`] is the client RPC operation table;
//! [`listener`] is the routed loop — one port, three routes, one bearer token;
//! [`run`] is the process loop with the single-instance check and the clean
//! shutdown.

pub mod api;
pub mod database;
pub mod handler;
pub mod instance;
pub mod listener;
pub mod run;
pub mod startup;
pub mod state;
