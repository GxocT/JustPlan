//! The standalone JustPlan server.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. The listener and the operations land in
//! later steps; [`startup`] already resolves the config and opens the database
//! so the process fails fast and visibly when its data location is unusable.

pub mod startup;
