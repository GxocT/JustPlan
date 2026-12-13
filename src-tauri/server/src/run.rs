//! The foreground server loop.
//!
//! The order matters: config, single-instance probe, database, listener. A
//! second start while a healthy server runs returns [`Outcome::AlreadyRunning`]
//! before the database is opened, so it neither binds nor touches planner data
//! (design D8). After an authenticated shutdown the listener drains every
//! in-flight request, the write-ahead log is folded into the database file and
//! the process returns normally.
//!
//! The two halves are separable for the service plumbing: [`start`] runs the
//! opening order and hands back a [`Serving`] once the listener answers, and
//! [`Serving::wait`] drives the stop. [`serve`] and [`serve_with`] run both
//! halves in one call for the portable process.

use std::path::PathBuf;
use std::sync::Arc;

use justplan_core::db;
use justplan_core::server_config::ServerPaths;

use crate::database::Database;
use crate::handler::{self, PlannerHandler};
use crate::instance;
use crate::listener::{self, ServerHandle};
use crate::startup;
use crate::state::{Mode, ServerState, Shutdown};

/// What one `serve` call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A healthy server already answered on the configured port; nothing was
    /// opened or served.
    AlreadyRunning,
    /// The process served until an authenticated shutdown request.
    ShutDown,
}

/// Serves in portable mode: the client-started process.
pub fn serve(paths: &ServerPaths) -> Result<Outcome, String> {
    serve_with(paths, Mode::Portable)
}

/// Serves with an explicit mode. The service plumbing passes [`Mode::Service`]
/// so the shutdown operation is refused there.
pub fn serve_with(paths: &ServerPaths, mode: Mode) -> Result<Outcome, String> {
    match start(paths, mode, Shutdown::new())? {
        Started::Serving(serving) => serving.wait(),
        Started::AlreadyRunning => Ok(Outcome::AlreadyRunning),
    }
}

/// What [`start`] produced.
pub enum Started {
    /// The server is up: the listener answers on its port.
    Serving(Serving),
    /// A healthy server already answered on the configured port; nothing was
    /// opened or served.
    AlreadyRunning,
}

/// Runs the opening order — config, single-instance probe, database,
/// listener — and returns the serving half once the listener answers. The
/// shutdown latch is a parameter so the caller can own the stop signal: the
/// service plumbing hands the same latch to its control handler, which may
/// fire while the server is still starting.
pub fn start(
    paths: &ServerPaths,
    mode: Mode,
    shutdown: Shutdown,
) -> Result<Started, String> {
    let resolved = startup::load(paths)?;
    let port = resolved.config.port;
    if instance::is_running(port) {
        db::log_message(
            &resolved.data_dir,
            &format!("another server is already running on 127.0.0.1:{port}; exiting"),
        );
        return Ok(Started::AlreadyRunning);
    }

    let server = startup::open(resolved)?;
    let data_dir = server.data_dir.clone();
    let db = Arc::new(Database::from_handle(server.db));
    let state = Arc::new(ServerState::with_shutdown(
        Arc::clone(&db),
        mode,
        shutdown,
    ));
    let handle = match listener::start(
        &handler::server_config(server.config.port),
        PlannerHandler::shared(Arc::clone(&db)),
        server.config.token,
        Arc::clone(&state),
    ) {
        Ok(handle) => handle,
        Err(error) => {
            db::log_message(&data_dir, &format!("startup failed: {error}"));
            return Err(error);
        }
    };
    db::log_message(
        &data_dir,
        &format!(
            "listening on http://127.0.0.1:{}/ ({} mode)",
            handle.addr().port(),
            if mode == Mode::Service {
                "service"
            } else {
                "portable"
            },
        ),
    );
    Ok(Started::Serving(Serving {
        db,
        data_dir,
        handle,
        shutdown: state.shutdown.clone(),
    }))
}

/// The serving half: the pieces [`wait`] drives to a clean stop.
pub struct Serving {
    db: Arc<Database>,
    data_dir: PathBuf,
    handle: ServerHandle,
    shutdown: Shutdown,
}

