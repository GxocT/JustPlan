use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use rusqlite::{Connection, OpenFlags};

pub const DB_FILE_NAME: &str = "planner.db";
pub const LOG_FILE_NAME: &str = "planner.log";

/// Highest schema version this build understands. Databases above it are
/// rejected instead of being opened by an older build.
pub const CURRENT_SCHEMA_VERSION: i64 = 12;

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

/// Opens the database at an explicit path from the server config, creating the
/// file (and its parent folder) when it does not exist, applying the required
/// per-connection PRAGMAs and running migrations.
///
/// A configured path never falls back: an unusable path is an error. An
/// existing non-empty file must be a JustPlan database, so a typo cannot
/// migrate an unrelated SQLite file; a zero-byte file counts as new.
pub fn open_at(path: &Path) -> Result<DbHandle, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let existing = path.metadata().is_ok_and(|meta| meta.len() > 0);
    let conn = Connection::open(path)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    if existing {
        inspect_schema(&conn)?;
    }
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| format!("could not enable WAL on {}: {e}", path.display()))?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| format!("could not enable foreign keys on {}: {e}", path.display()))?;
    migrate(&conn)?;
    // The caller reports the chosen path: the server logs it in its startup
    // line, so this stays quiet and does not create a second log file.
    Ok(DbHandle {
        path: path.to_path_buf(),
        conn,
    })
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

/// V2 → V3: the `statuses` table becomes the single source of truth for task
/// statuses. The whole step — seed, capacity trigger and the `tasks` rebuild —
/// runs inside one transaction (see `migrate`), so a failure part-way leaves
/// the database at version 2. The explicit column list in the copy keeps
/// `id` and `created_at`; the rebuilt `tasks` carries the foreign key and no
/// `CHECK`. The capacity cap lives only here: Rust holds no constant for it,
/// and the trigger message is count-free so changing the cap touches only SQL.
pub(crate) const SCHEMA_V2_TO_V3: &str = "
CREATE TABLE statuses (
    key TEXT PRIMARY KEY,
    position INTEGER NOT NULL,
    label_key TEXT NOT NULL
);
INSERT INTO statuses (key, position, label_key) VALUES
    ('backlog', 0, 'column.backlog'),
    ('todo', 1, 'column.todo'),
    ('in_progress', 2, 'column.inProgress'),
    ('done', 3, 'column.done');
CREATE TRIGGER statuses_capacity BEFORE INSERT ON statuses
WHEN (SELECT COUNT(*) FROM statuses) >= 5
BEGIN
    SELECT RAISE(ABORT, 'status limit reached');
END;
CREATE TABLE tasks_new (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NULL,
    status TEXT NOT NULL REFERENCES statuses(key),
    position INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
INSERT INTO tasks_new (id, project_id, title, description, status, position, created_at)
    SELECT id, project_id, title, description, status, position, created_at FROM tasks;
DROP TABLE tasks;
ALTER TABLE tasks_new RENAME TO tasks;
";

/// V3 → V4: the agent dispatch mapping. `agent_runs` links each dispatched
/// task to its OpenCode session and the directory that session was created
/// in; the project's working directory becomes the dispatch target.
/// Additive only — no existing row changes — and inert without the feature.
/// `tasks.id` survived the V3 rebuild unchanged, so the foreign key still
/// targets it; deleting a task cascades its mapping away.
pub(crate) const SCHEMA_V3_TO_V4: &str = "
CREATE TABLE agent_runs (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
ALTER TABLE projects ADD COLUMN workdir TEXT;
";

/// V4 → V5: the change revision. One row holds the counter every mutation
/// increments inside its own transaction; clients poll it instead of receiving
/// pushed events. The row is seeded at 1 so a fresh database already has a
/// value to report; reads never touch it.
pub(crate) const SCHEMA_V4_TO_V5: &str = "
CREATE TABLE revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    value INTEGER NOT NULL
);
INSERT INTO revision (id, value) VALUES (1, 1);
";

/// V5 → V6: the task attachments. Images live as BLOBs in the database, so
/// the database file stays the whole of a task's visual record; deleting a
/// task cascades its images away. `width`/`height` stay NULL in this change —
/// nothing consumes them yet — but they are part of the step now so a later
/// change populates them without a second migration. The unique constraint
/// keeps a task's order gap-free; the index serves the per-task reads.
pub(crate) const SCHEMA_V5_TO_V6: &str = "
CREATE TABLE task_attachments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    mime TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    width INTEGER NULL,
    height INTEGER NULL,
    data BLOB NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (task_id, position)
);
CREATE INDEX idx_task_attachments_task_id ON task_attachments (task_id);
";

