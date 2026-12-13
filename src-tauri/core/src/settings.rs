use rusqlite::{Connection, OptionalExtension, params};

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn settings_persist_across_reopens_and_theme_is_absent_until_written() {
        let dir = crate::db::temp_dir("settings");
        let db_path = dir.join("planner.db");

        let conn = Connection::open(&db_path).unwrap();
        crate::db::migrate(&conn).unwrap();
        // Fresh database: nothing stored, the theme key is absent.
        assert_eq!(get_setting(&conn, "theme").unwrap(), None);
        assert_eq!(get_setting(&conn, "week_collapsed").unwrap(), None);

        set_setting(&conn, "week_collapsed", "1").unwrap();
        set_setting(&conn, "last_active_project", "7").unwrap();
        set_setting(&conn, "theme", "dark").unwrap();
        set_setting(&conn, "theme", "light").unwrap();
        drop(conn);

        let conn = Connection::open(&db_path).unwrap();
        assert_eq!(
            get_setting(&conn, "week_collapsed").unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(
            get_setting(&conn, "last_active_project")
                .unwrap()
                .as_deref(),
            Some("7")
        );
        assert_eq!(
            get_setting(&conn, "theme").unwrap().as_deref(),
            Some("light")
        );
    }
}
