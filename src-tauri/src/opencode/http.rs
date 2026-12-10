//! HTTP/1.1 client transport for the OpenCode service.
//!
//! Mirrors the framing discipline of `crate::mcp::http`: the request writer,
//! the response reader with `Content-Length` and chunked decoding, hard caps
//! and socket timeouts, one request per connection. Loopback only — no TLS,
//! no connection pooling. Imports `std` only.