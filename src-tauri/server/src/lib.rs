//! The standalone JustPlan server.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. [`startup`] resolves the config and
//! opens the database; [`database`] is the shared connection; [`handler`] is
//! the MCP adapter over it; [`api`] is the client RPC operation table;
//! [`listener`] is the routed loop — one port, three routes, one bearer token;
//! [`run`] is the process loop with the single-instance check and the clean
//! shutdown; [`service`] is the SCM handshake that forks the same binary
//! between the service loop and the foreground one; [`installer`] is the
//! elevated `--install-service` one-shot that moves the deployment to the
//! service.

pub mod api;
pub mod database;
pub mod handler;
pub mod installer;
pub mod instance;
pub mod listener;
pub mod run;
pub mod service;
pub mod startup;
pub mod state;
