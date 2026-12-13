//! Single-instance detection: is a healthy server already listening on the
//! configured loopback port?
//!
//! The check runs before the database is opened, so a second start while a
//! healthy server runs exits without binding a listener or touching the
//! database (design D8). The probe is the same unauthenticated liveness call
//! the client makes: status 200 and an `alive` flag.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::Duration;

/// How long the probe waits for the connection and the answer. A healthy
/// local server answers in microseconds; the cap only bounds a dead one.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Whether a healthy JustPlan server answers on `127.0.0.1:port`.
pub fn is_running(port: u16) -> bool {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr.into(), PROBE_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    let request = "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    let (head, body) = match response.split_once("\r\n\r\n") {
        Some(parts) => parts,
        None => return false,
    };
    head.lines().next().is_some_and(|line| line.starts_with("HTTP/1.1 200"))
        && body.contains("\"alive\":true")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::{self, PlannerHandler};
    use crate::listener;
    use crate::state::{Mode, ServerState};
    use justplan_core::db::{self, temp_dir};
    use std::sync::Arc;

    #[test]
    fn the_probe_sees_a_healthy_server_and_forgets_a_stopped_one() {
        let root = temp_dir("instance-probe");
        let database = Arc::new(
            crate::database::Database::open_at(&root.join("data").join(db::DB_FILE_NAME)).unwrap(),
        );
        assert!(!is_running(1), "nothing listens on port 1");

        let state = Arc::new(ServerState::new(Arc::clone(&database), Mode::Portable));
        let handle = listener::start(
            &handler::server_config(0),
            PlannerHandler::shared(Arc::clone(&database)),
            "token".to_string(),
            Arc::clone(&state),
        )
        .unwrap();
        let port = handle.addr().port();
        assert!(is_running(port));

        handle.stop();
        assert!(!is_running(port), "a stopped server must not answer");
    }
}
