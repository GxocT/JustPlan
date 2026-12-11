//! The standalone JustPlan server.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. [`startup`] resolves the config and
//! opens the database; [`listener`] is the routed loop — one port, three
//! routes, one bearer token. The API operations themselves land in later
//! steps.

pub mod listener;
pub mod startup;
