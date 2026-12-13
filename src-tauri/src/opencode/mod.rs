//! OpenCode v2 client: transport, service discovery and typed API calls.
//!
//! This module is a pure client of a running OpenCode shared background
//! service: it imports only `std` and `serde_json` (enforced by the boundary
//! test in `lib.rs`), knows nothing about JustPlan, Tauri or SQLite, and
//! never starts, stops or supervises the service. Every call is unit-testable
//! against a stub server without application state.

pub(crate) mod client;
pub(crate) mod events;
pub(crate) mod http;
pub(crate) mod service;
#[cfg(test)]
pub(crate) mod testutil;