//! The standalone JustPlan server.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. [`startup`] resolves the config and
//! opens the database; [`database`] is the shared connection; [`handler`] is
//! the MCP adapter over it; [`listener`] is the routed loop — one port, three
//! routes, one bearer token. The API operations themselves land in later
//! steps.

pub mod database;
pub mod handler;
pub mod listener;
pub mod startup;