impl Serving {
    /// Blocks until the shutdown latch is requested, then drains the
    /// listener — joining the accept thread and every in-flight request
    /// thread — folds the write-ahead log into the database file and reports
    /// the outcome.
    pub fn wait(self) -> Result<Outcome, String> {
        self.shutdown.wait();
        self.handle.stop();
        let checkpoint = self.db.checkpoint();
        db::log_message(
            &self.data_dir,
            &format!(
                "server stopped: {}",
                match &checkpoint {
                    Ok(()) => "database closed cleanly".to_string(),
                    Err(error) => error.clone(),
                }
            ),
        );
        checkpoint.map(|()| Outcome::ShutDown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::db::{DB_FILE_NAME, LOG_FILE_NAME, temp_dir};
    use justplan_core::server_config::{CONFIG_FILE_NAME, ServerPaths};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn paths(root: &std::path::Path) -> ServerPaths {
        let paths = ServerPaths {
            application_dir: root.join("app"),
            app_data_dir: root.join("appdata"),
        };
        fs::create_dir_all(&paths.application_dir).unwrap();
        paths
    }

    /// A port that is free at this moment: bind, read, drop.
    fn free_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        port
    }

    fn write_config(paths: &ServerPaths, port: u16, database_path: &std::path::Path) {
        let config = format!(
            r#"{{"token":"{TOKEN}","port":{port},"databasePath":"{}"}}"#,
            database_path
                .display()
                .to_string()
                .replace('\\', "\\\\"),
        );
        fs::write(paths.application_dir.join(CONFIG_FILE_NAME), config).unwrap();
    }

    #[test]
    fn a_second_start_exits_without_opening_the_database() {
        let root = temp_dir("run-second-start");
        let paths = paths(&root);

        // A healthy server with its own database, on a port we control.
        let served_root = root.join("served");
        let served_db = Arc::new(Database::open_at(&served_root.join(DB_FILE_NAME)).unwrap());
        let running = listener::start(
            &handler::server_config(0),
            PlannerHandler::shared(Arc::clone(&served_db)),
            TOKEN.to_string(),
            Arc::new(ServerState::new(served_db, Mode::Portable)),
        )
        .unwrap();
        let port = running.addr().port();

        // The config a second start reads names an unusable database. Opening
        // it would fail and log; the health probe must win first.
        let blocked = root.join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();
        write_config(&paths, port, &blocked.join(DB_FILE_NAME));

        let outcome = serve(&paths).unwrap();

        assert_eq!(outcome, Outcome::AlreadyRunning);
        let log = fs::read_to_string(paths.application_dir.join(LOG_FILE_NAME)).unwrap();
        assert!(log.contains("another server is already running"), "{log}");
        assert!(!log.contains("startup failed"), "{log}");
        running.stop();
    }

    #[test]
    fn a_shutdown_request_stops_the_server_and_checkpoints() {
        let root = temp_dir("run-shutdown");
        let paths = paths(&root);
        let port = free_port();
        let database_path = paths.application_dir.join("data").join(DB_FILE_NAME);
        write_config(&paths, port, &database_path);

        let served = {
            let paths = paths.clone();
            std::thread::spawn(move || serve(&paths))
        };

        // Wait for the listener to answer the liveness probe.
        let mut ready = false;
        for _ in 0..200 {
            if instance::is_running(port) {
                ready = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ready, "the server never started answering");

        let (status, _) = post(port, &format!("Authorization: Bearer {TOKEN}"));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");

        let outcome = served.join().unwrap().unwrap();
        assert_eq!(outcome, Outcome::ShutDown);
        assert!(!instance::is_running(port), "the port stays bound");

        let log = fs::read_to_string(paths.application_dir.join(LOG_FILE_NAME)).unwrap();
        assert!(log.contains("listening on"), "{log}");
        assert!(log.contains("database closed cleanly"), "{log}");
        // A truncated WAL after the checkpoint: the data lives in the file.
        let wal = database_path.with_extension("db-wal");
        if let Ok(meta) = fs::metadata(&wal) {
            assert_eq!(meta.len(), 0, "the WAL was not checkpointed");
        }
    }

    fn post(port: u16, authorization: &str) -> (String, String) {
        let body = "{}";
        let raw = format!(
            "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\n{authorization}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, payload) = response.split_once("\r\n\r\n").unwrap();
        (
            head.lines().next().unwrap().to_string(),
            payload.to_string(),
        )
    }
}
