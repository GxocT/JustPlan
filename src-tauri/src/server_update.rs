//! The portable upgrade (design D11): the client replaces a mismatched
//! portable server with the one this build carries.
//!
//! The order is the safety: the running server stops through its authenticated
//! shutdown first — it locks its own `justplan-server.exe` while it lives, and
//! the database must not be replaced mid-write — then the embedded copy travels
//! over the old binary through a temp file and a rename, and the new server
//! starts from the same folder, reading the same config (token, port,
//! database). The upgrade ends when the liveness probe reports the client's
//! own version; until then the client does not operate against the server.
//!
//! Service mode never comes through here: the SCM owns the service process,
//! and the elevated reinstall (`--update-service`) resolves that mismatch.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::server_client::{CallFailure, ConnectionState, Mode, ServerClient};
use crate::server_process::{self, SERVER_BINARY};

/// How long the upgrade waits for the running server to stop after the
/// shutdown request: the server drains, checkpoints the WAL and exits.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the upgrade waits for the replaced server to answer the liveness
/// probe: a fresh start opens the database and binds within seconds.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// The cadence of both waits.
const POLL: Duration = Duration::from_millis(100);

/// The version this client requires of the server: its own build version, the
/// same value the frontend compares and the server reports through the probe.
fn client_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The server binary this build carries, staged by the build script from the
/// workspace server binary. `None` when the build ran without one — the
/// upgrade then says so instead of replacing the binary with nothing.
pub fn embedded_server() -> Option<&'static [u8]> {
    #[cfg(justplan_embedded_server)]
    {
        Some(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/justplan-server.exe"
        )))
    }
    #[cfg(not(justplan_embedded_server))]
    {
        None
    }
}

/// Runs the portable upgrade with the binary this build carries.
pub fn run(server: &ServerClient) -> Result<(), String> {
    run_with(server, embedded_server())
}

/// The upgrade with an explicit replacement binary: production passes the
/// embedded copy, a test passes bytes read from the freshly built server.
pub(crate) fn run_with(server: &ServerClient, replacement: Option<&[u8]>) -> Result<(), String> {
    if server.mode() != Mode::Portable {
        return Err(
            "the portable upgrade does not apply to a service deployment".to_string(),
        );
    }
    let expected = client_version();
    // The config resolves first: the upgrade needs the port and the token the
    // running server answers with, and a missing one is the honest error.
    let _config = server.config()?;

    match server.refresh() {
        ConnectionState::Connected { version } if version == expected => {
            return Err(format!(
                "the server already reports version {version} — no update needed"
            ));
        }
        ConnectionState::Connected { .. } => {
            stop_running(server)?;
        }
        ConnectionState::Unavailable { .. } => {
            // The server is already gone: the binary on disk is the stale one,
            // and the replacement still has to happen.
        }
    }

    let bytes = replacement.ok_or_else(|| {
        "this build carries no embedded server binary — rebuild it with the server binary available"
            .to_string()
    })?;
    let dir = server.portable_dir()?;
    replace_binary(&dir, bytes)?;
    server_process::spawn(&dir)?;
    wait_until_version(server, expected)?;
    Ok(())
}

/// Stops the running server through its authenticated shutdown and waits for
/// the port to free. A server that is already gone needs no stop; one that
/// answers but refuses the shutdown aborts the upgrade — replacing a locked
/// binary or a live database would race the writer.
fn stop_running(server: &ServerClient) -> Result<(), String> {
    if let Err(failure) = server.call("shutdown", json!({})) {
        match failure {
            // The server stopped on its own between the probe and the request:
            // the port is free, which is the state this function waits for.
            CallFailure::Unavailable(_) => {}
            CallFailure::Api(reason) => {
                return Err(format!("the running server refused the shutdown: {reason}"));
            }
        }
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        if matches!(server.refresh(), ConnectionState::Unavailable { .. }) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("the server did not stop in time".to_string());
        }
        std::thread::sleep(POLL);
    }
}

/// Replaces the server binary in `dir` with `bytes`: a temp file first, then a
/// rename over the target, so a failed write never leaves a half-written
/// binary. The rename fails while the old server still holds the file — the
/// shutdown above is what frees it — and the failure names the path.
fn replace_binary(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    let target = dir.join(SERVER_BINARY);
    let tmp = dir.join(format!("{SERVER_BINARY}.tmp-{}", std::process::id()));
    fs::write(&tmp, bytes)
        .map_err(|error| format!("the server binary could not be staged: {error}"))?;
    if let Err(error) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "the server binary {} could not be replaced: {error}",
            target.display()
        ));
    }
    Ok(())
}