/// V6 → V7: the flow status set. `todo` becomes `propose`, `in_progress`
/// becomes `apply`; `backlog` and `done` stay; `explore`, `verify` and
/// `archive` are new. The child side follows the rename, so every task keeps
/// id, position and creation time. Final positions are 0–6 in board order.
/// The capacity trigger moves from five rows to seven, message stays
/// count-free. `tasks.status` is a foreign key to `statuses(key)`, so the
/// step runs with `PRAGMA foreign_keys=OFF` (set outside the transaction)
/// and `PRAGMA foreign_key_check` runs inside it before the commit — any
/// failing row rolls the whole step back (see `flow_step`).
pub(crate) const SCHEMA_V6_TO_V7: &str = "
UPDATE statuses SET key = 'propose', label_key = 'column.propose' WHERE key = 'todo';
UPDATE statuses SET key = 'apply', label_key = 'column.apply' WHERE key = 'in_progress';
UPDATE tasks SET status = 'propose' WHERE status = 'todo';
UPDATE tasks SET status = 'apply' WHERE status = 'in_progress';
DROP TRIGGER statuses_capacity;
INSERT INTO statuses (key, position, label_key) VALUES
    ('explore', 1, 'column.explore'),
    ('verify', 4, 'column.verify'),
    ('archive', 5, 'column.archive');
UPDATE statuses SET position = CASE key
    WHEN 'backlog' THEN 0
    WHEN 'explore' THEN 1
    WHEN 'propose' THEN 2
    WHEN 'apply' THEN 3
    WHEN 'verify' THEN 4
    WHEN 'archive' THEN 5
    WHEN 'done' THEN 6
END;
CREATE TRIGGER statuses_capacity BEFORE INSERT ON statuses
WHEN (SELECT COUNT(*) FROM statuses) >= 7
BEGIN
    SELECT RAISE(ABORT, 'status limit reached');
END;
";

/// V7 → V8: the task chat thread. `task_messages` stores a task's agent
/// thread — user prompts, agent replies and system messages such as
/// permission questions — backfilled from the OpenCode session history.
/// `oc_message_id` is the idempotency key: the partial unique index makes a
/// repeated backfill a no-op for an already-stored server message, while
/// local-only rows keep it NULL. `session_id` names the session a
/// server message came from and stays NULL for local-only rows; messages
/// keep their old session id when a session is replaced. Deleting a task
/// cascades its thread away, like the `agent_runs` mapping.
pub(crate) const SCHEMA_V7_TO_V8: &str = "
CREATE TABLE task_messages (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'agent', 'system')),
    kind TEXT NULL CHECK (kind IN ('prompt', 'reply', 'question', 'error')),
    text TEXT NOT NULL,
    oc_message_id TEXT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_task_messages_task_id ON task_messages (task_id);
CREATE UNIQUE INDEX idx_task_messages_oc_message_id ON task_messages (oc_message_id)
    WHERE oc_message_id IS NOT NULL;
";

