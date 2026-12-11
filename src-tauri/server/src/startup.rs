//! Startup: resolve the config, open the database and log the outcome.
//!
//! The two steps are separate because [`crate::run::serve`] checks the
//! single-instance probe between them: a second start while a healthy server
//! runs must exit without opening the database. A failure here is terminal:
//! the process logs it to `planner.log` in the data directory and exits
//! without serving any endpoint.

use std::path::PathBuf;

use justplan_core::db::{self, DbHandle};
use justplan_core::server_config::{self, ServerConfig, ServerPaths};

/// What a successful startup produced.
pub struct RunningServer {
    pub config: ServerConfig,
    pub db: DbHandle,
    /// The config's folder: where `planner.log` lives.
    pub data_dir: PathBuf,
}

/// The config a start resolved, before any database work. The single-instance
/// check needs the port and must not open the database, so the two steps are
/// separate.
pub struct ResolvedConfig {
    pub config: ServerConfig,
    pub config_path: PathBuf,
    /// The config's folder: where `planner.log` lives.
    pub data_dir: PathBuf,
    pub created: bool,
}

/// Loads (or creates) the config. A failure is logged in the application
/// folder before it is returned, because a service has no console.
pub fn load(paths: &ServerPaths) -> Result<ResolvedConfig, String> {
    let loaded = server_config::load_or_create(paths).map_err(|error| {
        db::log_message(
            &paths.application_dir,
            &format!("startup failed: {error}"),
        );
        error
    })?;
    let data_dir = loaded
        .config_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.application_dir.clone());
    Ok(ResolvedConfig {
        config: loaded.config,
        config_path: loaded.config_path,
        data_dir,
        created: loaded.created,
    })
}

/// Opens the database at the resolved config's path and records the start.
pub fn open(resolved: ResolvedConfig) -> Result<RunningServer, String> {
    let ResolvedConfig {
        config,
        config_path,
        data_dir,
        created,
    } = resolved;
    match db::open_at(&config.database_path) {
        Ok(db) => {
            db::log_message(
                &data_dir,
                &format!(
                    "server started: version {}, database {}, port {}, config {}{}",
                    env!("CARGO_PKG_VERSION"),
                    db.path.display(),
                    config.port,
                    config_path.display(),
                    if created { " (created)" } else { "" },
                ),
            );
            Ok(RunningServer {
                config,
                db,
                data_dir,
            })
        }
        Err(error) => {
            db::log_message(&data_dir, &format!("startup failed: {error}"));
            Err(error)
        }
    }
}

/// Loads (or creates) the config and opens the database at the configured
/// path. Every failure is logged in the data directory before it is returned,
/// because a service has no console.
pub fn prepare(paths: &ServerPaths) -> Result<RunningServer, String> {
    open(load(paths)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::db::{CURRENT_SCHEMA_VERSION, LOG_FILE_NAME, current_version, temp_dir};
    use justplan_core::server_config::{CONFIG_FILE_NAME, DATA_DIR_NAME, DEFAULT_PORT};
    use std::fs;

    fn fresh(tag: &str) -> (PathBuf, ServerPaths) {
        let root = temp_dir(tag);
        let paths = ServerPaths {
            application_dir: root.join("app"),
            app_data_dir: root.join("appdata"),
        };
        fs::create_dir_all(&paths.application_dir).unwrap();
        (root, paths)
    }

    #[test]
    fn startup_creates_the_default_database_and_reports_the_config() {
        let (_, paths) = fresh("server-startup-default");
        let server = prepare(&paths).unwrap();

        assert_eq!(
            server.db.path,
            paths
                .application_dir
                .join(DATA_DIR_NAME)
                .join(db::DB_FILE_NAME)
        );
        assert!(server.db.path.is_file());
        assert_eq!(
            current_version(&server.db.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(server.config.port, DEFAULT_PORT);
        assert_eq!(server.data_dir, paths.application_dir);
        assert!(
            paths
                .application_dir
                .join(CONFIG_FILE_NAME)
                .is_file()
        );
        let log = fs::read_to_string(paths.application_dir.join(LOG_FILE_NAME)).unwrap();
        assert!(log.contains("server started"), "log: {log}");
        assert!(log.contains(&server.db.path.display().to_string()));
        assert!(
            !log.contains(&server.config.token),
            "the token must never reach the log"
        );
        assert!(
            !paths
                .application_dir
                .join(DATA_DIR_NAME)
                .join(LOG_FILE_NAME)
                .exists(),
            "the data folder must not grow a second log file"
        );
    }

    #[test]
    fn a_configured_but_unusable_database_path_fails_startup_and_is_logged() {
        let (root, paths) = fresh("server-startup-unusable");
        // A regular file where the database folder should be: the parent
        // cannot be created, and nothing else may be opened instead.
        let blocked = root.join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();
        let config = format!(
            r#"{{"token":"{}","port":49200,"databasePath":"{}"}}"#,
            "ab".repeat(32),
            blocked.join("planner.db").display().to_string().replace('\\', "\\\\"),
        );
        fs::write(paths.application_dir.join(CONFIG_FILE_NAME), config).unwrap();

        let error = match prepare(&paths) {
            Ok(_) => panic!("startup must fail on an unusable database path"),
            Err(error) => error,
        };

        assert!(error.contains("could not create"), "unexpected: {error}");
        assert!(!root.join("data").exists());
        let log = fs::read_to_string(paths.application_dir.join(LOG_FILE_NAME)).unwrap();
        assert!(log.contains("startup failed"), "log: {log}");
        assert!(log.contains(&blocked.display().to_string()));
    }

    #[test]
    fn startup_reuses_the_token_across_restarts() {
        let (_, paths) = fresh("server-startup-restart");
        let token = prepare(&paths).unwrap().config.token;
        let second = prepare(&paths).unwrap();
        assert_eq!(second.config.token, token);
    }
}
