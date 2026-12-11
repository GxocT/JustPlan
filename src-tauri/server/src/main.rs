//! The standalone JustPlan server process.
//!
//! The server owns the planner database and serves the MCP endpoint plus the
//! client RPC API over loopback HTTP. The pieces land in tasks 2.1–2.7; the
//! crate exists from the workspace split on so `cargo build --workspace`
//! covers it.

fn main() {
    println!("justplan-server {}", env!("CARGO_PKG_VERSION"));
}
