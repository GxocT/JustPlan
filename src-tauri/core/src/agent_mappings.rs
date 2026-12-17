//! The task-to-agent-session run log (`agent_runs`), shared by the server
//! API and anything else that needs the rows.
//!
//! The table stores the task id as text so SQLite resolves it to the integer
//! `tasks.id` for the join and the cascade: deleting a task removes all its
//! runs. Every dispatch appends a row; the task's current session is its
//! most recent run, ordered by `created_at` then rowid. Only the OpenCode
//! session id, its directory and the phase status it was dispatched from are
//! stored; the execution state is derived from the service and never
//! persisted.

use rusqlite::{Connection, OptionalExtension, params};

use justplan_protocol::AgentMappingDto;

/// Reads the most recent run of one task — its current session.
pub fn get(conn: &Connection, task_id: i64) -> Result<Option<AgentMappingDto>, String> {
    conn.query_row(
        "SELECT agent_runs.task_id, tasks.project_id, agent_runs.session_id,
                agent_runs.directory, agent_runs.dispatch_status
         FROM agent_runs
         JOIN tasks ON tasks.id = CAST(agent_runs.task_id AS INTEGER)
         WHERE agent_runs.task_id = ?1
         ORDER BY agent_runs.created_at DESC, agent_runs.rowid DESC
         LIMIT 1",
        params![task_id.to_string()],
        |row| {
            Ok(AgentMappingDto {
                task_id: row.get::<_, String>(0)?.parse().unwrap_or(task_id),
                project_id: row.get(1)?,
                session_id: row.get(2)?,
                directory: row.get(3)?,
                dispatch_status: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

/// Appends a run record for one task. Called before the prompt goes out, so
/// a failed send leaves a known session on the record.
pub fn set(
    conn: &Connection,
    task_id: i64,
    session_id: &str,
    directory: &str,
    dispatch_status: Option<&str>,
) -> Result<AgentMappingDto, String> {
    conn.execute(
        "INSERT INTO agent_runs (task_id, session_id, directory, created_at, dispatch_status)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            task_id.to_string(),
            session_id,
            directory,
            chrono::Local::now().timestamp_millis(),
            dispatch_status
        ],
    )
    .map_err(|e| e.to_string())?;
    let project_id = crate::tasks::get_task(conn, task_id)?.project_id;
    Ok(AgentMappingDto {
        task_id,
        project_id,
        session_id: session_id.to_string(),
        directory: directory.to_string(),
        dispatch_status: dispatch_status.map(str::to_string),
    })
}

/// The most recent run of every task, for the client's status resync and
/// event pipeline.
pub fn list(conn: &Connection) -> Result<Vec<AgentMappingDto>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_runs.task_id, tasks.project_id, agent_runs.session_id,
                    agent_runs.directory, agent_runs.dispatch_status
             FROM (
                 SELECT task_id, session_id, directory, dispatch_status,
                     ROW_NUMBER() OVER (
                         PARTITION BY task_id
                         ORDER BY created_at DESC, rowid DESC
                     ) AS recency
                 FROM agent_runs
             ) AS agent_runs
             JOIN tasks ON tasks.id = CAST(agent_runs.task_id AS INTEGER)
             WHERE recency = 1
             ORDER BY agent_runs.task_id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let stored: String = row.get(0)?;
            Ok(AgentMappingDto {
                task_id: stored.parse().unwrap_or_default(),
                project_id: row.get(1)?,
                session_id: row.get(2)?,
                directory: row.get(3)?,
                dispatch_status: row.get(4)?,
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

    fn seeded_with_project(tag: &str) -> (Connection, i64, i64) {
        let root = temp_dir(tag);
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = handle.conn;
        let project = projects::add_project(&conn, "Work").unwrap();
        let task = tasks::add_task(&conn, project.id, "propose", "Task", "Description", &[]).unwrap();
        (conn, project.id, task.id)
    }

    #[test]
    fn runs_append_and_the_latest_wins() {
        let (conn, project_id, task_id) = seeded_with_project("agent-runs-append");
        assert_eq!(get(&conn, task_id).unwrap(), None);

        let first = set(&conn, task_id, "ses_one", "C:\\work", None).unwrap();
        let second = set(&conn, task_id, "ses_two", "D:\\other", Some("apply")).unwrap();
        assert_eq!(first.session_id, "ses_one");
        assert_eq!(first.dispatch_status, None);
        assert_eq!(second.session_id, "ses_two");
        assert_eq!(second.dispatch_status.as_deref(), Some("apply"));
        // Every mapping carries the owning task's project.
        assert_eq!(first.project_id, project_id);
        assert_eq!(second.project_id, project_id);

        // Two sets for one task yield two rows, in dispatch order.
        let row_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_runs WHERE task_id = ?1",
                params![task_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(row_count, 2);

        // `get` resolves the newest run.
        let current = get(&conn, task_id).unwrap().unwrap();
        assert_eq!(current.session_id, "ses_two");
        assert_eq!(current.directory, "D:\\other");
        assert_eq!(current.project_id, project_id);
        assert_eq!(current.dispatch_status.as_deref(), Some("apply"));

        // `list` returns one row per task — the most recent run.
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].session_id, "ses_two");
        assert_eq!(listed[0].project_id, project_id);
        assert_eq!(listed[0].dispatch_status.as_deref(), Some("apply"));
    }

    #[test]
    fn runs_of_different_projects_report_their_own_project() {
        let root = temp_dir("agent-runs-projects");
        let handle = open_database(&root.join("data"), &root.join("appdata")).unwrap();
        let conn = handle.conn;
        let first = projects::add_project(&conn, "Work").unwrap();
        let second = projects::add_project(&conn, "Home").unwrap();
        let first_task =
            tasks::add_task(&conn, first.id, "propose", "Task A", "Description", &[]).unwrap();
        let second_task =
            tasks::add_task(&conn, second.id, "propose", "Task B", "Description", &[]).unwrap();
        set(&conn, first_task.id, "ses_a", "C:\\a", Some("explore")).unwrap();
        set(&conn, second_task.id, "ses_b", "C:\\b", None).unwrap();

        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].task_id, first_task.id);
        assert_eq!(listed[0].project_id, first.id);
        assert_eq!(listed[0].dispatch_status.as_deref(), Some("explore"));
        assert_eq!(listed[1].task_id, second_task.id);
        assert_eq!(listed[1].project_id, second.id);
        assert_eq!(listed[1].dispatch_status, None);
        assert_eq!(
            get(&conn, second_task.id).unwrap().unwrap().project_id,
            second.id
        );
    }

    #[test]
    fn a_run_requires_an_existing_task() {
        let (conn, _) = seeded("agent-runs-missing-task");
        let error = set(&conn, 9999, "ses_x", "C:\\work", None).unwrap_err();
        assert!(error.contains("FOREIGN KEY"), "unexpected error: {error}");
    }

    #[test]
    fn deleting_the_task_cascades_all_its_runs_away() {
        let (conn, task_id) = seeded("agent-runs-cascade");
        set(&conn, task_id, "ses_one", "C:\\work", None).unwrap();
        set(&conn, task_id, "ses_two", "D:\\other", Some("verify")).unwrap();

        tasks::delete_task(&conn, task_id).unwrap();

        assert_eq!(get(&conn, task_id).unwrap(), None);
        assert!(list(&conn).unwrap().is_empty());
    }
}