/// Waits for the replaced server to answer the liveness probe with the expected
/// version: the upgrade is done when the client would operate against it.
fn wait_until_version(server: &ServerClient, expected: &str) -> Result<(), String> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match server.refresh() {
            ConnectionState::Connected { version } if version == expected => return Ok(()),
            ConnectionState::Connected { version } => {
                return Err(format!(
                    "the server on the port still reports version {version} — \
                     the replacement did not take"
                ));
            }
            ConnectionState::Unavailable { .. } => {}
        }
        if Instant::now() >= deadline {
            return Err(
                "the updated server did not answer the liveness probe in time — \
                 check planner.log in the application folder"
                    .to_string(),
            );
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_client::{Mode, Resolve, ServerClient, mode_cell};
    use crate::server_test_harness::{client_folder, resolver_for, server_binary, shutdown};
    use crate::server_test_stub::{Behavior, Stub, response};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddrV4, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A minimal stand-in for an old server: it answers the liveness probe with
    /// `version`, accepts the shutdown request and then dies — the listener
    /// drops, the port frees, and the shared flag tells the test's resolver
    /// the old server is gone, exactly like the real server after a clean stop.
    fn start_old_server(version: &str) -> (u16, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let version = version.to_string();
        let listener =
            TcpListener::bind(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let died = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&died);
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                // Read the head up to the blank line plus the declared body,
                // the way the stub does: an unread body would make the close
                // answer with a reset instead of a clean finish.
                let mut head = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    head.push_str(&line);
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                if content_length > 0 {
                    let mut body = vec![0u8; content_length];
                    let _ = reader.read_exact(&mut body);
                }
                if head.starts_with("POST /api/shutdown") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnull",
                    );
                    let _ = stream.flush();
                    break; // the old server dies on the shutdown
                }
                let body = format!(r#"{{"alive":true,"version":"{version}"}}"#);
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
            }
            flag.store(true, Ordering::Release);
        });
        (port, died, thread)
    }

    #[test]
    fn the_upgrade_replaces_the_server_and_lands_on_the_matching_version() {
        // The old server reports a version that is not this build's.
        let (old_port, died, old_thread) = start_old_server("0.0.0");
        // The folder holds the real server binary and a config the replacement
        // will start under.
        let dir = client_folder("portable-upgrade");
        let folder = resolver_for(dir.clone());
        // The old server's config points at its own port and a database that
        // is never touched.
        let old_config_dir = dir.clone();
        // The resolve follows the deployment: the old server while it lives,
        // the folder's config once it has died and the replacement starts.
        let resolve: Resolve = Arc::new(move || {
            if died.load(Ordering::Acquire) {
                folder()
            } else {
                Ok(justplan_core::server_config::ServerConfig {
                    token: "old-token".to_string(),
                    database_path: old_config_dir.join("old.db"),
                    port: old_port,
                })
            }
        });
        let client = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolve,
            Duration::from_millis(50),
            Some(dir.clone()),
        );
        // The replacement bytes: the freshly built server binary, read now —
        // the test never depends on what the client build staged.
        let replacement = fs::read(server_binary()).unwrap();

        run_with(&client, Some(&replacement)).expect("the upgrade must succeed");

        // The client landed on the matching server.
        match client.state() {
            ConnectionState::Connected { version } => {
                assert_eq!(version, client_version());
            }
            other => panic!("expected a connected client, got {other:?}"),
        }
        // The old server took the shutdown and died.
        old_thread.join().unwrap();

        // Cleanup: the replaced server stops through its authenticated
        // shutdown, like every test server in this suite.
        shutdown(&dir).expect("the replaced server must shut down");
    }

    #[test]
    fn an_already_matching_server_needs_no_update() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            &format!(r#"{{"alive":true,"version":"{}"}}"#, client_version()),
        )));
        let port = stub.port();
        let client = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            Arc::new(
                move || -> Result<justplan_core::server_config::ServerConfig, String> {
                    Ok(justplan_core::server_config::ServerConfig {
                        token: "test-token".to_string(),
                        database_path: std::path::PathBuf::from("planner.db"),
                        port,
                    })
                },
            ),
            Duration::from_secs(3600),
            None,
        );
        let error = run_with(&client, None).unwrap_err();
        assert!(error.contains("already reports"), "{error}");
        drop(client);
        stub.stop();
    }

    #[test]
    fn a_build_without_an_embedded_server_says_so() {
        // A dead port and a readable config: the upgrade gets as far as the
        // replacement and names the missing binary instead of failing vaguely.
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let client = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            Arc::new(
                move || -> Result<justplan_core::server_config::ServerConfig, String> {
                    Ok(justplan_core::server_config::ServerConfig {
                        token: "test-token".to_string(),
                        database_path: std::path::PathBuf::from("planner.db"),
                        port,
                    })
                },
            ),
            Duration::from_secs(3600),
            None,
        );
        let error = run_with(&client, None).unwrap_err();
        assert!(error.contains("no embedded server binary"), "{error}");
        drop(client);
    }

    #[test]
    fn the_replacement_writes_the_binary() {
        let dir = justplan_core::db::temp_dir("update-replace");
        replace_binary(&dir, b"the new server").unwrap();
        assert_eq!(
            fs::read(dir.join(SERVER_BINARY)).unwrap(),
            b"the new server"
        );
        // No temp file survives the rename.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn a_failed_replacement_leaves_no_temp_file() {
        let dir = justplan_core::db::temp_dir("update-replace-fail");
        // A directory where the binary should be: the rename over it fails,
        // and the staged temp file is cleaned up.
        fs::create_dir(dir.join(SERVER_BINARY)).unwrap();
        let error = replace_binary(&dir, b"the new server").unwrap_err();
        assert!(error.contains("could not be replaced"), "{error}");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