/// V8 → V9: the agent-ask questions. `answered_at` carries the pending
/// lifecycle of an ask question — NULL means pending, the answer path sets
/// it once the answer is delivered. The `kind` CHECK lives in the table
/// definition, so the step rebuilds the table with the widened check and
/// the new column; every row copies over untouched and the legacy
/// `question` rows (permission rows) keep NULL, away from the derivation.
/// Forward-only: the column is additive and NULL-safe.
pub(crate) const SCHEMA_V8_TO_V9: &str = "
CREATE TABLE task_messages_rebuild (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'agent', 'system')),
    kind TEXT NULL CHECK (kind IN ('prompt', 'reply', 'question', 'error', 'ask_question')),
    text TEXT NOT NULL,
    answered_at INTEGER NULL,
    oc_message_id TEXT NULL,
    created_at INTEGER NOT NULL
);
INSERT INTO task_messages_rebuild
    (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
SELECT id, task_id, session_id, role, kind, text, oc_message_id, created_at
    FROM task_messages;
DROP TABLE task_messages;
ALTER TABLE task_messages_rebuild RENAME TO task_messages;
CREATE INDEX idx_task_messages_task_id ON task_messages (task_id);
CREATE UNIQUE INDEX idx_task_messages_oc_message_id ON task_messages (oc_message_id)
    WHERE oc_message_id IS NOT NULL;
";

/// V9 → V10: the append-only run log. `agent_runs` loses the `task_id`
/// uniqueness (the PRIMARY KEY) so every dispatch appends its own row; the
/// task's current session becomes its most recent run. The step recreates the
/// table and copies every row — the old rows survive as each task's earliest
/// runs. Forward-only: an older build expects the unique constraint.
pub(crate) const SCHEMA_V9_TO_V10: &str = "
CREATE TABLE agent_runs_rebuild (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
INSERT INTO agent_runs_rebuild (task_id, session_id, directory, created_at)
    SELECT task_id, session_id, directory, created_at FROM agent_runs;
DROP TABLE agent_runs;
ALTER TABLE agent_runs_rebuild RENAME TO agent_runs;
CREATE INDEX idx_agent_runs_task_id ON agent_runs (task_id);
";

/// V10 → V11: the project rail order. `projects` gains the `position` column
/// the listing orders by (position, then id — the tie-break the tasks already
/// use). Additive only: no table rebuild, and the backfill assigns the current
/// id order in the same batch, so an existing database keeps exactly the order
/// it shows today. `add_project` appends explicitly (MAX(position) + 1), so
/// the DEFAULT 0 never collides in practice.
pub(crate) const SCHEMA_V10_TO_V11: &str = "
ALTER TABLE projects ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
UPDATE projects SET position = (SELECT COUNT(*) FROM projects p2 WHERE p2.id < projects.id);
";

/// V11 → V12: the dispatch origin of a run. `agent_runs` records the phase
/// status a dispatch was started from so a live successful completion can
/// continue into the next phase status; nullable and additive — existing rows
/// stay NULL and never auto-continue.
pub(crate) const SCHEMA_V11_TO_V12: &str = "
ALTER TABLE agent_runs ADD COLUMN dispatch_status TEXT;
";

pub fn current_version(conn: &Connection) -> rusqlite::Result<i64> {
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
    if version < 3 {
        // One transaction: the statuses seed, the capacity trigger and the
        // tasks rebuild commit together. A failure part-way rolls the whole
        // step back and the database stays at version 2.
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute_batch(SCHEMA_V2_TO_V3)
            .map_err(|e| e.to_string())?;
        tx.execute("INSERT INTO schema_version (version) VALUES (3)", [])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }
    if version < 4 {
        // Additive step: the agent_runs mapping table and the projects
        // workdir column. Both are inert without the dispatch feature.
        conn.execute_batch(SCHEMA_V3_TO_V4).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (4)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 5 {
        // Additive step: the single-row change revision, seeded at 1.
        conn.execute_batch(SCHEMA_V4_TO_V5).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (5)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 6 {
        // Additive step: the task attachment table and its task index.
        conn.execute_batch(SCHEMA_V5_TO_V6).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (6)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 7 {
        // The flow step renames parent keys that live `tasks.status` rows
        // reference, so enforcement goes off around the single transaction;
        // the foreign-key check inside the step fails it on any violation.
        conn.pragma_update(None, "foreign_keys", "OFF")
            .map_err(|e| e.to_string())?;
        let result = flow_step(conn);
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| e.to_string())?;
        result?;
    }
    if version < 8 {
        // Additive step: the task chat thread table with its task index and
        // the partial unique index that makes backfill upserts idempotent.
        conn.execute_batch(SCHEMA_V7_TO_V8).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (8)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 9 {
        // The rebuild step (answered_at + the widened kind check) runs as one
        // transaction with enforcement off around it: a failure part-way
        // leaves the database at version 8, never half-rebuilt.
        conn.pragma_update(None, "foreign_keys", "OFF")
            .map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            tx.execute_batch(SCHEMA_V8_TO_V9).map_err(|e| e.to_string())?;
            tx.execute("INSERT INTO schema_version (version) VALUES (9)", [])
                .map_err(|e| e.to_string())?;
            Ok(())
        })();
        match result {
            Ok(()) => tx.commit().map_err(|e| e.to_string())?,
            Err(error) => {
                let _ = tx.rollback();
                conn.pragma_update(None, "foreign_keys", "ON")
                    .map_err(|e| e.to_string())?;
                return Err(error);
            }
        }
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| e.to_string())?;
    }
    if version < 10 {
        // The rebuild step (dropping the task_id uniqueness) runs as one
        // transaction with enforcement off around it: a failure part-way
        // leaves the database at version 9, never half-rebuilt.
        conn.pragma_update(None, "foreign_keys", "OFF")
            .map_err(|e| e.to_string())?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            tx.execute_batch(SCHEMA_V9_TO_V10).map_err(|e| e.to_string())?;
            tx.execute("INSERT INTO schema_version (version) VALUES (10)", [])
                .map_err(|e| e.to_string())?;
            Ok(())
        })();
        match result {
            Ok(()) => tx.commit().map_err(|e| e.to_string())?,
            Err(error) => {
                let _ = tx.rollback();
                conn.pragma_update(None, "foreign_keys", "ON")
                    .map_err(|e| e.to_string())?;
                return Err(error);
            }
        }
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| e.to_string())?;
    }
    if version < 11 {
        // Additive step: the project rail order. The column and the id-order
        // backfill run in one batch, so ordering can never degrade to an
        // all-zeros column.
        conn.execute_batch(SCHEMA_V10_TO_V11).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (11)", [])
            .map_err(|e| e.to_string())?;
    }
    if version < 12 {
        // Additive step: the dispatch origin on each run record. Existing
        // rows stay NULL and never auto-continue.
        conn.execute_batch(SCHEMA_V11_TO_V12).map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO schema_version (version) VALUES (12)", [])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Applies the V6 → V7 flow step as one transaction: renames, inserts,
/// positions and the trigger swap commit together, and the step only commits
/// when `PRAGMA foreign_key_check` reports no violations. A failure rolls the
/// whole step back and the database stays at version 6.
fn flow_step(conn: &Connection) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        tx.execute_batch(SCHEMA_V6_TO_V7).map_err(|e| e.to_string())?;
        let violations: Vec<(String, i64)> = tx
            .prepare("PRAGMA foreign_key_check")
            .map_err(|e| e.to_string())?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if !violations.is_empty() {
            return Err(format!(
                "flow step left foreign-key violations: {violations:?}"
            ));
        }
        tx.execute("INSERT INTO schema_version (version) VALUES (7)", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    match result {
        Ok(()) => tx.commit().map_err(|e| e.to_string()),
        Err(error) => {
            let _ = tx.rollback();
            Err(error)
        }
    }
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
///
/// Available to the whole workspace's tests through the `test-util` feature;
/// never called by production code.
#[cfg(any(test, feature = "test-util"))]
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

    #[test]
    fn open_at_creates_the_file_and_its_folder() {
        let root = temp_dir("storage-open-at");
        let path = root.join("nested").join("data").join("planner.db");

        let handle = open_at(&path).unwrap();

        assert_eq!(handle.path, path);
        assert!(path.is_file());
        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
    }

    #[test]
    fn open_at_migrates_an_existing_justplan_database() {
        let root = temp_dir("storage-open-at-migrate");
        let path = root.join("old").join("renamed.db");
        write_v1_database_at(&path);

        let handle = open_at(&path).unwrap();

        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
    }

    #[test]
    fn open_at_refuses_a_foreign_database() {
        let root = temp_dir("storage-open-at-foreign");
        let path = root.join("foreign.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE notes (body TEXT);").unwrap();
        drop(conn);

        let error = open_at(&path).unwrap_err();

        assert!(
            error.contains("not a JustPlan database"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn open_at_fails_when_the_folder_cannot_be_created() {
        let root = temp_dir("storage-open-at-blocked");
        let blocked = root.join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();

        let error = open_at(&blocked.join("planner.db")).unwrap_err();

        assert!(
            error.contains("could not create"),
            "unexpected error: {error}"
        );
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

    fn write_v2_database_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .unwrap();
    }

    /// A database at version 3, exactly what the previous build left: the
    /// V1 tables, the icon column, the statuses seed and the rebuilt tasks.
    fn write_v3_database_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V2_TO_V3).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (3)", [])
            .unwrap();
    }

    /// A database at version 5, exactly what the previous build left: every
    /// step up to the change revision applied, with a seeded board.
    fn write_v5_database_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V2_TO_V3).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (3)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V3_TO_V4).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (4)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V4_TO_V5).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (5)", [])
            .unwrap();
        seed_v2_board(&conn);
    }

    /// A database at version 6, exactly what the previous build left: every
    /// step up to the attachments applied, with a seeded board on the old keys.
    fn write_v6_database_at(path: &Path) {
        write_v5_database_at(path);
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V5_TO_V6).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (6)", [])
            .unwrap();
    }

    /// A database at version 9, exactly what the previous build left: every
    /// step up to the agent-ask rebuild applied, with a seeded board on the
    /// final keys and one run row per task.
    fn write_v9_database_at(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V2_TO_V3).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (3)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V3_TO_V4).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (4)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V4_TO_V5).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (5)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V5_TO_V6).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (6)", [])
            .unwrap();
        // The flow step renames parent keys tasks reference: enforcement off.
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(SCHEMA_V6_TO_V7).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (7)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V7_TO_V8).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (8)", [])
            .unwrap();
        conn.execute_batch(SCHEMA_V8_TO_V9).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (9)", [])
            .unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'P', 0, '2026-01-01T00:00:00+00:00');
             INSERT INTO tasks (id, project_id, title, description, status, position, created_at) VALUES
                 (10, 1, 'First', NULL, 'propose', 0, '2026-01-02T00:00:00+00:00'),
                 (11, 1, 'Second', NULL, 'apply', 0, '2026-01-03T00:00:00+00:00');
             INSERT INTO agent_runs (task_id, session_id, directory, created_at) VALUES
                 ('10', 'ses_ten', 'C:\\work', 1700000000),
                 ('11', 'ses_eleven', 'D:\\other', 1700000001);",
        )
        .unwrap();
    }

    fn seed_v2_board(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'Keep', 2, '2026-01-01T00:00:00+00:00');
             INSERT INTO tasks (id, project_id, title, description, status, position, created_at) VALUES
                 (10, 1, 'First', 'desc one', 'backlog', 0, '2026-01-02T00:00:00+00:00'),
                 (11, 1, 'Second', NULL, 'todo', 0, '2026-01-03T00:00:00+00:00'),
                 (12, 1, 'Third', 'desc three', 'in_progress', 1, '2026-01-04T00:00:00+00:00'),
                 (13, 1, 'Fourth', '', 'done', 0, '2026-01-05T00:00:00+00:00');",
        )
        .unwrap();
    }

    fn schema_snapshot(conn: &Connection) -> Vec<(String, String, String)> {
        conn.prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    type TaskRow = (i64, i64, String, Option<String>, String, i64, String);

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

    #[test]
    fn status_capacity_trigger_rejects_inserts_past_the_limit() {
        let root = temp_dir("status-capacity");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = &handle.conn;
        let seeded: i64 = conn
            .query_row("SELECT COUNT(*) FROM statuses", [], |row| row.get(0))
            .unwrap();
        assert!(seeded >= 2, "the seed must leave room to test the cap");

        // The seeded set sits at the cap: the next insert is rejected.
        let err = conn
            .execute(
                "INSERT INTO statuses (key, position, label_key) VALUES ('extra-0', 100, 'column.extra')",
                [],
            )
            .unwrap_err();
        assert_eq!(
            err.sqlite_extended_error_code(),
            Some(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string().contains("status limit reached"),
            "unexpected message: {err}"
        );

        // The rejected insert left the table unchanged, and the next insert
        // is rejected too.
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM statuses", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, seeded);
        assert!(conn
            .execute(
                "INSERT INTO statuses (key, position, label_key) VALUES ('extra-again', 200, 'column.extra')",
                [],
            )
            .is_err());
        let count_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM statuses", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count_after, count);

        // Capacity is restored once an unreferenced row is removed.
        conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO statuses (key, position, label_key) VALUES ('extra-0', 100, 'column.extra')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn v3_migration_preserves_every_task_row_and_value() {
        let root = temp_dir("v3-upgrade-rows");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v2_database_at(&path);
        {
            let conn = Connection::open(&path).unwrap();
            seed_v2_board(&conn);
        }

        let handle = open_existing(&path).unwrap();

        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        let rows: Vec<TaskRow> = handle
            .conn
            .prepare(
                "SELECT id, project_id, title, description, status, position, created_at
                 FROM tasks ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    10,
                    1,
                    "First".to_string(),
                    Some("desc one".to_string()),
                    "backlog".to_string(),
                    0,
                    "2026-01-02T00:00:00+00:00".to_string()
                ),
                (
                    11,
                    1,
                    "Second".to_string(),
                    None,
                    "propose".to_string(),
                    0,
                    "2026-01-03T00:00:00+00:00".to_string()
                ),
                (
                    12,
                    1,
                    "Third".to_string(),
                    Some("desc three".to_string()),
                    "apply".to_string(),
                    1,
                    "2026-01-04T00:00:00+00:00".to_string()
                ),
                (
                    13,
                    1,
                    "Fourth".to_string(),
                    Some(String::new()),
                    "done".to_string(),
                    0,
                    "2026-01-05T00:00:00+00:00".to_string()
                ),
            ]
        );
        let project: (String, i64, String, Option<String>) = handle
            .conn
            .query_row(
                "SELECT name, color_index, created_at, icon_image FROM projects",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            project,
            (
                "Keep".to_string(),
                2,
                "2026-01-01T00:00:00+00:00".to_string(),
                None
            )
        );
    }

    #[test]
    fn fresh_install_ends_with_the_identical_schema() {
        let root = temp_dir("v3-fresh-schema");
        let fresh = open_database(&root.join("data"), &root.join("appdata")).unwrap();

        let upgraded_path = root.join("upgrade").join(DB_FILE_NAME);
        write_v2_database_at(&upgraded_path);
        {
            let conn = Connection::open(&upgraded_path).unwrap();
            seed_v2_board(&conn);
        }
        let upgraded = open_existing(&upgraded_path).unwrap();

        assert_eq!(
            current_version(&fresh.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        let seeded: Vec<(String, i64, String)> = fresh
            .conn
            .prepare("SELECT key, position, label_key FROM statuses ORDER BY position, key")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            seeded,
            vec![
                ("backlog".to_string(), 0, "column.backlog".to_string()),
                ("explore".to_string(), 1, "column.explore".to_string()),
                ("propose".to_string(), 2, "column.propose".to_string()),
                ("apply".to_string(), 3, "column.apply".to_string()),
                ("verify".to_string(), 4, "column.verify".to_string()),
                ("archive".to_string(), 5, "column.archive".to_string()),
                ("done".to_string(), 6, "column.done".to_string()),
            ]
        );
        assert_eq!(
            schema_snapshot(&fresh.conn),
            schema_snapshot(&upgraded.conn)
        );
    }

    #[test]
    fn a_failing_v3_step_leaves_the_database_at_version_two() {
        let root = temp_dir("v3-failed-step");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v2_database_at(&path);
        {
            let conn = Connection::open(&path).unwrap();
            seed_v2_board(&conn);
            // A conflicting object makes the rebuild fail part-way through the
            // step, after the statuses seed and the trigger already ran.
            conn.execute_batch("CREATE TABLE tasks_new (blocker INTEGER);")
                .unwrap();
        }

        let error = open_existing(&path).unwrap_err();
        assert!(error.contains("tasks_new"), "unexpected error: {error}");

        let conn = Connection::open(&path).unwrap();
        assert_eq!(current_version(&conn).unwrap(), 2);
        // The transaction rolled the whole step back: no statuses table, no
        // capacity trigger, and the original tasks table is untouched.
        let statuses_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'statuses'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(statuses_exists, 0);
        let trigger_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(trigger_exists, 0);
        let tasks: Vec<(i64, String)> = conn
            .prepare("SELECT id, status FROM tasks ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tasks,
            vec![
                (10, "backlog".to_string()),
                (11, "todo".to_string()),
                (12, "in_progress".to_string()),
                (13, "done".to_string()),
            ]
        );
        // The conflicting placeholder survived untouched.
        let blocker: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('tasks_new') WHERE name = 'blocker'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(blocker, 1);
    }

    #[test]
    fn rebuilt_schema_enforces_the_status_foreign_key() {
        let root = temp_dir("v3-schema-e2e");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = &handle.conn;

        // The foreign-key check reports no violations.
        let violations: Vec<(String, i64)> = conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            violations.is_empty(),
            "unexpected foreign-key violations: {violations:?}"
        );

        // The rebuilt table keeps its columns and carries no status CHECK.
        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('tasks') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            columns,
            vec![
                "id",
                "project_id",
                "title",
                "description",
                "status",
                "position",
                "created_at"
            ]
        );
        let tasks_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tasks'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            !tasks_sql.to_ascii_lowercase().contains("check"),
            "unexpected CHECK in the tasks schema: {tasks_sql}"
        );

        // A task write with a status absent from the table fails.
        conn.execute(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'P', 0, '2026-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        let err = conn
            .execute(
                "INSERT INTO tasks (project_id, title, description, status, position, created_at)
                 VALUES (1, 'Ghost', NULL, 'ghost', 0, '2026-01-02T00:00:00+00:00')",
                [],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("FOREIGN KEY constraint failed"),
            "unexpected error: {err}"
        );
        let task_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(task_count, 0);

        // Deleting a status that tasks still reference fails, and both tables
        // remain unchanged.
        conn.execute(
            "INSERT INTO tasks (project_id, title, description, status, position, created_at)
             VALUES (1, 'Real', NULL, 'propose', 0, '2026-01-03T00:00:00+00:00')",
            [],
        )
        .unwrap();
        let err = conn
            .execute("DELETE FROM statuses WHERE key = 'propose'", [])
            .unwrap_err();
        assert!(
            err.to_string().contains("FOREIGN KEY constraint failed"),
            "unexpected error: {err}"
        );
        let status_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM statuses", [], |row| row.get(0))
            .unwrap();
        assert_eq!(status_count, 7);
        let task_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(task_count, 1);
    }

    #[test]
    fn v4_migration_upgrades_a_v3_database_in_place() {
        let root = temp_dir("v4-upgrade");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v3_database_at(&path);
        {
            let conn = Connection::open(&path).unwrap();
            seed_v2_board(&conn);
        }

        let handle = open_existing(&path).unwrap();

        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        // The tasks survived the upgrade untouched.
        let tasks: Vec<(i64, String)> = handle
            .conn
            .prepare("SELECT id, status FROM tasks ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tasks,
            vec![
                (10, "backlog".to_string()),
                (11, "propose".to_string()),
                (12, "apply".to_string()),
                (13, "done".to_string()),
            ]
        );
        // The projects table gained the working-directory column.
        let columns: Vec<String> = handle
            .conn
            .prepare("SELECT name FROM pragma_table_info('projects') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.contains(&"workdir".to_string()));
        // The mapping table exists and starts empty.
        let runs: i64 = handle
            .conn
            .query_row("SELECT COUNT(*) FROM agent_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(runs, 0);
    }

    #[test]
    fn deleting_a_task_removes_its_agent_run_mapping() {
        let root = temp_dir("v4-cascade");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = &handle.conn;
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'P', 0, '2026-01-01T00:00:00+00:00');
             INSERT INTO tasks (id, project_id, title, description, status, position, created_at)
             VALUES (10, 1, 'T', NULL, 'propose', 0, '2026-01-02T00:00:00+00:00');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_runs (task_id, session_id, directory, created_at)
             VALUES ('10', 'ses_x', 'C:\\work', 1700000000)",
            [],
        )
        .unwrap();

        // The mapping resolves through the foreign key: the TEXT task id
        // matches the INTEGER tasks row.
        let joined: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_runs r JOIN tasks t ON r.task_id = t.id",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(joined, 1);

        // Deleting the task cascades the mapping away.
        conn.execute("DELETE FROM tasks WHERE id = 10", []).unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM agent_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn v6_migration_creates_the_attachment_table_and_index() {
        let root = temp_dir("v6-upgrade");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v5_database_at(&path);

        let handle = open_existing(&path).unwrap();

        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        let table_exists: i64 = handle
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'task_attachments'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 1, "the task_attachments table must exist");
        let index_exists: i64 = handle
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_task_attachments_task_id'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_exists, 1, "the task_id index must exist");
        // The table starts empty and carries the columns the step defines.
        let rows: i64 = handle
            .conn
            .query_row("SELECT COUNT(*) FROM task_attachments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        let columns: Vec<String> = handle
            .conn
            .prepare("SELECT name FROM pragma_table_info('task_attachments') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            columns,
            vec![
                "id",
                "task_id",
                "position",
                "mime",
                "byte_size",
                "width",
                "height",
                "data",
                "created_at",
            ]
        );
    }

    #[test]
    fn v10_migration_keeps_every_run_and_appends_a_second_one() {
        let root = temp_dir("v10-upgrade");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v9_database_at(&path);

        let handle = open_existing(&path).unwrap();
        let conn = &handle.conn;

        assert_eq!(
            current_version(conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        // Every pre-migration run survived the rebuild untouched.
        let rows: Vec<(String, String, String, i64)> = conn
            .prepare("SELECT task_id, session_id, directory, created_at FROM agent_runs ORDER BY task_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("10".to_string(), "ses_ten".to_string(), "C:\\work".to_string(), 1700000000),
                ("11".to_string(), "ses_eleven".to_string(), "D:\\other".to_string(), 1700000001),
            ]
        );
        // The task_id uniqueness is gone: a second run for the same task
        // appends instead of conflicting.
        conn.execute(
            "INSERT INTO agent_runs (task_id, session_id, directory, created_at)
             VALUES ('10', 'ses_ten_two', 'C:\\work', 1700000002)",
            [],
        )
        .unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_runs WHERE task_id = '10'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn v7_flow_upgrade_remaps_keys_and_keeps_every_task() {
        let root = temp_dir("v7-upgrade");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v6_database_at(&path);

        let handle = open_existing(&path).unwrap();
        let conn = &handle.conn;

        assert_eq!(current_version(conn).unwrap(), CURRENT_SCHEMA_VERSION);

        // The statuses table holds the seven flow keys in board order.
        let statuses: Vec<(String, i64, String)> = conn
            .prepare("SELECT key, position, label_key FROM statuses ORDER BY position, key")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            statuses,
            vec![
                ("backlog".to_string(), 0, "column.backlog".to_string()),
                ("explore".to_string(), 1, "column.explore".to_string()),
                ("propose".to_string(), 2, "column.propose".to_string()),
                ("apply".to_string(), 3, "column.apply".to_string()),
                ("verify".to_string(), 4, "column.verify".to_string()),
                ("archive".to_string(), 5, "column.archive".to_string()),
                ("done".to_string(), 6, "column.done".to_string()),
            ]
        );

        // Every task keeps id, position and creation time and lands on the
        // renamed key; no task is lost.
        let tasks: Vec<TaskRow> = conn
            .prepare(
                "SELECT id, project_id, title, description, status, position, created_at
                 FROM tasks ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tasks,
            vec![
                (
                    10,
                    1,
                    "First".to_string(),
                    Some("desc one".to_string()),
                    "backlog".to_string(),
                    0,
                    "2026-01-02T00:00:00+00:00".to_string()
                ),
                (
                    11,
                    1,
                    "Second".to_string(),
                    None,
                    "propose".to_string(),
                    0,
                    "2026-01-03T00:00:00+00:00".to_string()
                ),
                (
                    12,
                    1,
                    "Third".to_string(),
                    Some("desc three".to_string()),
                    "apply".to_string(),
                    1,
                    "2026-01-04T00:00:00+00:00".to_string()
                ),
                (
                    13,
                    1,
                    "Fourth".to_string(),
                    Some(String::new()),
                    "done".to_string(),
                    0,
                    "2026-01-05T00:00:00+00:00".to_string()
                ),
            ]
        );

        // The rename left no orphaned child rows.
        let violations: Vec<(String, i64)> = conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            violations.is_empty(),
            "unexpected foreign-key violations: {violations:?}"
        );

        // The capacity trigger rejects an eighth row ...
        let err = conn
            .execute(
                "INSERT INTO statuses (key, position, label_key) VALUES ('extra', 7, 'column.extra')",
                [],
            )
            .unwrap_err();
        assert_eq!(
            err.sqlite_extended_error_code(),
            Some(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string().contains("status limit reached"),
            "unexpected message: {err}"
        );

        // ... and capacity is restored once an unreferenced row is removed.
        conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO statuses (key, position, label_key) VALUES ('extra', 7, 'column.extra')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn a_failing_v7_step_leaves_the_database_at_version_six() {
        let root = temp_dir("v7-failed-step");
        let path = root.join("data").join(DB_FILE_NAME);
        write_v6_database_at(&path);
        {
            let conn = Connection::open(&path).unwrap();
            // A conflicting trigger makes the flow step fail part-way through,
            // after the renames already ran.
            conn.execute_batch(
                "CREATE TRIGGER blocker BEFORE INSERT ON statuses
                 BEGIN
                     SELECT RAISE(ABORT, 'blocked');
                 END;",
            )
            .unwrap();
        }

        let error = open_existing(&path).unwrap_err();
        assert!(error.contains("blocked"), "unexpected error: {error}");

        let conn = Connection::open(&path).unwrap();
        assert_eq!(current_version(&conn).unwrap(), 6);
        // The transaction rolled the whole step back: the old keys are intact.
        let keys: Vec<String> = conn
            .prepare("SELECT key FROM statuses ORDER BY position, key")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            keys,
            vec![
                "backlog".to_string(),
                "todo".to_string(),
                "in_progress".to_string(),
                "done".to_string()
            ]
        );
        let tasks: Vec<(i64, String)> = conn
            .prepare("SELECT id, status FROM tasks ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tasks,
            vec![
                (10, "backlog".to_string()),
                (11, "todo".to_string()),
                (12, "in_progress".to_string()),
                (13, "done".to_string()),
            ]
        );
        // The conflicting placeholder survived untouched.
        let blocker: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = 'blocker'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(blocker, 1);
    }

    #[test]
    fn an_agent_run_mapping_requires_an_existing_task() {
        let root = temp_dir("v4-fk");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = &handle.conn;

        let error = conn
            .execute(
                "INSERT INTO agent_runs (task_id, session_id, directory, created_at)
                 VALUES ('999', 'ses_x', 'C:\\work', 1700000000)",
                [],
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("FOREIGN KEY constraint failed"),
            "unexpected error: {error}"
        );
    }
}
