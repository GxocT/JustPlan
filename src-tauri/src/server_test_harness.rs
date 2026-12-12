//! Test-only harness around the real server binary.
//!
//! [`TestServer`] runs an actual `justplan-server.exe` in a temporary folder
//! on an ephemeral port, so command tests exercise the whole client path —
//! HTTP, the server's operation table and the database — exactly as the task
//! requires ("command tests against a running foreground server"). The guard
//! shuts the server down through the authenticated operation, so a test can
//! never leave a process behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use justplan_core::server_config::{ConfigRead, ServerConfig};

use crate::server_client::{mode_cell, ConnectionState, Mode, Resolve, ServerClient};

/// Builds the server binary on demand and returns its path; the test profile
/// and the build share the target folder, so this is a no-op when fresh.
pub fn server_binary() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let exe = manifest
        .join("target")
        .join(profile)
        .join(crate::server_process::SERVER_BINARY);
    if exe.is_file() {
        return exe;
    }
    let output = std::process::Command::new("cargo")
        .args(["build", "-p", "justplan-server", "--quiet"])
        .current_dir(manifest)
        .output()
        .expect("cargo must run to build the server binary");
    assert!(
        output.status.success(),
        "cargo build -p justplan-server failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        exe.is_file(),
        "the server binary is still missing at {}",
        exe.display()
    );
    exe
}

/// A loopback port that is free at this moment: bind, read, drop.
pub fn free_port() -> u16 {
    let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    port
}

/// The client folder a test runs against: the real server binary with a
/// config pinning an ephemeral port and a valid token, so tests never collide
/// with a server the developer runs.
pub fn client_folder(tag: &str) -> PathBuf {
    let dir = justplan_core::db::temp_dir(tag).join("client");
    fs::create_dir_all(&dir).unwrap();
    fs::copy(
        server_binary(),
        dir.join(crate::server_process::SERVER_BINARY),
    )
    .unwrap();
    fs::write(
        dir.join(justplan_core::server_config::CONFIG_FILE_NAME),
        serde_json::json!({ "token": "ab".repeat(32), "port": free_port() }).to_string(),
    )
    .unwrap();
    dir
}

/// The production resolver shape, pointed at a test folder.
pub fn resolver_for(dir: PathBuf) -> Resolve {
    std::sync::Arc::new(move || -> Result<ServerConfig, String> {
        match justplan_core::server_config::read_from(&dir) {
            ConfigRead::Loaded(config) => Ok(config),
            ConfigRead::Missing => Err("no server config yet".to_string()),
            ConfigRead::Corrupt(error) => {
                Err(format!("the server config is unreadable: {error}"))
            }
        }
    })
}

/// Reads the folder's config; the harness and its assertions need the token
/// and port the server will use.
pub fn folder_config(dir: &Path) -> ServerConfig {
    match justplan_core::server_config::read_from(dir) {
        ConfigRead::Loaded(config) => config,
        other => panic!("the test folder has no readable config: {other:?}"),
    }
}

/// Shuts the folder's server down through the authenticated operation; the
/// guard calls it on drop, so a failing test still cleans up.
pub fn shutdown(dir: &Path) -> Result<(), String> {
    let config = folder_config(dir);
    let answer = crate::server_http::request(
        config.port,
        "POST",
        "/api/shutdown",
        Some(&config.token),
        Some(b"{}"),
    )
    .map_err(|error| error.to_string())?;
    if answer.status == 200 {
        Ok(())
    } else {
        Err(format!("the server answered {}", answer.status))
    }
}

/// A running foreground server plus a client pointed at it; the server is
/// spawned detached, exactly as the portable startup does.
pub struct TestServer {
    pub dir: PathBuf,
    pub client: Arc<ServerClient>,
}

impl TestServer {
    /// Copies the server binary into a fresh folder, starts it and waits
    /// until the liveness probe answers.
    pub fn start(tag: &str) -> Self {
        let dir = client_folder(tag);
        crate::server_process::spawn(&dir)
            .unwrap_or_else(|error| panic!("the test server must start: {error}"));
        let client = Arc::new(ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolver_for(dir.clone()),
            Duration::from_millis(100),
            Some(dir.clone()),
        ));
        let deadline = Instant::now() + Duration::from_secs(15);
        while !matches!(client.refresh(), ConnectionState::Connected { .. }) {
            if Instant::now() >= deadline {
                panic!(
                    "the test server never became ready; log:\n{}",
                    fs::read_to_string(dir.join("planner.log")).unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Self { dir, client }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // Best effort: the folder may already be gone or the server dead.
        let _ = shutdown(&self.dir);
    }
}
