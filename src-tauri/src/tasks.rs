use rusqlite::{params, Connection, OptionalExtension};

use crate::db::now_iso;
use crate::dto::{BoardDto, TaskDto};

pub const STATUSES: [&str; 4] = ["backlog", "todo", "in_progress", "done"];

fn validate_status(status: &str) -> Result<&str, String> {
    STATUSES
        .into_iter()
        .find(|s| *s == status)
        .ok_or_else(|| format!("unknown status {status:?}"))
}

fn validate_title(title: &str) -> Result<String, String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err("task title must not be empty".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_description(description: &str) -> Result<String, String> {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Err("task description must not be empty".to_string());
    }
    Ok(trimmed.to_string())
}

fn task_row(conn: &Connection, id: i64) -> Result<TaskDto, String> {
    conn.query_row(
        "SELECT id, project_id, title, description, status, position FROM tasks WHERE id = ?1",
        params![id],
        |row| {
            Ok(TaskDto {
                id: row.get(0)?,
                project_id: row.get(1)?,
                title: row.get(2)?,
                description: row.get(3)?,
                status: row.get(4)?,
                position: row.get(5)?,
            })
        },
    )
    .map_err(|e| format!("task {id} not found: {e}"))
}

fn tasks_in(conn: &Connection, project_id: i64, status: &str) -> Result<Vec<TaskDto>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, project_id, title, description, status, position
             FROM tasks WHERE project_id = ?1 AND status = ?2 ORDER BY position, id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![project_id, status], |row| {
            Ok(TaskDto {
                id: row.get(0)?,
                project_id: row.get(1)?,
                title: row.get(2)?,
                description: row.get(3)?,
                status: row.get(4)?,
                position: row.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Creates a task appended at the end of its column. Both title and
/// description are mandatory; legacy NULL descriptions stay readable.
pub fn add_task(
    conn: &Connection,
    project_id: i64,
    status: &str,
    title: &str,
    description: &str,
) -> Result<TaskDto, String> {
    let status = validate_status(status)?;
    let title = validate_title(title)?;
    let description = validate_description(description)?;
    conn.execute(
        "INSERT INTO tasks (project_id, title, description, status, position, created_at)
         SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0), ?5 FROM tasks
         WHERE project_id = ?1 AND status = ?4",
        params![project_id, title, description, status, now_iso()],
    )
    .map_err(|e| e.to_string())?;
    task_row(conn, conn.last_insert_rowid())
}

pub fn update_task(
    conn: &Connection,
    id: i64,
    title: &str,
    description: &str,
) -> Result<TaskDto, String> {
    let title = validate_title(title)?;
    let description = validate_description(description)?;
    let changed = conn
        .execute(
            "UPDATE tasks SET title = ?1, description = ?2 WHERE id = ?3",
            params![title, description, id],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("task {id} not found"));
    }
    task_row(conn, id)
}

/// Reads a single task row; used by callers that must confirm existence or
/// learn the project id before acting (the MCP delete tool pre-checks).
pub fn get_task(conn: &Connection, id: i64) -> Result<TaskDto, String> {
    task_row(conn, id)
}

pub fn delete_task(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_board(conn: &Connection, project_id: i64) -> Result<BoardDto, String> {
    Ok(BoardDto {
        backlog: tasks_in(conn, project_id, "backlog")?,
        todo: tasks_in(conn, project_id, "todo")?,
        in_progress: tasks_in(conn, project_id, "in_progress")?,
        done: tasks_in(conn, project_id, "done")?,
    })
}

/// The board as ordered `(status, tasks)` pairs, derived from `STATUSES` so
/// a consumer that keys results by status never maintains its own column
/// list. The UI keeps using `get_board` and the fixed-field `BoardDto`.
pub fn board_columns(
    conn: &Connection,
    project_id: i64,
) -> Result<Vec<(&'static str, Vec<TaskDto>)>, String> {
    STATUSES
        .iter()
        .map(|status| Ok((*status, tasks_in(conn, project_id, status)?)))
        .collect()
}

/// Moves a task to `target_status` at `target_index`, renumbering the affected
/// columns fully (0..n) inside one transaction. A same-column drop reorders
/// within the column.
pub fn move_task(
    conn: &Connection,
    task_id: i64,
    target_status: &str,
    target_index: i64,
) -> Result<TaskDto, String> {
    let target_status = validate_status(target_status)?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;

    let current: Option<(i64, String)> = tx
        .query_row(
            "SELECT project_id, status FROM tasks WHERE id = ?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (project_id, current_status) =
        current.ok_or_else(|| format!("task {task_id} not found"))?;

    if current_status != target_status {
        renumber_column(&tx, project_id, &current_status, task_id)?;
    }
    renumber_column(&tx, project_id, target_status, task_id)?;
    // Exclude the task itself: for a same-column drop it still carries the
    // target status and its old position.
    let mut ordered: Vec<i64> = column_ids(&tx, project_id, target_status)?
        .into_iter()
        .filter(|id| *id != task_id)
        .collect();
    let index = target_index.clamp(0, ordered.len() as i64) as usize;
    ordered.insert(index, task_id);
    write_positions(&tx, &ordered)?;

    tx.execute(
        "UPDATE tasks SET status = ?1 WHERE id = ?2",
        params![target_status, task_id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    task_row(conn, task_id)
}

fn column_ids(conn: &Connection, project_id: i64, status: &str) -> Result<Vec<i64>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM tasks WHERE project_id = ?1 AND status = ?2 ORDER BY position, id",
        )
        .map_err(|e| e.to_string())?;
    stmt.query_map(params![project_id, status], |row| row.get::<_, i64>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Removes `exclude_id` from the column's ordering and renumbers the rest.
fn renumber_column(
    conn: &Connection,
    project_id: i64,
    status: &str,
    exclude_id: i64,
) -> Result<(), String> {
    let ids: Vec<i64> = column_ids(conn, project_id, status)?
        .into_iter()
        .filter(|id| *id != exclude_id)
        .collect();
    write_positions(conn, &ids)
}

fn write_positions(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    for (index, id) in ids.iter().enumerate() {
        conn.execute(
            "UPDATE tasks SET position = ?1 WHERE id = ?2",
            params![index as i64, id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::add_project;
    use rusqlite::Connection;

    fn seeded_db(tag: &str) -> (Connection, i64) {
        let dir = crate::db::temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();
        let project = add_project(&conn, "Garden").unwrap();
        (conn, project.id)
    }

    fn reopen(db_file: &std::path::Path) -> Connection {
        let conn = Connection::open(db_file).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn
    }

    #[test]
    fn create_update_delete_round_trip() {
        let (conn, project_id) = seeded_db("tasks-roundtrip");
        let created = add_task(&conn, project_id, "todo", "Write draft", "with notes").unwrap();
        assert_eq!(created.title, "Write draft");
        assert_eq!(created.status, "todo");
        assert_eq!(created.position, 0);
        assert_eq!(created.description.as_deref(), Some("with notes"));

        let updated = update_task(&conn, created.id, "Final draft", "more notes").unwrap();
        assert_eq!(updated.title, "Final draft");
        assert_eq!(updated.description.as_deref(), Some("more notes"));

        delete_task(&conn, created.id).unwrap();
        assert!(get_board(&conn, project_id).unwrap().todo.is_empty());
    }

    #[test]
    fn empty_titles_are_rejected_on_add_and_update() {
        let (conn, project_id) = seeded_db("titles");
        assert!(add_task(&conn, project_id, "todo", "   ", "Notes").is_err());
        let task = add_task(&conn, project_id, "todo", "Keep me", "Notes").unwrap();
        assert!(update_task(&conn, task.id, "  ", "Notes").is_err());
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(board.todo[0].title, "Keep me");
    }

    #[test]
    fn blank_descriptions_are_rejected_on_add_and_update() {
        let (conn, project_id) = seeded_db("descriptions");
        assert!(add_task(&conn, project_id, "todo", "Title", "   ").is_err());
        let task = add_task(&conn, project_id, "todo", "Title", "Notes").unwrap();
        assert_eq!(task.description.as_deref(), Some("Notes"));
        assert!(update_task(&conn, task.id, "Title", " \n ").is_err());
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(board.todo[0].description.as_deref(), Some("Notes"));
    }

    #[test]
    fn legacy_null_description_is_read_and_untouched_until_saved() {
        let (conn, project_id) = seeded_db("tasks-legacy");
        conn.execute(
            "INSERT INTO tasks (project_id, title, description, status, position, created_at)
             VALUES (?1, ?2, NULL, ?3, 0, ?4)",
            params![project_id, "Old task", "todo", now_iso()],
        )
        .unwrap();

        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(board.todo[0].description, None);

        // A move does not touch the description.
        let moved = move_task(&conn, board.todo[0].id, "in_progress", 0).unwrap();
        assert_eq!(moved.description, None);

        // Saving without a description is rejected; the row stays NULL.
        let id = board.todo[0].id;
        assert!(update_task(&conn, id, "Old task", "").is_err());
        assert_eq!(task_row(&conn, id).unwrap().description, None);

        // Saving with one fills it in.
        let saved = update_task(&conn, id, "Old task", "Added later").unwrap();
        assert_eq!(saved.description.as_deref(), Some("Added later"));
    }

    #[test]
    fn new_card_lands_last_in_its_column() {
        let (conn, project_id) = seeded_db("tasks-append");
        add_task(&conn, project_id, "backlog", "First", "D").unwrap();
        add_task(&conn, project_id, "backlog", "Second", "D").unwrap();
        let third = add_task(&conn, project_id, "backlog", "Third", "D").unwrap();
        assert_eq!(third.position, 2);
        // An unrelated column does not shift the append position.
        add_task(&conn, project_id, "done", "Old", "D").unwrap();
        let fourth = add_task(&conn, project_id, "backlog", "Fourth", "D").unwrap();
        assert_eq!(fourth.position, 3);
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = board.backlog.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["First", "Second", "Third", "Fourth"]);
    }

    #[test]
    fn moves_between_columns_land_in_the_right_column() {
        let (conn, project_id) = seeded_db("tasks-move");
        let task = add_task(&conn, project_id, "todo", "Task A", "D").unwrap();
        add_task(&conn, project_id, "in_progress", "Task B", "D").unwrap();

        let moved = move_task(&conn, task.id, "in_progress", 0).unwrap();
        assert_eq!(moved.status, "in_progress");
        assert_eq!(moved.position, 0);
        let board = get_board(&conn, project_id).unwrap();
        assert!(board.todo.is_empty());
        assert_eq!(board.in_progress[0].title, "Task A");
        assert_eq!(board.in_progress[1].title, "Task B");

        let back = move_task(&conn, task.id, "todo", 0).unwrap();
        assert_eq!(back.status, "todo");
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(board.todo[0].title, "Task A");
        assert_eq!(board.in_progress[0].title, "Task B");
    }

    #[test]
    fn same_column_drop_reorders_within_the_column() {
        let (conn, project_id) = seeded_db("tasks-reorder");
        let a = add_task(&conn, project_id, "backlog", "A", "D").unwrap();
        add_task(&conn, project_id, "backlog", "B", "D").unwrap();
        add_task(&conn, project_id, "backlog", "C", "D").unwrap();

        move_task(&conn, a.id, "backlog", 2).unwrap();
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = board.backlog.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["B", "C", "A"]);
        let positions: Vec<i64> = board.backlog.iter().map(|t| t.position).collect();
        assert_eq!(positions, [0, 1, 2]);
    }

    #[test]
    fn column_order_survives_a_simulated_restart() {
        let (conn, project_id) = seeded_db("tasks-persist");
        let a = add_task(&conn, project_id, "todo", "A", "D").unwrap();
        add_task(&conn, project_id, "todo", "B", "D").unwrap();
        move_task(&conn, a.id, "todo", 1).unwrap();
        let db_path = conn.path().unwrap().to_string();
        drop(conn);

        let conn = reopen(std::path::Path::new(&db_path));
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = board.todo.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["B", "A"]);
    }

    #[test]
    fn invalid_status_and_missing_task_are_rejected() {
        let (conn, project_id) = seeded_db("tasks-invalid");
        assert!(add_task(&conn, project_id, "planned", "X", "D").is_err());
        let task = add_task(&conn, project_id, "todo", "X", "D").unwrap();
        assert!(move_task(&conn, task.id, "someday", 0).is_err());
        assert!(move_task(&conn, 9999, "todo", 0).is_err());
    }

    #[test]
    fn board_columns_expose_every_status_in_order_with_positions() {
        let (conn, project_id) = seeded_db("tasks-board-columns");
        add_task(&conn, project_id, "done", "First", "D").unwrap();
        add_task(&conn, project_id, "done", "Second", "D").unwrap();
        add_task(&conn, project_id, "todo", "Todo task", "D").unwrap();

        let columns = board_columns(&conn, project_id).unwrap();
        let keys: Vec<&str> = columns.iter().map(|(status, _)| *status).collect();
        assert_eq!(keys, STATUSES.to_vec());

        let column = |status: &str| {
            columns
                .iter()
                .find(|(name, _)| *name == status)
                .map(|(_, tasks)| tasks)
                .unwrap()
        };
        assert_eq!(column("todo")[0].title, "Todo task");
        let done = column("done");
        assert_eq!(done.len(), 2);
        let positions: Vec<i64> = done.iter().map(|t| t.position).collect();
        assert_eq!(positions, [0, 1]);
    }
}
