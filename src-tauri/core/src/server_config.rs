//! The server's bootstrap config and data layout.
//!
//! `planner.config.json` sits in the data directory (the application folder in
//! portable mode, the ProgramData data directory in service mode) and stores
//! the shared bearer token, the database path and the port. The first start
//! generates the token and writes the file; every later start reuses it, so a
//! restarted server keeps accepting requests issued with the old token.
//!
//! The database default is `data\planner.db` in the application folder, with
//! the OS app-data folder as the fallback when that location is not writable.
//! A configured database path never falls back: an unusable one is a startup
//! error, not a silent move to another file.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db;

/// The config file name both deployment modes share.
pub const CONFIG_FILE_NAME: &str = "planner.config.json";

/// The port for the MCP endpoint and the client API; both modes use the same
/// one, so agent configurations never differ by mode.
pub const DEFAULT_PORT: u16 = 47821;

/// The `data` folder name next to the server executable.
pub const DATA_DIR_NAME: &str = "data";

/// The service name the installer registers, the client detects and the
/// server's service loop reports against — one identity for all three.
pub const SERVICE_NAME: &str = "JustPlan";

/// The command-line contract of the elevated service modes: the client
/// launches the bundled server binary with these arguments, the server's
/// one-shot modes answer to them. Both halves live on this contract.
pub const INSTALL_ARG: &str = "--install-service";
pub const UNINSTALL_ARG: &str = "--uninstall-service";
/// The uninstall data choice: the database returns to the application
/// folder instead of staying in the service folder.
pub const RETURN_DATA_ARG: &str = "--return-data";
/// The service update: stop the service, replace the registered binary
/// with the running build, start it again (design D11).
pub const UPDATE_ARG: &str = "--update-service";
/// Starting the installed service: the stopped-service action of the
/// client's server-unavailable state (design D7). The service's security
/// descriptor reserves the start right for elevated callers, so the action
/// rides the same elevated one-shot as the modes above.
pub const START_ARG: &str = "--start-service";

/// The folder the service mode keeps its data in, under `%ProgramData%`.
const SERVICE_DATA_FOLDER: &str = "JustPlan";

/// Token size in bytes: 32 bytes are 256 bits of randomness, written as 64
/// lowercase hex characters.
const TOKEN_BYTES: usize = 32;

/// The application folder under the OS app-data directory. It matches the
/// Tauri identifier, so a database that already fell back there is found.
const APP_DATA_FOLDER: &str = "com.justplan.app";

/// The config file on disk. Every field is optional, so a file written by an
/// older build (or by the embedded client) still parses; a missing field is
/// filled in and rewritten on startup.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerFileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The resolved server config: every value is concrete, so callers never
/// re-implement the defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    pub token: String,
    pub database_path: PathBuf,
    pub port: u16,
}

impl ServerConfig {
    /// The endpoint URL agents connect to; static, because the server always
    /// serves MCP on its configured port.
    pub fn mcp_endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

/// The two folders a deployment may use: the mode's primary data folder —
/// the application folder next to the executable in portable mode, the
/// `%ProgramData%` folder in service mode — and the OS app-data folder the
/// config write falls back to.
#[derive(Clone, Debug)]
pub struct ServerPaths {
    pub application_dir: PathBuf,
    pub app_data_dir: PathBuf,
}

impl ServerPaths {
    /// The portable layout for the running binary.
    pub fn portable() -> Result<Self, String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("could not locate the server executable: {error}"))?;
        let application_dir = executable
            .parent()
            .ok_or_else(|| {
                format!(
                    "the server executable {} has no folder",
                    executable.display()
                )
            })?
            .to_path_buf();
        let app_data_dir = os_app_data_dir()
            .ok_or_else(|| "could not locate the OS app-data folder".to_string())?;
        Ok(Self {
            application_dir,
            app_data_dir,
        })
    }

    /// The service layout: the `%ProgramData%` folder the installer creates
    /// and the service account owns, where the config, the log and the
    /// default database live. The client's mode detection resolves the same
    /// folder, so both sides agree on where the service data is.
    pub fn service() -> Result<Self, String> {
        let program_data = std::env::var_os("ProgramData")
            .ok_or_else(|| "the ProgramData folder is not set".to_string())?;
        let app_data_dir = os_app_data_dir()
            .ok_or_else(|| "could not locate the OS app-data folder".to_string())?;
        Ok(Self {
            application_dir: PathBuf::from(program_data).join(SERVICE_DATA_FOLDER),
            app_data_dir,
        })
    }
}

