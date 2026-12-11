//! The change revision the clients poll.
//!
//! A single row holds a counter that every mutation increments inside its own
//! transaction, so a committed change and its revision are one unit: a reader
//! never sees a revision without the data, nor data without the revision.
//! Reads touch nothing. The row lives in the database, so the value survives a
//! server restart — a lower value on the client therefore means "a different
//! database", which is exactly when a full reload is right.

use rusqlite::Connection;

/// The current revision. A fresh database starts at 1.
pub fn current(conn: &Connection) -> Result<i64, String> {
    conn.query_row("SELECT value FROM revision WHERE id = 1", [], |row| {
        row.get(0)
    })
    .map_err(|error| format!("could not read the change revision: {error}"))
}

/// Advances by one; only [`with_mutation`] calls this.
fn bump(conn: &Connection) -> Result<(), String> {
    let changed = conn
        .execute("UPDATE revision SET value = value + 1 WHERE id = 1", [])
        .map_err(|error| format!("could not advance the change revision: {error}"))?;
    if changed != 1 {
        return Err("the change revision row is missing".to_string());
    }
    Ok(())
}

/// Runs one mutation and the revision bump in a single transaction: either
/// both land or neither does. An `Err` from `mutate` rolls the work back, so a
/// rejected call never advances the revision.
pub fn with_mutation<T>(
    conn: &Connection,
    mutate: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| format!("could not start a transaction: {error}"))?;
    let value = mutate(&tx)?;
    bump(&tx)?;
    tx.commit()
        .map_err(|error| format!("could not commit the mutation: {error}"))?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{CURRENT_SCHEMA_VERSION, current_version, open_at, temp_dir};
    use std::path::{Path, PathBuf};

    fn database(tag: &str) -> (PathBuf, Connection) {
        let dir = temp_dir(tag);
        let path = dir.join("data").join("planner.db");
        let handle = open_at(&path).unwrap();
        (path, handle.conn)
    }

    /// A version-1 JustPlan file, as an existing installation would have it.
    fn write_v1_database_at(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
    }

    const ADD_PROJECT: &str =
        "INSERT INTO projects (name, color_index, created_at) VALUES ('Garden', 0, 'now')";

    #[test]
    fn a_fresh_database_starts_at_revision_one() {
        let (_, conn) = database("revision-fresh");
        assert_eq!(current(&conn).unwrap(), 1);
    }

    #[test]
    fn a_wrapped_mutation_advances_the_revision_and_a_read_leaves_it_alone() {
        let (_, conn) = database("revision-mutation");
        let before = current(&conn).unwrap();

        with_mutation(&conn, |conn| {
            conn.execute(ADD_PROJECT, []).map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();
        let after = current(&conn).unwrap();
        assert!(after > before, "the revision did not advance");

        // A read, even one wrapped by the caller, changes nothing.
        let projects: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(projects, 1);
        assert_eq!(current(&conn).unwrap(), after);
    }

    #[test]
    fn a_rejected_mutation_rolls_back_without_advancing_the_revision() {
        let (_, conn) = database("revision-rejected");
        let before = current(&conn).unwrap();

        let error = with_mutation(&conn, |conn| {
            conn.execute(ADD_PROJECT, []).map_err(|e| e.to_string())?;
            Err::<(), String>("rejected".to_string())
        })
        .unwrap_err();

        assert_eq!(error, "rejected");
        assert_eq!(current(&conn).unwrap(), before);
        let projects: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(projects, 0, "the rejected row must be rolled back");
    }

    #[test]
    fn the_revision_survives_a_restart() {
        let (path, conn) = database("revision-restart");
        with_mutation(&conn, |conn| {
            conn.execute(ADD_PROJECT, []).map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();
        let before = current(&conn).unwrap();
        drop(conn);

        let reopened = open_at(&path).unwrap();

        assert_eq!(current(&reopened.conn).unwrap(), before);
    }

    #[test]
    fn an_upgraded_database_gains_the_revision_row() {
        let dir = temp_dir("revision-upgrade");
        let path = dir.join("planner.db");
        write_v1_database_at(&path);

        let handle = open_at(&path).unwrap();

        assert_eq!(
            current_version(&handle.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(current(&handle.conn).unwrap(), 1);
    }
}
