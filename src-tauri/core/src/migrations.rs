#[cfg(test)]
mod tests {
    use crate::db::{current_version, migrate, temp_dir};
    use rusqlite::{params, Connection};

    #[test]
    fn first_open_creates_all_tables_at_the_current_version() {
        let dir = temp_dir("migrations");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        crate::db::migrate(&conn).unwrap();

        let version = current_version(&conn).unwrap();
        assert_eq!(version, 12);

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
                "task_messages",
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

        assert_eq!(current_version(&conn).unwrap(), 12);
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
        assert_eq!(current_version(&conn).unwrap(), 12);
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

        assert_eq!(current_version(&conn).unwrap(), 12);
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

    /// A database at version 7 with a seeded board: the v5 board plus the
    /// flow step, exactly what the previous build left behind.
    fn write_v7_database_with_board(conn: &Connection) {
        write_v5_database_with_board(conn);
        // The flow step renames parent keys that `tasks.status` rows
        // reference, so the helper mirrors `migrate`: enforcement off
        // around the step.
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(crate::db::SCHEMA_V6_TO_V7).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (7)", [])
            .unwrap();
    }

    #[test]
    fn a_version_seven_database_gains_the_thread_table_in_place() {
        let dir = temp_dir("migrations-v7-to-v8");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        write_v7_database_with_board(&conn);
        let before = task_titles(&conn);

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 12);
        // The board survived the additive step untouched.
        assert_eq!(task_titles(&conn), before);
        assert_eq!(count(&conn, "task_messages"), 0);
        let indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index'
                 AND name IN ('idx_task_messages_task_id', 'idx_task_messages_oc_message_id')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexes, 2);
    }

    /// A database at version 8 with thread rows: the v7 board plus the
    /// thread table and the legacy rows, exactly what the previous build
    /// left behind.
    fn write_v8_database_with_thread_rows(conn: &Connection) {
        write_v7_database_with_board(conn);
        conn.execute_batch(crate::db::SCHEMA_V7_TO_V8).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (8)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO task_messages (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES ('m1', '10', 'ses_a', 'system', 'question', 'allow?', NULL, 1),
                    ('m2', '10', 'ses_a', 'user', 'prompt', 'go', 'msg_1', 2)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn a_version_eight_database_gains_the_answered_column_in_place() {
        let dir = temp_dir("migrations-v8-to-v9");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        write_v8_database_with_thread_rows(&conn);
        let before = task_titles(&conn);

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 12);
        // The board survived the rebuild untouched.
        assert_eq!(task_titles(&conn), before);
        // The thread rows survived with their identity and kinds; the
        // legacy rows keep answered_at NULL, away from the pending
        // derivation.
        let rows: Vec<(String, Option<String>, Option<i64>)> = conn
            .prepare("SELECT id, kind, answered_at FROM task_messages ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("m1".to_string(), Some("question".to_string()), None),
                ("m2".to_string(), Some("prompt".to_string()), None),
            ]
        );
        // The widened check accepts the ask kind with a pending NULL.
        conn.execute(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, answered_at, oc_message_id, created_at)
             VALUES ('m3', '10', NULL, 'agent', 'ask_question', 'Which one?', NULL, NULL, 3)",
            [],
        )
        .unwrap();
        // The indexes came back with the rebuild.
        let indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index'
                 AND name IN ('idx_task_messages_task_id', 'idx_task_messages_oc_message_id')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexes, 2);
    }

    /// A database at version 10, exactly what the previous build left: every
    /// step up to the append-only run log applied, with three projects seeded
    /// in an insertion order that differs from their id order.
    fn write_v10_database_with_projects(conn: &Connection) {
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
        conn.execute_batch(crate::db::SCHEMA_V5_TO_V6).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (6)", [])
            .unwrap();
        // The flow step renames parent keys tasks reference: enforcement off.
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(crate::db::SCHEMA_V6_TO_V7).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (7)", [])
            .unwrap();
        conn.execute_batch(crate::db::SCHEMA_V7_TO_V8).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (8)", [])
            .unwrap();
        conn.execute_batch(crate::db::SCHEMA_V8_TO_V9).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (9)", [])
            .unwrap();
        // The rebuild step (dropping the task_id uniqueness): enforcement off.
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(crate::db::SCHEMA_V9_TO_V10).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (10)", [])
            .unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at) VALUES
                (3, 'Third', 0, '2026-01-01T00:00:00+00:00'),
                (1, 'First', 0, '2026-01-02T00:00:00+00:00'),
                (2, 'Second', 0, '2026-01-03T00:00:00+00:00');",
        )
        .unwrap();
    }

    #[test]
    fn a_version_ten_database_backfills_project_positions_in_id_order() {
        let dir = temp_dir("migrations-v10-to-v11");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        write_v10_database_with_projects(&conn);

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 12);
        // The backfill follows the id order, gap-free from 0 — not the
        // insertion order the projects were written in.
        let rows: Vec<(i64, i64)> = conn
            .prepare("SELECT id, position FROM projects ORDER BY position, id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows, vec![(1, 0), (2, 1), (3, 2)]);
        // The listing keeps the id order the column carries.
        let listed: Vec<i64> = crate::projects::list_projects(&conn)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(listed, vec![1, 2, 3]);
    }

    #[test]
    fn a_version_eleven_database_gains_null_dispatch_status_on_existing_runs() {
        let dir = temp_dir("migrations-v11-to-v12");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        write_v10_database_with_projects(&conn);
        conn.execute_batch(crate::db::SCHEMA_V10_TO_V11).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (11)", [])
            .unwrap();
        conn.execute_batch(
            "INSERT INTO tasks (id, project_id, title, status, position, created_at)
             VALUES (10, 1, 'Task', 'propose', 0, '2026-01-02T00:00:00+00:00');
             INSERT INTO agent_runs (task_id, session_id, directory, created_at)
             VALUES ('10', 'ses_old', 'C:\\work', 1);",
        )
        .unwrap();

        migrate(&conn).unwrap();

        assert_eq!(current_version(&conn).unwrap(), 12);
        let rows: Vec<(String, Option<String>)> = conn
            .prepare("SELECT session_id, dispatch_status FROM agent_runs ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows, vec![("ses_old".to_string(), None)]);
        // The new column accepts a phase status on later runs.
        conn.execute(
            "INSERT INTO agent_runs (task_id, session_id, directory, created_at, dispatch_status)
             VALUES ('10', 'ses_new', 'C:\\work', 2, 'apply')",
            [],
        )
        .unwrap();
    }

    /// Seeds one project and task on a fully migrated database and enables
    /// foreign keys, so the cascade behaves like the server.
    fn seeded_for_thread_messages(tag: &str) -> Connection {
        let dir = temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        migrate(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, color_index, created_at)
             VALUES (1, 'Work', 0, '2026-01-01T00:00:00+00:00');
             INSERT INTO tasks (id, project_id, title, status, position, created_at)
             VALUES (10, 1, 'Task', 'backlog', 0, '2026-01-02T00:00:00+00:00');",
        )
        .unwrap();
        conn
    }

    fn insert_thread_message(
        conn: &Connection,
        id: &str,
        session_id: Option<&str>,
        oc_message_id: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO task_messages (id, task_id, session_id, role, text, oc_message_id, created_at)
             VALUES (?1, '10', ?2, 'agent', 'text', ?3, 1)",
            params![id, session_id, oc_message_id],
        )
        .unwrap();
    }

    #[test]
    fn upserts_by_oc_message_id_are_idempotent_and_local_rows_stay_free() {
        let conn = seeded_for_thread_messages("thread-messages-idempotent");

        insert_thread_message(&conn, "m1", Some("ses_a"), Some("msg_1"));
        // The same server message stored again — e.g. relay and backfill
        // both write it: the partial unique index turns the repeat into a
        // no-op instead of a second row.
        conn.execute(
            "INSERT OR IGNORE INTO task_messages
                (id, task_id, session_id, role, text, oc_message_id, created_at)
             VALUES ('m2', '10', 'ses_a', 'agent', 'edited', 'msg_1', 2)",
            [],
        )
        .unwrap();
        assert_eq!(count(&conn, "task_messages"), 1);
        // A repeat without the conflict clause is a hard error, proving the
        // index — not the insert — is what guards the key.
        let duplicate = conn.execute(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, text, oc_message_id, created_at)
             VALUES ('m3', '10', 'ses_a', 'agent', 'x', 'msg_1', 3)",
            [],
        );
        assert!(duplicate.is_err());
        // Local-only rows keep oc_message_id NULL and never collide.
        insert_thread_message(&conn, "l1", None, None);
        insert_thread_message(&conn, "l2", None, None);
        assert_eq!(count(&conn, "task_messages"), 3);
    }

    #[test]
    fn deleting_a_task_cascades_its_thread_messages() {
        let conn = seeded_for_thread_messages("thread-messages-cascade");
        insert_thread_message(&conn, "m1", Some("ses_a"), Some("msg_1"));
        insert_thread_message(&conn, "l1", None, None);
        assert_eq!(count(&conn, "task_messages"), 2);

        conn.execute("DELETE FROM tasks WHERE id = 10", []).unwrap();

        assert_eq!(count(&conn, "task_messages"), 0);
    }
}
