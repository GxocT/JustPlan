//! Typed OpenCode v2 API calls and the `/api/event` stream handle.
//!
//! Session create/get, prompt send, interrupt and permission list/reply over
//! [`crate::opencode::http`], plus the event handle that owns the SSE
//! connection, re-resolves the service from the registration file on every
//! reconnect and yields raw parsed events plus connection-gap signals.
//! Imports `std` and `serde_json` only.