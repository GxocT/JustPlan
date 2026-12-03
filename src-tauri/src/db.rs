use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use rusqlite::Connection;

pub const DB_FILE_NAME: &str = "planner.db";
pub const LOG_FILE_NAME: &str = "planner.log";

pub struct DbHandle {
    pub path: PathBuf,
    pub conn: Connection,
}

/// Opens the database, preferring the portable `primary_dir` (the `data`
/// folder next to the executable) and falling back to `fallback_dir` (the OS
/// app-data directory) when the primary directory cannot be created or opened
/// for writing. The chosen path is logged to `planner.log` in that directory.
pub fn open_database(primary_dir: &Path, fallback_dir: &Path) -> Result<DbHandle, String> {
    if let Some(handle) = try_open_in(primary_dir) {
        log_chosen_path(&handle);
        return Ok(handle);
    }
    match try_open_in(fallback_dir) {
        Some(handle) => {
            log_chosen_path(&handle);
            Ok(handle)
        }
        None => Err(format!(
            "could not open the database in {} or {}",
            primary_dir.display(),
            fallback_dir.display()
        )),
    }
}

/// Opens `<dir>/planner.db`, applies the required per-connection PRAGMAs and
/// runs migrations. Returns None when the directory or the file is unusable.
fn try_open_in(dir: &Path) -> Option<DbHandle> {
    if fs::create_dir_all(dir).is_err() {
        return None;
    }
    let path = dir.join(DB_FILE_NAME);
    let conn = Connection::open(&path).ok()?;
    // rusqlite leaves foreign keys off per connection: without this the
    // project cascade delete would silently leave orphaned task rows.
    conn.pragma_update(None, "journal_mode", "WAL").ok()?;
    conn.pragma_update(None, "foreign_keys", "ON").ok()?;
    migrate(&conn).ok()?;
    Some(DbHandle { path, conn })
}

fn log_chosen_path(handle: &DbHandle) {
    let line = format!(
        "{} using database {}\n",
        Local::now().to_rfc3339(),
        handle.path.display()
    );
    eprint!("{line}");
    let log_path = handle.path.with_file_name(LOG_FILE_NAME);
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log_path) {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}

const SCHEMA_V1: &str = "
CREATE TABLE projects (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    color_index INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NULL,
    status TEXT NOT NULL CHECK(status IN ('backlog','todo','in_progress','done')),
    position INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

pub(crate) fn current_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);")?;
    let mut stmt = conn.prepare("SELECT version FROM schema_version")?;
    let versions = stmt
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    Ok(versions.into_iter().max().unwrap_or(0))
}

/// The tiny migration runner: applies every unapplied schema step in order.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version = current_version(conn)?;
    if version < 1 {
        conn.execute_batch(SCHEMA_V1)?;
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])?;
    }
    Ok(())
}

pub fn now_iso() -> String {
    Local::now().to_rfc3339()
}

/// Returns a fresh temporary directory unique to this test process.
#[cfg(test)]
pub fn temp_dir(tag: &str) -> PathBuf {
    let unique = format!(
        "time-planner-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_dir_is_preferred_when_writable() {
        let root = temp_dir("storage-primary");
        let primary = root.join("data");
        let fallback = root.join("appdata");
        let handle = open_database(&primary, &fallback).unwrap();
        assert_eq!(handle.path, primary.join(DB_FILE_NAME));
        assert!(primary.join(DB_FILE_NAME).exists());
        assert!(!fallback.exists());
    }

    #[test]
    fn falls_back_to_app_data_when_primary_is_not_writable() {
        let root = temp_dir("storage-fallback");
        // A regular file where the `data` directory should be: create_dir_all
        // must fail and the resolver must fall back to the app-data dir.
        fs::write(root.join("data"), b"not a directory").unwrap();
        let fallback = root.join("appdata");
        let handle = open_database(&root.join("data"), &fallback).unwrap();
        assert_eq!(handle.path, fallback.join(DB_FILE_NAME));
        assert!(fallback.join(DB_FILE_NAME).exists());
    }

    #[test]
    fn wal_and_foreign_keys_are_enabled_on_open() {
        let root = temp_dir("storage-pragmas");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let mode: String = handle
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        let fk: i64 = handle
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1);
    }

    #[test]
    fn chosen_path_is_logged() {
        let root = temp_dir("storage-log");
        let primary = root.join("data");
        let handle = open_database(&primary, &root.join("appdata")).unwrap();
        let log = fs::read_to_string(primary.join(LOG_FILE_NAME)).unwrap();
        assert!(log.contains(&handle.path.display().to_string()));
    }
}
