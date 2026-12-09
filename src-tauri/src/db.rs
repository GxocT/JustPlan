use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use rusqlite::{Connection, OpenFlags};

pub const DB_FILE_NAME: &str = "planner.db";
pub const LOG_FILE_NAME: &str = "planner.log";

/// Highest schema version this build understands. Databases above it are
/// rejected instead of being opened by an older build.
pub const CURRENT_SCHEMA_VERSION: i64 = 2;

#[derive(Debug)]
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

/// Opens an existing JustPlan database file without creating anything. The file
/// may have any name. Missing files, non-JustPlan databases and databases from
/// a newer build are rejected with distinct errors; older valid databases are
/// migrated.
pub fn open_existing(path: &Path) -> Result<DbHandle, String> {
    if !path.is_file() {
        return Err(format!("no database file at {}", path.display()));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    inspect_schema(&conn)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| format!("could not enable WAL on {}: {e}", path.display()))?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| format!("could not enable foreign keys on {}: {e}", path.display()))?;
    migrate(&conn)?;
    let handle = DbHandle {
        path: path.to_path_buf(),
        conn,
    };
    log_chosen_path(&handle);
    Ok(handle)
}

/// Quick, non-migrating check used by the database picker: the file must exist,
/// be a JustPlan database and its schema must not be newer than this build.
/// Never mutates the file.
pub fn validate_database(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(conn) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE) else {
        return false;
    };
    if conn.pragma_update(None, "query_only", true).is_err() {
        return false;
    }
    inspect_schema(&conn).is_ok()
}

/// Verifies that `conn` points at a JustPlan database with a schema version
/// this build understands. Read-only: it creates and migrates nothing.
fn inspect_schema(conn: &Connection) -> Result<i64, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_version')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("not a JustPlan database: {e}"))?;
    if has_table == 0 {
        return Err("not a JustPlan database: missing schema_version".to_string());
    }
    let version: Option<i64> = conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("not a JustPlan database: {e}"))?;
    let version = version
        .filter(|version| *version >= 1)
        .ok_or_else(|| "not a JustPlan database: no schema version".to_string())?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(format!(
            "database schema version {version} is newer than supported version {CURRENT_SCHEMA_VERSION}"
        ));
    }
    Ok(version)
}

fn log_chosen_path(handle: &DbHandle) {
    let line = format!(
        "{} using database {}\n",
        Local::now().to_rfc3339(),
        handle.path.display()
    );
    eprint!("{line}");
    let log_path = handle.path.with_file_name(LOG_FILE_NAME);
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}

pub(crate) const SCHEMA_V1: &str = "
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
/// Databases from a newer build are rejected instead of being touched.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    let version = current_version(conn).map_err(|e| e.to_string())?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(format!(
            "database schema version {version} is newer than supported version {CURRENT_SCHEMA_VERSION}"
        ));
    }
    if version < 1 {
        conn.execute_batch(SCHEMA_V1).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 2 {
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn now_iso() -> String {
    Local::now().to_rfc3339()
}

/// Appends a timestamped line to `planner.log` in `log_dir` and stderr. Logging
/// never fails the caller: an unwritable log is silently skipped.
pub fn log_message(log_dir: &Path, message: &str) {
    let line = format!("{} {message}\n", Local::now().to_rfc3339());
    eprint!("{line}");
    let _ = fs::create_dir_all(log_dir);
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join(LOG_FILE_NAME))
    {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}

/// Returns a fresh temporary directory unique to this test process.
#[cfg(test)]
pub fn temp_dir(tag: &str) -> PathBuf {
    let unique = format!(
        "justplan-test-{tag}-{}-{}",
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

    fn write_v1_database_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
    }

    #[test]
    fn open_existing_migrates_an_older_valid_database() {
        let root = temp_dir("open-existing-v1");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v1_database_at(&path);

        let handle = open_existing(&path).unwrap();

        assert_eq!(handle.path, path);
        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        let columns: Vec<String> = handle
            .conn
            .prepare("SELECT name FROM pragma_table_info('projects') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.contains(&"icon_image".to_string()));
    }

    #[test]
    fn open_existing_accepts_a_renamed_database_file() {
        let root = temp_dir("open-existing-renamed");
        let path = root.join("data").join("my plan.sqlite");
        write_v1_database_at(&path);

        let handle = open_existing(&path).unwrap();

        assert_eq!(handle.path, path);
        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
    }

    #[test]
    fn open_existing_rejects_a_missing_file() {
        let dir = temp_dir("open-existing-missing");
        let error = open_existing(&dir.join(DB_FILE_NAME)).unwrap_err();
        assert!(
            error.contains("no database file"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn open_existing_rejects_a_non_justplan_database() {
        let dir = temp_dir("open-existing-foreign");
        fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join(DB_FILE_NAME)).unwrap();
        conn.execute_batch("CREATE TABLE something_else (x INTEGER);")
            .unwrap();
        drop(conn);

        let error = open_existing(&dir.join(DB_FILE_NAME)).unwrap_err();
        assert!(
            error.contains("not a JustPlan database"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn open_existing_rejects_a_newer_schema() {
        let dir = temp_dir("open-existing-newer");
        fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join(DB_FILE_NAME)).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (99)", [])
            .unwrap();
        drop(conn);

        let error = open_existing(&dir.join(DB_FILE_NAME)).unwrap_err();
        assert!(error.contains("newer"), "unexpected error: {error}");
    }

    #[test]
    fn open_existing_rejects_a_file_that_is_not_sqlite() {
        let dir = temp_dir("open-existing-garbage");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(DB_FILE_NAME), b"definitely not sqlite").unwrap();

        let error = open_existing(&dir.join(DB_FILE_NAME)).unwrap_err();
        assert!(
            error.contains("not a JustPlan database"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn validate_accepts_a_current_database_without_migrating() {
        let root = temp_dir("validate-current");
        let dir = root.join("data");
        drop(open_database(&dir, &root.join("appdata")).unwrap());

        assert!(validate_database(&dir.join(DB_FILE_NAME)));
    }

    #[test]
    fn validate_accepts_an_older_renamed_database_without_migrating_it() {
        let root = temp_dir("validate-older");
        let path = root.join("data").join("archive.db");
        write_v1_database_at(&path);

        assert!(validate_database(&path));

        let conn = Connection::open(&path).unwrap();
        assert_eq!(current_version(&conn).unwrap(), 1);
    }

    #[test]
    fn validate_rejects_missing_foreign_newer_and_garbage_databases() {
        let root = temp_dir("validate-reject");

        let missing = root.join("missing");
        fs::create_dir_all(&missing).unwrap();
        assert!(!validate_database(&missing.join(DB_FILE_NAME)));

        let foreign = root.join("foreign");
        fs::create_dir_all(&foreign).unwrap();
        Connection::open(foreign.join(DB_FILE_NAME))
            .unwrap()
            .execute_batch("CREATE TABLE other (x INTEGER);")
            .unwrap();
        assert!(!validate_database(&foreign.join(DB_FILE_NAME)));

        let newer = root.join("newer");
        fs::create_dir_all(&newer).unwrap();
        let conn = Connection::open(newer.join(DB_FILE_NAME)).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (99)", [])
            .unwrap();
        drop(conn);
        assert!(!validate_database(&newer.join(DB_FILE_NAME)));

        let garbage = root.join("garbage");
        fs::create_dir_all(&garbage).unwrap();
        fs::write(garbage.join(DB_FILE_NAME), b"not sqlite").unwrap();
        assert!(!validate_database(&garbage.join(DB_FILE_NAME)));
    }
}