/// The config a startup used: the resolved values plus where the file lives,
/// which is also the log directory.
#[derive(Clone, Debug)]
pub struct LoadedConfig {
    pub config: ServerConfig,
    pub config_path: PathBuf,
    /// True when this start wrote the file (first start or a filled-in field).
    pub created: bool,
}

/// Reads the config, generating and persisting whatever is missing. The token,
/// database path and port are written back, so the next start needs no
/// defaults.
pub fn load_or_create(paths: &ServerPaths) -> Result<LoadedConfig, String> {
    let existing = read_any(paths);
    let mut file = existing
        .as_ref()
        .map(|(_, file)| file.clone())
        .unwrap_or_default();
    let mut changed = existing.is_none();

    if !is_strong_token(file.token.as_deref()) {
        file.token = Some(generate_token());
        changed = true;
    }
    if file.port.is_none() {
        file.port = Some(DEFAULT_PORT);
        changed = true;
    }
    let database_path = match configured_database_path(&file) {
        Some(path) => path,
        None => {
            let path = default_database_path(paths);
            file.database_path = Some(path.to_string_lossy().into_owned());
            changed = true;
            path
        }
    };

    let config_path = match existing {
        Some((path, _)) if !changed => path,
        _ => write(paths, &file)?,
    };

    Ok(LoadedConfig {
        config: ServerConfig {
            token: file.token.unwrap_or_default(),
            database_path,
            port: file.port.unwrap_or(DEFAULT_PORT),
        },
        config_path,
        created: changed,
    })
}

/// What reading a config directory produced. The client distinguishes the
/// three outcomes so it can say *why* the server is unavailable instead of
/// collapsing every failure into one state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigRead {
    /// No `planner.config.json` in the directory.
    Missing,
    /// The file exists but could not be read or parsed.
    Corrupt(String),
    /// The file parsed; the concrete values with the portable defaults
    /// filled in, exactly like a start would resolve them.
    Loaded(ServerConfig),
}

/// Reads `planner.config.json` from one directory without writing anything.
/// The client uses it to find the server's endpoint and token: it never
/// creates, fills in or repairs a config — that is the server's job at
/// startup. A missing directory or an unreadable file is just an outcome.
pub fn read_from(dir: &Path) -> ConfigRead {
    let path = dir.join(CONFIG_FILE_NAME);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ConfigRead::Missing,
        Err(error) => return ConfigRead::Corrupt(error.to_string()),
    };
    match serde_json::from_str::<ServerFileConfig>(&raw) {
        Ok(file) => {
            // The preview path never creates the `data` folder: reading a
            // config must not touch the disk beyond the read itself.
            let database_path = configured_database_path(&file)
                .unwrap_or_else(|| dir.join(DATA_DIR_NAME).join(db::DB_FILE_NAME));
            ConfigRead::Loaded(ServerConfig {
                token: file.token.unwrap_or_default(),
                database_path,
                port: file.port.unwrap_or(DEFAULT_PORT),
            })
        }
        Err(error) => ConfigRead::Corrupt(error.to_string()),
    }
}

