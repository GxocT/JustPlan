#[cfg(test)]
mod tests {
    use crate::db::{current_version, migrate, temp_dir};
    use rusqlite::Connection;

    #[test]
    fn first_open_creates_all_tables_at_version_one() {
        let dir = temp_dir("migrations");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        crate::db::migrate(&conn).unwrap();

        let version = current_version(&conn).unwrap();
        assert_eq!(version, 1);

        let names: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            names,
            vec!["projects", "schema_version", "settings", "tasks"]
        );
        assert!(dir.join("planner.db").exists());
    }

    #[test]
    fn migrate_is_idempotent() {
        let dir = temp_dir("migrations-idempotent");
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), 1);
    }
}
