//! Service discovery and authentication for the OpenCode shared background
//! service.
//!
//! Resolves the registration file `%USERPROFILE%\.local\state\opencode\
//! service.json` (`{id, version, url, pid, password}`), rewrites a `0.0.0.0`
//! URL to `127.0.0.1`, provides the Basic credentials, verifies the
//! connection through `/api/info` and gates on the service major version.
//! The file is resolved on every request and every reconnect, never cached
//! across a gap: a restarted service rotates the port and the password.
//! Imports `std` only.