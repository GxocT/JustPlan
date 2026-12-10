//! App-side dispatch orchestration: the only module that knows both the
//! OpenCode client and the JustPlan database.
//!
//! Mirrors how `mcp/` pairs with `mcp_justplan.rs`: dispatch, interrupt,
//! status resolution, the task-to-session mapping (`agent_runs`), the event
//! fan-out to the frontend as `agent-event` events and the resync policy
//! live here; `lib.rs` keeps thin delegating commands and state wiring.