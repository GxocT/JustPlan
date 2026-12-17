use rusqlite::{Connection, OptionalExtension, params};

use crate::db::now_iso;
use crate::dto::{AgentFollowContextDto, BoardColumnDto, BoardDto, StatusDto, TaskDto};

/// Checks a status against the `statuses` table before any write; the
/// friendly error comes first, and the foreign key is the backstop.
fn validate_status(conn: &Connection, status: &str) -> Result<(), String> {
    let known = conn
        .prepare("SELECT 1 FROM statuses WHERE key = ?1")
        .map_err(|e| e.to_string())?
        .exists(params![status])
        .map_err(|e| e.to_string())?;
    if known {
        Ok(())
    } else {
        Err(format!("unknown status {status:?}"))
    }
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
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Creates a task appended at the end of its column. Both title and
/// description are mandatory; legacy NULL descriptions stay readable. The
/// optional image batch commits together with the task row: every element
/// is validated before the task exists, so a rejected image creates no task
/// and an empty batch behaves exactly as before.
pub fn add_task(
    conn: &Connection,
    project_id: i64,
    status: &str,
    title: &str,
    description: &str,
    images: &[String],
) -> Result<TaskDto, String> {
    validate_status(conn, status)?;
    let title = validate_title(title)?;
    let description = validate_description(description)?;
    // A new task starts empty: the cap applies to the batch alone.
    let validated = crate::attachments::validate_batch(images, 0)?;
    if validated.is_empty() {
        return add_task_row(conn, project_id, status, &title, &description);
    }
    // A caller that already opened a transaction (the revision-bumping
    // dispatch) owns the commit and the rollback; otherwise the task and
    // its images form one unit of work.
    if !conn.is_autocommit() {
        return add_task_with_images(conn, project_id, status, &title, &description, &validated);
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let task = add_task_with_images(&tx, project_id, status, &title, &description, &validated)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(task)
}

fn add_task_row(
    conn: &Connection,
    project_id: i64,
    status: &str,
    title: &str,
    description: &str,
) -> Result<TaskDto, String> {
    conn.execute(
        "INSERT INTO tasks (project_id, title, description, status, position, created_at)
         SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0), ?5 FROM tasks
         WHERE project_id = ?1 AND status = ?4",
        params![project_id, title, description, status, now_iso()],
    )
    .map_err(|e| e.to_string())?;
    task_row(conn, conn.last_insert_rowid())
}

fn add_task_with_images(
    conn: &Connection,
    project_id: i64,
    status: &str,
    title: &str,
    description: &str,
    validated: &[crate::attachments::ValidatedAttachment],
) -> Result<TaskDto, String> {
    let task = add_task_row(conn, project_id, status, title, description)?;
    crate::attachments::insert_batch(conn, task.id, 0, validated)?;
    Ok(task)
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

/// The dispatch working directory of a task: the `workdir` of the task's
/// project, resolved through the join (design D15 — the client reads planner
/// data through the API only). `None` when the project has no working
/// directory set; an unknown task fails with the task-not-found error the
/// task reads produce. The client validates the answer before creating a
/// session: existence and directory-ness are its checks, not the server's.
pub fn dispatch_target(conn: &Connection, task_id: i64) -> Result<Option<String>, String> {
    let workdir = conn
        .query_row(
            "SELECT projects.workdir
             FROM tasks
             JOIN projects ON projects.id = tasks.project_id
             WHERE tasks.id = ?1",
            params![task_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match workdir {
        Some(workdir) => Ok(workdir),
        None => Err(format!("task {task_id} not found")),
    }
}

/// The narrow context automatic continuation reads for one task: its current
/// fields, its project's name and whether the thread carries a genuinely
/// pending ask question (stale asks are repaired first through the shared
/// pending-ask derivation). An unknown task fails with the task-not-found
/// error the task reads produce.
pub fn follow_context(
    conn: &Connection,
    task_id: i64,
) -> Result<AgentFollowContextDto, String> {
    let row = conn
        .query_row(
            "SELECT tasks.id, tasks.project_id, tasks.title, tasks.description,
                    tasks.status, tasks.position, projects.name
             FROM tasks
             JOIN projects ON projects.id = tasks.project_id
             WHERE tasks.id = ?1",
            params![task_id],
            |row| {
                Ok((
                    TaskDto {
                        id: row.get(0)?,
                        project_id: row.get(1)?,
                        title: row.get(2)?,
                        description: row.get(3)?,
                        status: row.get(4)?,
                        position: row.get(5)?,
                    },
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((task, project_name)) = row else {
        return Err(format!("task {task_id} not found"));
    };
    let pending_question = crate::task_messages::pending_ask_task_ids(conn)?
        .contains(&task_id);
    Ok(AgentFollowContextDto {
        task,
        project_name,
        pending_question,
    })
}

/// The stored status key of a task: what the dispatch gate resolves before
/// any session exists (design D4) — the key, never a localized label. An
/// unknown task fails with the task-not-found error the task reads produce.
pub fn task_status(conn: &Connection, task_id: i64) -> Result<String, String> {
    let status = conn
        .query_row(
            "SELECT status FROM tasks WHERE id = ?1",
            params![task_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match status {
        Some(status) => Ok(status),
        None => Err(format!("task {task_id} not found")),
    }
}

pub fn delete_task(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The status rows in board order: `position` first, `key` as the
/// deterministic tie-break for a hand-edited table.
pub fn list_statuses(conn: &Connection) -> Result<Vec<StatusDto>, String> {
    let mut stmt = conn
        .prepare("SELECT key, position, label_key FROM statuses ORDER BY position, key")
        .map_err(|e| e.to_string())?;
    stmt.query_map([], |row| {
        Ok(StatusDto {
            key: row.get(0)?,
            position: row.get(1)?,
            label_key: row.get(2)?,
        })
    })
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, rusqlite::Error>>()
    .map_err(|e| e.to_string())
}

/// Inserts one status row and returns it as stored. The capacity limit lives
/// only in the database trigger; a rejection travels back unchanged, so no
/// application constant restates it.
pub fn add_status(
    conn: &Connection,
    key: &str,
    position: i64,
    label_key: &str,
) -> Result<StatusDto, String> {
    conn.execute(
        "INSERT INTO statuses (key, position, label_key) VALUES (?1, ?2, ?3)",
        params![key, position, label_key],
    )
    .map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT key, position, label_key FROM statuses WHERE key = ?1",
        params![key],
        |row| {
            Ok(StatusDto {
                key: row.get(0)?,
                position: row.get(1)?,
                label_key: row.get(2)?,
            })
        },
    )
    .map_err(|e| e.to_string())
}

pub fn get_board(conn: &Connection, project_id: i64) -> Result<BoardDto, String> {
    let columns = list_statuses(conn)?
        .into_iter()
        .map(|status| {
            Ok(BoardColumnDto {
                tasks: tasks_in(conn, project_id, &status.key)?,
                status: status.key,
                label_key: status.label_key,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(BoardDto { columns })
}

/// The board as ordered `(status, tasks)` pairs, read from the `statuses`
/// table so no consumer maintains its own column list.
pub fn board_columns(
    conn: &Connection,
    project_id: i64,
) -> Result<Vec<(String, Vec<TaskDto>)>, String> {
    list_statuses(conn)?
        .into_iter()
        .map(|status| {
            let key = status.key;
            let tasks = tasks_in(conn, project_id, &key)?;
            Ok((key, tasks))
        })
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
    // A caller that already opened a transaction (the revision-bumping
    // dispatch) owns the commit and the rollback; otherwise this call is the
    // whole unit of work.
    if !conn.is_autocommit() {
        return move_task_in(conn, task_id, target_status, target_index);
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let task = move_task_in(&tx, task_id, target_status, target_index)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(task)
}

fn move_task_in(
    conn: &Connection,
    task_id: i64,
    target_status: &str,
    target_index: i64,
) -> Result<TaskDto, String> {
    validate_status(conn, target_status)?;

    let current: Option<(i64, String)> = conn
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
        renumber_column(conn, project_id, &current_status, task_id)?;
    }
    renumber_column(conn, project_id, target_status, task_id)?;
    // Exclude the task itself: for a same-column drop it still carries the
    // target status and its old position.
    let mut ordered: Vec<i64> = column_ids(conn, project_id, target_status)?
        .into_iter()
        .filter(|id| *id != task_id)
        .collect();
    let index = target_index.clamp(0, ordered.len() as i64) as usize;
    ordered.insert(index, task_id);
    write_positions(conn, &ordered)?;

    conn.execute(
        "UPDATE tasks SET status = ?1 WHERE id = ?2",
        params![target_status, task_id],
    )
    .map_err(|e| e.to_string())?;
    task_row(conn, task_id)
}

fn column_ids(conn: &Connection, project_id: i64, status: &str) -> Result<Vec<i64>, String> {
    let mut stmt = conn
        .prepare("SELECT id FROM tasks WHERE project_id = ?1 AND status = ?2 ORDER BY position, id")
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

    /// The tasks of one board column, by status key; a missing column is a
    /// bug the tests want to surface, not a silent empty result.
    fn column_tasks<'a>(board: &'a BoardDto, status: &str) -> &'a [TaskDto] {
        board
            .columns
            .iter()
            .find(|column| column.status == status)
            .unwrap_or_else(|| panic!("board has no column {status:?}"))
            .tasks
            .as_slice()
    }

    #[test]
    fn create_update_delete_round_trip() {
        let (conn, project_id) = seeded_db("tasks-roundtrip");
        let created = add_task(&conn, project_id, "propose", "Write draft", "with notes", &[]).unwrap();
        assert_eq!(created.title, "Write draft");
        assert_eq!(created.status, "propose");
        assert_eq!(created.position, 0);
        assert_eq!(created.description.as_deref(), Some("with notes"));

        let updated = update_task(&conn, created.id, "Final draft", "more notes").unwrap();
        assert_eq!(updated.title, "Final draft");
        assert_eq!(updated.description.as_deref(), Some("more notes"));

        delete_task(&conn, created.id).unwrap();
        let board = get_board(&conn, project_id).unwrap();
        assert!(column_tasks(&board, "propose").is_empty());
    }

    /// A data URL for the given bytes, declared as PNG.
    fn png_url(bytes: &[u8]) -> String {
        format!(
            "data:image/png;base64,{}",
            crate::projects::base64_encode(bytes)
        )
    }

    fn png_bytes(tag: u8) -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.push(tag);
        data
    }

    #[test]
    fn creation_commits_the_task_and_its_images_together() {
        let (conn, project_id) = seeded_db("tasks-create-images");
        let created = add_task(
            &conn,
            project_id,
            "propose",
            "Water",
            "Can",
            &[png_url(&png_bytes(1)), png_url(&png_bytes(2))],
        )
        .unwrap();
        // The task and both images become retrievable together, in order.
        let listed = crate::attachments::list_for_task(&conn, created.id).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed.iter().map(|a| a.position).collect::<Vec<_>>(),
            [0, 1]
        );
        assert!(listed.iter().all(|a| a.task_id == created.id));
    }

    #[test]
    fn a_rejected_image_creates_no_task() {
        let (conn, project_id) = seeded_db("tasks-create-rejected");
        // The second element is oversized: the error names image 2 and the
        // board and the attachment table stay untouched.
        let oversized = format!(
            "data:image/png;base64,{}",
            crate::projects::base64_encode(&vec![0; crate::attachments::MAX_ATTACHMENT_BYTES + 1])
        );
        let error = add_task(
            &conn,
            project_id,
            "propose",
            "Ghost",
            "Never",
            &[png_url(&png_bytes(1)), oversized],
        )
        .unwrap_err();
        assert_eq!(error, "image 2 is larger than 1 MiB");
        let board = get_board(&conn, project_id).unwrap();
        assert!(column_tasks(&board, "propose").is_empty());
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM task_attachments", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, 0);
    }

    #[test]
    fn an_empty_batch_creates_the_task_with_no_images() {
        let (conn, project_id) = seeded_db("tasks-create-empty");
        let created = add_task(&conn, project_id, "propose", "Mow", "Lawn", &[]).unwrap();
        assert!(crate::attachments::list_for_task(&conn, created.id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn empty_titles_are_rejected_on_add_and_update() {
        let (conn, project_id) = seeded_db("titles");
        assert!(add_task(&conn, project_id, "propose", "   ", "Notes", &[]).is_err());
        let task = add_task(&conn, project_id, "propose", "Keep me", "Notes", &[]).unwrap();
        assert!(update_task(&conn, task.id, "  ", "Notes").is_err());
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(column_tasks(&board, "propose")[0].title, "Keep me");
    }

    #[test]
    fn blank_descriptions_are_rejected_on_add_and_update() {
        let (conn, project_id) = seeded_db("descriptions");
        assert!(add_task(&conn, project_id, "propose", "Title", "   ", &[]).is_err());
        let task = add_task(&conn, project_id, "propose", "Title", "Notes", &[]).unwrap();
        assert_eq!(task.description.as_deref(), Some("Notes"));
        assert!(update_task(&conn, task.id, "Title", " \n ").is_err());
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(
            column_tasks(&board, "propose")[0].description.as_deref(),
            Some("Notes")
        );
    }

    #[test]
    fn legacy_null_description_is_read_and_untouched_until_saved() {
        let (conn, project_id) = seeded_db("tasks-legacy");
        conn.execute(
            "INSERT INTO tasks (project_id, title, description, status, position, created_at)
             VALUES (?1, ?2, NULL, ?3, 0, ?4)",
            params![project_id, "Old task", "propose", now_iso()],
        )
        .unwrap();

        let board = get_board(&conn, project_id).unwrap();
        let id = column_tasks(&board, "propose")[0].id;
        assert_eq!(column_tasks(&board, "propose")[0].description, None);

        // A move does not touch the description.
        let moved = move_task(&conn, id, "apply", 0).unwrap();
        assert_eq!(moved.description, None);

        // Saving without a description is rejected; the row stays NULL.
        assert!(update_task(&conn, id, "Old task", "").is_err());
        assert_eq!(task_row(&conn, id).unwrap().description, None);

        // Saving with one fills it in.
        let saved = update_task(&conn, id, "Old task", "Added later").unwrap();
        assert_eq!(saved.description.as_deref(), Some("Added later"));
    }

    #[test]
    fn new_card_lands_last_in_its_column() {
        let (conn, project_id) = seeded_db("tasks-append");
        add_task(&conn, project_id, "backlog", "First", "D", &[]).unwrap();
        add_task(&conn, project_id, "backlog", "Second", "D", &[]).unwrap();
        let third = add_task(&conn, project_id, "backlog", "Third", "D", &[]).unwrap();
        assert_eq!(third.position, 2);
        // An unrelated column does not shift the append position.
        add_task(&conn, project_id, "done", "Old", "D", &[]).unwrap();
        let fourth = add_task(&conn, project_id, "backlog", "Fourth", "D", &[]).unwrap();
        assert_eq!(fourth.position, 3);
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = column_tasks(&board, "backlog")
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["First", "Second", "Third", "Fourth"]);
    }

    #[test]
    fn moves_between_columns_land_in_the_right_column() {
        let (conn, project_id) = seeded_db("tasks-move");
        let task = add_task(&conn, project_id, "propose", "Task A", "D", &[]).unwrap();
        add_task(&conn, project_id, "apply", "Task B", "D", &[]).unwrap();

        let moved = move_task(&conn, task.id, "apply", 0).unwrap();
        assert_eq!(moved.status, "apply");
        assert_eq!(moved.position, 0);
        let board = get_board(&conn, project_id).unwrap();
        assert!(column_tasks(&board, "propose").is_empty());
        assert_eq!(column_tasks(&board, "apply")[0].title, "Task A");
        assert_eq!(column_tasks(&board, "apply")[1].title, "Task B");

        let back = move_task(&conn, task.id, "propose", 0).unwrap();
        assert_eq!(back.status, "propose");
        let board = get_board(&conn, project_id).unwrap();
        assert_eq!(column_tasks(&board, "propose")[0].title, "Task A");
        assert_eq!(column_tasks(&board, "apply")[0].title, "Task B");
    }

    #[test]
    fn same_column_drop_reorders_within_the_column() {
        let (conn, project_id) = seeded_db("tasks-reorder");
        let a = add_task(&conn, project_id, "backlog", "A", "D", &[]).unwrap();
        add_task(&conn, project_id, "backlog", "B", "D", &[]).unwrap();
        add_task(&conn, project_id, "backlog", "C", "D", &[]).unwrap();

        move_task(&conn, a.id, "backlog", 2).unwrap();
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = column_tasks(&board, "backlog")
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["B", "C", "A"]);
        let positions: Vec<i64> = column_tasks(&board, "backlog")
            .iter()
            .map(|t| t.position)
            .collect();
        assert_eq!(positions, [0, 1, 2]);
    }

    #[test]
    fn column_order_survives_a_simulated_restart() {
        let (conn, project_id) = seeded_db("tasks-persist");
        let a = add_task(&conn, project_id, "propose", "A", "D", &[]).unwrap();
        add_task(&conn, project_id, "propose", "B", "D", &[]).unwrap();
        move_task(&conn, a.id, "propose", 1).unwrap();
        let db_path = conn.path().unwrap().to_string();
        drop(conn);

        let conn = reopen(std::path::Path::new(&db_path));
        let board = get_board(&conn, project_id).unwrap();
        let titles: Vec<&str> = column_tasks(&board, "propose")
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, ["B", "A"]);
    }

    #[test]
    fn invalid_status_and_missing_task_are_rejected() {
        let (conn, project_id) = seeded_db("tasks-invalid");
        // The table lookup keeps the friendly message in front of the write;
        // the foreign key is only the backstop.
        let error = add_task(&conn, project_id, "planned", "X", "D", &[]).unwrap_err();
        assert_eq!(error, "unknown status \"planned\"");
        let task = add_task(&conn, project_id, "propose", "X", "D", &[]).unwrap();
        let error = move_task(&conn, task.id, "someday", 0).unwrap_err();
        assert_eq!(error, "unknown status \"someday\"");
        assert!(move_task(&conn, 9999, "propose", 0).is_err());
    }

    #[test]
    fn the_dispatch_target_resolves_the_projects_working_directory() {
        let (conn, project_id) = seeded_db("tasks-dispatch-target");
        let task = add_task(&conn, project_id, "propose", "Water plants", "Morning routine", &[]).unwrap();

        // The project has no working directory yet: no directory.
        assert_eq!(dispatch_target(&conn, task.id).unwrap(), None);

        crate::projects::update_project(
            &conn,
            project_id,
            "Garden",
            0,
            None,
            Some("C:\\Projects\\Garden"),
        )
        .unwrap();
        assert_eq!(
            dispatch_target(&conn, task.id).unwrap().as_deref(),
            Some("C:\\Projects\\Garden")
        );

        // An unknown task fails with the task-not-found error.
        let error = dispatch_target(&conn, 9999).unwrap_err();
        assert_eq!(error, "task 9999 not found");
    }

    #[test]
    fn follow_context_reads_task_project_name_and_pending_ask_state() {
        let (conn, project_id) = seeded_db("tasks-follow-context");
        let task = add_task(&conn, project_id, "propose", "Water plants", "Morning routine", &[]).unwrap();

        let context = follow_context(&conn, task.id).unwrap();
        assert_eq!(context.task, task);
        assert_eq!(context.project_name, "Garden");
        assert!(!context.pending_question);

        // A genuinely pending ask marks the context pending.
        conn.execute(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES ('q_live', ?1, NULL, 'agent', 'ask_question', 'Which pot?', NULL, 100)",
            params![task.id.to_string()],
        )
        .unwrap();
        assert!(follow_context(&conn, task.id).unwrap().pending_question);

        // An updated description travels through the read.
        update_task(&conn, task.id, "Water plants", "Updated after explore").unwrap();
        let context = follow_context(&conn, task.id).unwrap();
        assert_eq!(context.task.description.as_deref(), Some("Updated after explore"));

        // An unknown task returns the task-not-found error.
        assert_eq!(
            follow_context(&conn, 9999).unwrap_err(),
            "task 9999 not found"
        );
    }

    #[test]
    fn follow_context_repairs_a_stale_ask_before_reporting_pending() {
        let (conn, project_id) = seeded_db("tasks-follow-context-stale");
        let task = add_task(&conn, project_id, "propose", "Water plants", "Morning routine", &[]).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES ('q_stale', '{}', NULL, 'agent', 'ask_question', 'Old?', NULL, 100);
             INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES ('p_later', '{}', NULL, 'user', 'prompt', 'go', 'msg_go', 200);",
            task.id, task.id
        ))
        .unwrap();

        let context = follow_context(&conn, task.id).unwrap();
        assert!(!context.pending_question);
        // The stale ask was repaired as a side effect of the derivation.
        assert!(
            crate::task_messages::get(&conn, "q_stale")
                .unwrap()
                .unwrap()
                .answered_at
                .is_some()
        );
    }

    #[test]
    fn the_status_rows_seed_the_board_in_order() {
        let (conn, _) = seeded_db("tasks-status-rows");
        let statuses = list_statuses(&conn).unwrap();
        let keys: Vec<&str> = statuses.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(
            keys,
            ["backlog", "explore", "propose", "apply", "verify", "archive", "done"]
        );
        let positions: Vec<i64> = statuses.iter().map(|s| s.position).collect();
        assert_eq!(positions, [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(statuses[0].label_key, "column.backlog");
        assert_eq!(statuses[2].label_key, "column.propose");
        assert_eq!(statuses[6].label_key, "column.done");
    }

    #[test]
    fn an_extra_status_row_appears_as_a_board_column() {
        let (conn, project_id) = seeded_db("tasks-extra-status");
        // The seeded set sits at the cap: free an unreferenced row first so
        // the extra status fits.
        conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
            .unwrap();
        let added = add_status(&conn, "review", 7, "column.review").unwrap();
        assert_eq!(added.key, "review");
        assert_eq!(added.position, 7);
        add_task(&conn, project_id, "review", "Needs eyes", "D", &[]).unwrap();

        let board = get_board(&conn, project_id).unwrap();
        let keys: Vec<&str> = board
            .columns
            .iter()
            .map(|column| column.status.as_str())
            .collect();
        assert_eq!(
            keys,
            ["backlog", "explore", "propose", "apply", "verify", "done", "review"]
        );
        assert_eq!(column_tasks(&board, "review")[0].title, "Needs eyes");

        let columns = board_columns(&conn, project_id).unwrap();
        let keys: Vec<&str> = columns.iter().map(|(status, _)| status.as_str()).collect();
        assert_eq!(keys.last(), Some(&"review"));
    }

    #[test]
    fn a_rejected_add_status_returns_the_database_message_without_a_row() {
        let (conn, _) = seeded_db("tasks-status-cap");
        let seeded = list_statuses(&conn).unwrap().len();
        // The seeded set sits at the cap: the next insert is rejected, and
        // the limit lives only in the trigger, so no Rust constant restates it.
        let error = add_status(&conn, "extra", 100, "column.extra").unwrap_err();
        assert!(
            error.contains("status limit reached"),
            "unexpected error: {error}"
        );
        let statuses = list_statuses(&conn).unwrap();
        assert_eq!(statuses.len(), seeded);
        assert!(statuses.iter().all(|status| status.key != "extra"));
    }

    #[test]
    fn board_columns_expose_every_status_in_order_with_positions() {
        let (conn, project_id) = seeded_db("tasks-board-columns");
        add_task(&conn, project_id, "done", "First", "D", &[]).unwrap();
        add_task(&conn, project_id, "done", "Second", "D", &[]).unwrap();
        add_task(&conn, project_id, "propose", "Propose task", "D", &[]).unwrap();

        let columns = board_columns(&conn, project_id).unwrap();
        let keys: Vec<&str> = columns.iter().map(|(status, _)| status.as_str()).collect();
        let rows = list_statuses(&conn).unwrap();
        let row_keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(keys, row_keys);

        let column = |status: &str| {
            columns
                .iter()
                .find(|(name, _)| name == status)
                .map(|(_, tasks)| tasks)
                .unwrap()
        };
        assert_eq!(column("propose")[0].title, "Propose task");
        let done = column("done");
        assert_eq!(done.len(), 2);
        let positions: Vec<i64> = done.iter().map(|t| t.position).collect();
        assert_eq!(positions, [0, 1]);
    }
}