/// 256 bits of randomness as 64 lowercase hex characters.
pub fn generate_token() -> String {
    use rand::RngCore;

    let mut bytes = [0u8; TOKEN_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    let mut token = String::with_capacity(TOKEN_BYTES * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    token
}

/// The spec's guarantee is at least 256 bits from this generator, so anything
/// else in the file — a truncated or hand-copied value — is replaced.
fn is_strong_token(token: Option<&str>) -> bool {
    token.is_some_and(|token| {
        token.len() == TOKEN_BYTES * 2 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn configured_database_path(file: &ServerFileConfig) -> Option<PathBuf> {
    file.database_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// `data\planner.db` next to the executable, or `<app-data>\planner.db` when
/// the application folder cannot be written. The app-data folder is already
/// application-specific, so the database sits directly in it — the location
/// earlier builds used.
fn default_database_path(paths: &ServerPaths) -> PathBuf {
    let application_data = paths.application_dir.join(DATA_DIR_NAME);
    if fs::create_dir_all(&application_data).is_ok() {
        return application_data.join(db::DB_FILE_NAME);
    }
    let _ = fs::create_dir_all(&paths.app_data_dir);
    paths.app_data_dir.join(db::DB_FILE_NAME)
}

/// The app's folder under the OS app-data directory.
pub fn os_app_data_dir() -> Option<PathBuf> {
    for variable in ["APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME"] {
        if let Some(dir) = std::env::var_os(variable) {
            return Some(PathBuf::from(dir).join(APP_DATA_FOLDER));
        }
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local").join("share").join(APP_DATA_FOLDER))
}

fn read_any(paths: &ServerPaths) -> Option<(PathBuf, ServerFileConfig)> {
    for dir in [&paths.application_dir, &paths.app_data_dir] {
        let path = dir.join(CONFIG_FILE_NAME);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                db::log_message(
                    dir,
                    &format!("could not read the server config {}: {error}", path.display()),
                );
                continue;
            }
        };
        match serde_json::from_str::<ServerFileConfig>(&raw) {
            Ok(file) => return Some((path, file)),
            Err(error) => {
                db::log_message(
                    dir,
                    &format!(
                        "ignoring the corrupt server config {}: {error}",
                        path.display()
                    ),
                );
            }
        }
    }
    None
}

/// Writes the config into the application folder when possible and into the
/// app-data folder otherwise; returns the path that was written.
fn write(paths: &ServerPaths, file: &ServerFileConfig) -> Result<PathBuf, String> {
    let primary = paths.application_dir.join(CONFIG_FILE_NAME);
    write_to(&primary, file).or_else(|primary_error| {
        let fallback = paths.app_data_dir.join(CONFIG_FILE_NAME);
        write_to(&fallback, file).map_err(|fallback_error| {
            format!(
                "could not write the server config to {} ({primary_error}) or {} ({fallback_error})",
                primary.display(),
                fallback.display()
            )
        })
    })
}

fn write_to(path: &Path, file: &ServerFileConfig) -> Result<PathBuf, String> {
    let contents = serde_json::to_string_pretty(file).map_err(|error| error.to_string())?;
    let dir = path
        .parent()
        .ok_or_else(|| "the server config path has no parent".to_string())?;
    fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;

    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, contents).map_err(|error| format!("{}: {error}", tmp.display()))?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::temp_dir;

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
    fn first_start_generates_a_token_and_writes_the_config() {
        let (_, paths) = fresh("server-config-first-start");
        let loaded = load_or_create(&paths).unwrap();

        assert!(loaded.created);
        assert_eq!(loaded.config.token.len(), 64);
        assert!(
            loaded.config.token.bytes().all(|b| b.is_ascii_hexdigit()),
            "the token is not hex: {}",
            loaded.config.token
        );
        assert_eq!(loaded.config.port, DEFAULT_PORT);
        assert_eq!(
            loaded.config.database_path,
            paths
                .application_dir
                .join(DATA_DIR_NAME)
                .join(db::DB_FILE_NAME)
        );
        assert_eq!(loaded.config_path, paths.application_dir.join(CONFIG_FILE_NAME));

        let raw = fs::read_to_string(&loaded.config_path).unwrap();
        let file: ServerFileConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(file.token.as_deref(), Some(loaded.config.token.as_str()));
        assert_eq!(file.port, Some(DEFAULT_PORT));
        assert_eq!(
            file.database_path.as_deref(),
            Some(
                loaded
                    .config
                    .database_path
                    .to_string_lossy()
                    .as_ref()
            )
        );
    }

    #[test]
    fn the_token_survives_a_restart_and_the_file_is_left_alone() {
        let (_, paths) = fresh("server-config-restart");
        let first = load_or_create(&paths).unwrap();
        let raw_first = fs::read_to_string(&first.config_path).unwrap();

        let second = load_or_create(&paths).unwrap();

        assert!(!second.created);
        assert_eq!(second.config, first.config);
        assert_eq!(second.config_path, first.config_path);
        assert_eq!(fs::read_to_string(&second.config_path).unwrap(), raw_first);
    }

    #[test]
    fn the_default_database_falls_back_to_app_data_when_the_application_folder_is_unwritable() {
        let root = temp_dir("server-config-app-data-fallback");
        let paths = ServerPaths {
            application_dir: root.join("app"),
            app_data_dir: root.join("appdata"),
        };
        // A regular file where the application folder should be makes both
        // creating `data` and writing the config there fail.
        fs::write(&paths.application_dir, b"not a directory").unwrap();

        let loaded = load_or_create(&paths).unwrap();

        assert_eq!(
            loaded.config.database_path,
            paths.app_data_dir.join(db::DB_FILE_NAME)
        );
        assert_eq!(loaded.config_path, paths.app_data_dir.join(CONFIG_FILE_NAME));
        assert!(loaded.config_path.is_file());
    }

    #[test]
    fn a_configured_database_path_and_port_are_kept() {
        let (root, paths) = fresh("server-config-configured");
        let configured = root.join("elsewhere").join("my-planner.db");
        let file = ServerFileConfig {
            token: Some("ab".repeat(32)),
            database_path: Some(configured.to_string_lossy().into_owned()),
            port: Some(50_000),
        };
        fs::write(
            paths.application_dir.join(CONFIG_FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();

        let loaded = load_or_create(&paths).unwrap();

        assert!(!loaded.created);
        assert_eq!(loaded.config.database_path, configured);
        assert_eq!(loaded.config.port, 50_000);
        assert_eq!(loaded.config.token, "ab".repeat(32));
    }

    #[test]
    fn a_token_shorter_than_256_bits_is_replaced_and_persisted() {
        let (_, paths) = fresh("server-config-short-token");
        fs::write(
            paths.application_dir.join(CONFIG_FILE_NAME),
            serde_json::json!({ "token": "abc", "port": 49200 }).to_string(),
        )
        .unwrap();

        let loaded = load_or_create(&paths).unwrap();

        assert_eq!(loaded.config.token.len(), 64);
        assert_eq!(loaded.config.port, 49200);
        let raw = fs::read_to_string(&loaded.config_path).unwrap();
        let file: ServerFileConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(file.token.as_deref(), Some(loaded.config.token.as_str()));
    }

    #[test]
    fn an_empty_database_path_means_the_default() {
        let (_, paths) = fresh("server-config-empty-path");
        fs::write(
            paths.application_dir.join(CONFIG_FILE_NAME),
            serde_json::json!({ "databasePath": "  " }).to_string(),
        )
        .unwrap();

        let loaded = load_or_create(&paths).unwrap();

        assert_eq!(
            loaded.config.database_path,
            paths
                .application_dir
                .join(DATA_DIR_NAME)
                .join(db::DB_FILE_NAME)
        );
    }

    #[test]
    fn the_endpoint_url_names_the_configured_port() {
        let config = ServerConfig {
            token: String::new(),
            database_path: PathBuf::new(),
            port: 47821,
        };
        assert_eq!(config.mcp_endpoint(), "http://127.0.0.1:47821/mcp");
    }

    #[test]
    fn read_from_reports_a_missing_config_without_touching_the_disk() {
        let (root, _) = fresh("server-config-read-missing");
        let dir = root.join("empty");
        fs::create_dir_all(&dir).unwrap();

        let read = read_from(&dir);

        assert_eq!(read, ConfigRead::Missing);
        // The read creates nothing, not even the data folder.
        assert!(!dir.join(DATA_DIR_NAME).exists());
    }

    #[test]
    fn read_from_reports_a_corrupt_config_as_an_outcome() {
        let (root, _) = fresh("server-config-read-corrupt");
        let dir = root.join("app");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE_NAME), b"{ not json").unwrap();

        let read = read_from(&dir);

        assert!(matches!(read, ConfigRead::Corrupt(_)), "{read:?}");
    }

    #[test]
    fn read_from_resolves_a_complete_config_and_fills_the_defaults() {
        let (root, _) = fresh("server-config-read-loaded");
        let dir = root.join("app");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(CONFIG_FILE_NAME),
            serde_json::json!({
                "token": "ab".repeat(32),
                "databasePath": root.join("elsewhere").join("my-planner.db"),
                "port": 50_000,
            })
            .to_string(),
        )
        .unwrap();

        match read_from(&dir) {
            ConfigRead::Loaded(config) => {
                assert_eq!(config.token, "ab".repeat(32));
                assert_eq!(config.port, 50_000);
                assert_eq!(
                    config.database_path,
                    root.join("elsewhere").join("my-planner.db")
                );
            }
            other => panic!("expected a loaded config, got {other:?}"),
        }

        // A file without the optional fields still resolves concretely: the
        // default port and the portable database preview path, created in
        // name only.
        fs::write(
            dir.join(CONFIG_FILE_NAME),
            serde_json::json!({ "token": "cd".repeat(32) }).to_string(),
        )
        .unwrap();
        match read_from(&dir) {
            ConfigRead::Loaded(config) => {
                assert_eq!(config.port, DEFAULT_PORT);
                assert_eq!(
                    config.database_path,
                    dir.join(DATA_DIR_NAME).join(db::DB_FILE_NAME)
                );
            }
            other => panic!("expected a loaded config, got {other:?}"),
        }
        assert!(!dir.join(DATA_DIR_NAME).exists());
    }
}
