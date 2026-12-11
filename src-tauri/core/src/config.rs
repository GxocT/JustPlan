use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Stable bootstrap config name: never tied to the app's display name.
pub const CONFIG_FILE_NAME: &str = "planner.config.json";

/// The bootstrap config sits outside the database, because it stores which
/// database file the app should open. A missing field means "use the portable
/// default". The path is the database file itself, so any file name works.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    pub database_path: Option<String>,
}

/// The two locations the config may live in: preferably next to the
/// executable, otherwise in the OS app-data directory.
#[derive(Clone, Debug)]
pub struct ConfigPaths {
    pub primary: PathBuf,
    pub fallback: PathBuf,
}

impl ConfigPaths {
    pub fn new(exe_dir: &Path, app_data_dir: &Path) -> Self {
        Self {
            primary: exe_dir.join(CONFIG_FILE_NAME),
            fallback: app_data_dir.join(CONFIG_FILE_NAME),
        }
    }
}

/// Reads the config, preferring the executable-adjacent file and falling back
/// to the app-data file. A missing or corrupt file is ignored and logged.
pub fn read_config(paths: &ConfigPaths) -> Option<AppConfig> {
    for path in [&paths.primary, &paths.fallback] {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!("could not read config {}: {error}", path.display());
                continue;
            }
        };
        match serde_json::from_str::<AppConfig>(&raw) {
            Ok(config) => return Some(config),
            Err(error) => {
                eprintln!("ignoring corrupt config {}: {error}", path.display());
            }
        }
    }
    None
}

/// Writes the config atomically: a temporary sibling file is renamed over the
/// target. The executable-adjacent location wins when writable; otherwise the
/// app-data location is used. Returns the path that was written.
pub fn write_config(paths: &ConfigPaths, config: &AppConfig) -> Result<PathBuf, String> {
    write_to(&paths.primary, config)
        .or_else(|primary_error| {
            eprintln!(
                "could not write config {}: {primary_error}; falling back to {}",
                paths.primary.display(),
                paths.fallback.display()
            );
            write_to(&paths.fallback, config)
        })
        .map_err(|fallback_error| format!("could not write the bootstrap config: {fallback_error}"))
}

fn write_to(path: &Path, config: &AppConfig) -> Result<PathBuf, String> {
    let contents = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    let dir = path
        .parent()
        .ok_or_else(|| "config path has no parent".to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, contents).map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(tag: &str) -> (PathBuf, ConfigPaths) {
        let root = crate::db::temp_dir(tag);
        let paths = ConfigPaths::new(&root.join("exe"), &root.join("appdata"));
        (root, paths)
    }

    #[test]
    fn config_round_trips_through_the_executable_adjacent_file() {
        let (_, paths) = paths("config-roundtrip");
        let config = AppConfig {
            database_path: Some(r"C:\Planner Data\myplan.db".to_string()),
        };

        let written = write_config(&paths, &config).unwrap();
        assert_eq!(written, paths.primary);
        assert_eq!(read_config(&paths), Some(config));
    }

    #[test]
    fn missing_config_reads_as_none() {
        let (_, paths) = paths("config-missing");
        assert_eq!(read_config(&paths), None);
    }

    #[test]
    fn corrupt_config_is_ignored() {
        let (_, paths) = paths("config-corrupt");
        fs::create_dir_all(paths.primary.parent().unwrap()).unwrap();
        fs::write(&paths.primary, "{ this is not json").unwrap();

        assert_eq!(read_config(&paths), None);
    }

    #[test]
    fn corrupt_primary_falls_back_to_the_app_data_config() {
        let (_, paths) = paths("config-corrupt-fallback");
        fs::create_dir_all(paths.primary.parent().unwrap()).unwrap();
        fs::create_dir_all(paths.fallback.parent().unwrap()).unwrap();
        fs::write(&paths.primary, "not json").unwrap();
        let config = AppConfig {
            database_path: Some("D:\\Elsewhere\\planner.db".to_string()),
        };
        fs::write(&paths.fallback, serde_json::to_string(&config).unwrap()).unwrap();

        assert_eq!(read_config(&paths), Some(config));
    }

    #[test]
    fn write_falls_back_to_app_data_when_the_executable_directory_is_unwritable() {
        let root = crate::db::temp_dir("config-unwritable-exe");
        // A regular file where the executable directory should be makes
        // `create_dir_all` fail for the primary location.
        fs::write(root.join("exe"), b"not a directory").unwrap();
        let paths = ConfigPaths {
            primary: root.join("exe").join(CONFIG_FILE_NAME),
            fallback: root.join("appdata").join(CONFIG_FILE_NAME),
        };
        let config = AppConfig {
            database_path: Some("E:\\Planner".to_string()),
        };

        let written = write_config(&paths, &config).unwrap();

        assert_eq!(written, paths.fallback);
        assert_eq!(read_config(&paths), Some(config));
    }

    #[test]
    fn write_reports_an_error_when_both_locations_are_unwritable() {
        let root = crate::db::temp_dir("config-write-failure");
        fs::write(root.join("exe"), b"not a directory").unwrap();
        fs::write(root.join("appdata"), b"not a directory").unwrap();
        let paths = ConfigPaths {
            primary: root.join("exe").join(CONFIG_FILE_NAME),
            fallback: root.join("appdata").join(CONFIG_FILE_NAME),
        };

        let error = write_config(&paths, &AppConfig::default()).unwrap_err();

        assert!(
            error.contains("could not write"),
            "unexpected error: {error}"
        );
    }
}
