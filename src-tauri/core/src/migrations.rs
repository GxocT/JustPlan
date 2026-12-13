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
        assert_eq!(version, 5);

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
                "statuses",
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

        assert_eq!(current_version(&conn).unwrap(), 5);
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
        assert_eq!(current_version(&conn).unwrap(), 5);
    }
}
