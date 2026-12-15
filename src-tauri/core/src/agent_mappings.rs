//! The task-to-agent-session mapping (`agent_runs`), shared by the server
//! API and anything else that needs the rows.
//!
//! The table stores the task id as text so SQLite resolves it to the integer
//! `tasks.id` for the join and the cascade: deleting a task removes its
//! mapping. Only the OpenCode session id and its directory are stored; the
//! execution state is derived from the service and never persisted.

use rusqlite::{Connection, OptionalExtension, params};

use justplan_protocol::AgentMappingDto;

/// Reads the mapping of one task.
pub fn get(conn: &Connection, task_id: i64) -> Result<Option<AgentMappingDto>, String> {
    conn.query_row(
        "SELECT task_id, session_id, directory FROM agent_runs WHERE task_id = ?1",
        params![task_id.to_string()],
        |row| {
            Ok(AgentMappingDto {
                task_id: row.get::<_, String>(0)?.parse().unwrap_or(task_id),
                session_id: row.get(1)?,
                directory: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

/// Writes or replaces the mapping of one task. Called before the prompt goes
/// out, so a failed send leaves a known idle session for the retry.
pub fn set(
    conn: &Connection,
    task_id: i64,
    session_id: &str,
    directory: &str,
) -> Result<AgentMappingDto, String> {
    conn.execute(
        "INSERT INTO agent_runs (task_id, session_id, directory, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(task_id) DO UPDATE SET
             session_id = excluded.session_id,
             directory = excluded.directory,
             created_at = excluded.created_at",
        params![
            task_id.to_string(),
            session_id,
            directory,
            chrono::Local::now().timestamp_millis()
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(AgentMappingDto {
        task_id,
        session_id: session_id.to_string(),
        directory: directory.to_string(),
    })
}

/// Every mapping, for the client's status resync and event pipeline.
pub fn list(conn: &Connection) -> Result<Vec<AgentMappingDto>, String> {
    let mut stmt = conn
        .prepare("SELECT task_id, session_id, directory FROM agent_runs ORDER BY task_id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let stored: String = row.get(0)?;
            Ok(AgentMappingDto {
                task_id: stored.parse().unwrap_or_default(),
                session_id: row.get(1)?,
                directory: row.get(2)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_database, temp_dir};
    use crate::projects;
    use crate::tasks;

    fn seeded(tag: &str) -> (Connection, i64) {
        let root = temp_dir(tag);
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = handle.conn;
        let project = projects::add_project(&conn, "Work").unwrap();
        let task = tasks::add_task(&conn, project.id, "propose", "Task", "Description", &[]).unwrap();
        (conn, task.id)
    }

    #[test]
    fn a_mapping_round_trips_and_replaces() {
        let (conn, task_id) = seeded("agent-mapping-round-trip");
        assert_eq!(get(&conn, task_id).unwrap(), None);

        let written = set(&conn, task_id, "ses_one", "C:\\work").unwrap();
        assert_eq!(written.session_id, "ses_one");
        assert_eq!(get(&conn, task_id).unwrap(), Some(written));

        set(&conn, task_id, "ses_two", "D:\\other").unwrap();
        let current = get(&conn, task_id).unwrap().unwrap();
        assert_eq!(current.session_id, "ses_two");
        assert_eq!(current.directory, "D:\\other");
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_mapping_requires_an_existing_task() {
        let (conn, _) = seeded("agent-mapping-missing-task");
        let error = set(&conn, 9999, "ses_x", "C:\\work").unwrap_err();
        assert!(error.contains("FOREIGN KEY"), "unexpected error: {error}");
    }

    #[test]
    fn deleting_the_task_cascades_the_mapping_away() {
        let (conn, task_id) = seeded("agent-mapping-cascade");
        set(&conn, task_id, "ses_x", "C:\\work").unwrap();

        tasks::delete_task(&conn, task_id).unwrap();

        assert_eq!(get(&conn, task_id).unwrap(), None);
        assert!(list(&conn).unwrap().is_empty());
    }
}
