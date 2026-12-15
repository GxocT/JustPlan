#[cfg(test)]
mod tests {
    use crate::db::{current_version, migrate, temp_dir};
    use rusqlite::Connection;

    #[test]
    fn first_open_creates_all_tables_at_the_current_version() {
        let dir = temp_dir("migrations");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        crate::db::migrate(&conn).unwrap();

        let version = current_version(&conn).unwrap();
        assert_eq!(version, 7);

        let names: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            names,
            vec![
                "agent_runs",
                "projects",
                "revision",
                "schema_version",
                "settings",
                // AUTOINCREMENT's bookkeeping table, created with task_attachments.
                "sqlite_sequence",
                "statuses",
                "task_attachments",
                "tasks"
            ]
        );

        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('projects') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.contains(&"icon_image".to_string()));
        assert!(columns.contains(&"workdir".to_string()));
        assert!(dir.join("planner.db").exists());
    }

    #[test]
    fn a_version_one_database_gains_the_image_column() {
        let dir = temp_dir("migrations-v1-to-v2");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.execute_batch(crate::db::SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 7);
        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('projects') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.contains(&"icon_image".to_string()));
    }

    #[test]
    fn migrate_is_idempotent() {
        let dir = temp_dir("migrations-idempotent");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), 7);
    }

    /// A database at version 5 with a seeded board, exactly what the previous
    /// build left behind.
    fn write_v5_database_with_board(conn: &Connection) {
        conn.execute_batch(crate::db::SCHEMA_V1).unwrap();
        conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute_batch("ALTER TABLE projects ADD COLUMN icon_image TEXT NULL;")
            .unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (2)", [])
            .unwrap();
        conn.execute_batch(crate::db::SCHEMA_V2_TO_V3).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (3)", [])
            .unwrap();
        conn.execute_batch(crate::db::SCHEMA_V3_TO_V4).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (4)", [])
            .unwrap();
        conn.execute_batch(crate::db::SCHEMA_V4_TO_V5).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (5)", [])
            .unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'Keep', 2, '2026-01-01T00:00:00+00:00');
             INSERT INTO tasks (id, project_id, title, description, status, position, created_at) VALUES
                 (10, 1, 'First', 'desc one', 'backlog', 0, '2026-01-02T00:00:00+00:00'),
                 (11, 1, 'Second', NULL, 'todo', 0, '2026-01-03T00:00:00+00:00');",
        )
        .unwrap();
    }

    fn task_titles(conn: &Connection) -> Vec<(i64, String)> {
        conn.prepare("SELECT id, title FROM tasks ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    #[test]
    fn a_version_five_database_keeps_its_board_through_the_attachment_step() {
        let dir = temp_dir("migrations-v5-to-v6");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        write_v5_database_with_board(&conn);
        // The task read before the migration: the regression baseline.
        let before = task_titles(&conn);
        assert_eq!(before, vec![(10, "First".to_string()), (11, "Second".to_string())]);

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 7);
        // The board survived untouched: same rows, same order, same counts.
        assert_eq!(task_titles(&conn), before);
        assert_eq!(count(&conn, "projects"), 1);
        assert_eq!(count(&conn, "statuses"), 7);
        assert_eq!(count(&conn, "tasks"), 2);
        // The new table exists and starts empty.
        assert_eq!(count(&conn, "task_attachments"), 0);
        let index_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_task_attachments_task_id'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_exists, 1);
    }
}
