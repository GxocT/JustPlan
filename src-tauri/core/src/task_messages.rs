//! The task chat thread (`task_messages`), shared by the server API and
//! anything else that needs the rows.
//!
//! The table stores the task id as text so SQLite resolves it to the
//! integer `tasks.id` for the join and the cascade: deleting a task removes
//! its thread. Server messages carry the OpenCode message id as
//! `oc_message_id` — the backfill's idempotency key, guarded by the partial
//! unique index, so a repeated reconcile stores the message once; local-only
//! rows keep it NULL. The rows themselves are written by the backfill and
//! the dispatch/follow-up appends; the event relay never writes here.

use rusqlite::{params, Connection};

use justplan_protocol::{TaskMessageDto, TaskMessageHistoryDto};

/// The row the thread reads, shared by the listing and the append's
/// answer.
fn row_to_dto(row: &rusqlite::Row) -> rusqlite::Result<TaskMessageDto> {
    let stored: String = row.get(1)?;
    Ok(TaskMessageDto {
        id: row.get(0)?,
        task_id: stored.parse().unwrap_or_default(),
        session_id: row.get(2)?,
        role: row.get(3)?,
        kind: row.get(4)?,
        text: row.get(5)?,
        answered_at: row.get(6)?,
        created_at: row.get(7)?,
    })
}

const ROW_COLUMNS: &str =
    "id, task_id, session_id, role, kind, text, answered_at, created_at";

/// The task's thread in order: creation time first, the row id breaking
/// ties within a millisecond.
pub fn list(conn: &Connection, task_id: i64) -> Result<Vec<TaskMessageDto>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {ROW_COLUMNS} FROM task_messages WHERE task_id = ?1
             ORDER BY created_at, id"
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![task_id.to_string()], row_to_dto)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// One thread row by its id; `None` when no message carries it. The answer
/// command resolves a question through this before sending anything.
pub fn get(conn: &Connection, id: &str) -> Result<Option<TaskMessageDto>, String> {
    match conn.query_row(
        &format!("SELECT {ROW_COLUMNS} FROM task_messages WHERE id = ?1"),
        params![id],
        row_to_dto,
    ) {
        Ok(dto) => Ok(Some(dto)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Marks one ask question answered: `answered_at` is set to now, once —
/// the update only touches a pending `ask_question` row, so a repeat finds
/// nothing to mark and answers false. Other kinds never match.
pub fn mark_answered(conn: &Connection, id: &str) -> Result<bool, String> {
    let changed = conn
        .execute(
            "UPDATE task_messages SET answered_at = ?2
             WHERE id = ?1 AND kind = 'ask_question' AND answered_at IS NULL",
            params![id, chrono::Local::now().timestamp_millis()],
        )
        .map_err(|e| e.to_string())?;
    Ok(changed > 0)
}

/// The task ids that carry a pending ask question — `kind = 'ask_question'`
/// with `answered_at` NULL — for the execution-status derivation. Legacy
/// `question` rows are permission rows and never match.
pub fn pending_ask_task_ids(conn: &Connection) -> Result<Vec<i64>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT task_id FROM task_messages
             WHERE kind = 'ask_question' AND answered_at IS NULL",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|stored| stored.parse().ok())
        .collect())
}

/// Reconciles one session's message history into the task's thread: every
/// message upserts by its OpenCode message id, so a repeated backfill is a
/// no-op and a message the relay already saw is stored exactly once. The
/// kind follows the role — a user message is a prompt, an agent message a
/// reply — and the row id is the message id itself, stable across runs.
pub fn backfill(
    conn: &Connection,
    task_id: i64,
    session_id: &str,
    messages: &[TaskMessageHistoryDto],
) -> Result<(), String> {
    for message in messages {
        let kind = match message.role.as_str() {
            "user" => "prompt",
            "agent" => "reply",
            other => return Err(format!("unsupported backfill role {other}")),
        };
        conn.execute(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(oc_message_id) WHERE oc_message_id IS NOT NULL
             DO UPDATE SET
                session_id = excluded.session_id,
                text = excluded.text,
                created_at = excluded.created_at",
            params![
                message.id,
                task_id.to_string(),
                session_id,
                message.role,
                kind,
                message.text,
                message.id,
                message.created_at,
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Appends one message to the thread: the dispatch prompts and the
/// follow-ups enter through here, stored under the id the service stored
/// them under. A repeat of an already-stored id — a retry whose send
/// succeeded twice — stores nothing new, and the answer is the stored row.
pub fn append(
    conn: &Connection,
    task_id: i64,
    session_id: Option<&str>,
    role: &str,
    kind: Option<&str>,
    text: &str,
    oc_message_id: Option<&str>,
) -> Result<TaskMessageDto, String> {
    if !matches!(role, "user" | "agent" | "system") {
        return Err(format!("unsupported message role {role}"));
    }
    if let Some(kind) = kind {
        if !matches!(
            kind,
            "prompt" | "reply" | "question" | "error" | "ask_question"
        ) {
            return Err(format!("unsupported message kind {kind}"));
        }
    }
    if text.is_empty() {
        return Err("a thread message needs text".to_string());
    }
    let id = match oc_message_id {
        Some(id) => id.to_string(),
        None => {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let millis = chrono::Local::now().timestamp_millis();
            format!(
                "tm_{millis}_{}",
                NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            )
        }
    };
    conn.execute(
        "INSERT INTO task_messages
            (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT DO NOTHING",
        params![
            id,
            task_id.to_string(),
            session_id,
            role,
            kind,
            text,
            oc_message_id,
            chrono::Local::now().timestamp_millis(),
        ],
    )
    .map_err(|e| e.to_string())?;
    conn.query_row(
        &format!("SELECT {ROW_COLUMNS} FROM task_messages WHERE id = ?1"),
        params![id],
        row_to_dto,
    )
    .map_err(|e| e.to_string())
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

    fn history(id: &str, role: &str, text: &str, created_at: i64) -> TaskMessageHistoryDto {
        TaskMessageHistoryDto {
            id: id.to_string(),
            role: role.to_string(),
            text: text.to_string(),
            created_at,
        }
    }

    #[test]
    fn a_backfilled_thread_lists_in_order_and_repeats_are_noops() {
        let (conn, task_id) = seeded("thread-backfill-list");
        assert!(list(&conn, task_id).unwrap().is_empty());

        backfill(
            &conn,
            task_id,
            "ses_a",
            &[
                history("msg_1", "user", "go", 100),
                history("msg_2", "agent", "done", 200),
            ],
        )
        .unwrap();
        // The same history again — e.g. relay and backfill both write it:
        // the thread still carries each message once.
        backfill(
            &conn,
            task_id,
            "ses_a",
            &[
                history("msg_1", "user", "go", 100),
                history("msg_2", "agent", "done", 200),
            ],
        )
        .unwrap();

        let thread = list(&conn, task_id).unwrap();
        assert_eq!(
            thread
                .iter()
                .map(|m| (m.id.as_str(), m.role.as_str(), m.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("msg_1", "user", "go"), ("msg_2", "agent", "done")]
        );
        // The kind follows the role and the session travels with the row.
        assert_eq!(thread[0].kind.as_deref(), Some("prompt"));
        assert_eq!(thread[1].kind.as_deref(), Some("reply"));
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_a"));
        assert_eq!(thread[0].task_id, task_id);
        assert_eq!(thread[1].created_at, 200);
    }

    #[test]
    fn a_reconciled_message_is_refreshed_not_duplicated() {
        // The upsert updates the stored text: a message committed after an
        // earlier partial fetch lands whole, still as one row.
        let (conn, task_id) = seeded("thread-backfill-refresh");
        backfill(&conn, task_id, "ses_a", &[history("msg_1", "agent", "partial", 100)]).unwrap();
        backfill(&conn, task_id, "ses_a", &[history("msg_1", "agent", "complete", 100)]).unwrap();

        let thread = list(&conn, task_id).unwrap();
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].text, "complete");
    }

    #[test]
    fn an_unsupported_role_is_refused_and_stores_nothing() {
        let (conn, task_id) = seeded("thread-backfill-role");
        let error = backfill(
            &conn,
            task_id,
            "ses_a",
            &[history("msg_1", "system", "noise", 100)],
        )
        .unwrap_err();
        assert_eq!(error, "unsupported backfill role system");
        assert!(list(&conn, task_id).unwrap().is_empty());
    }

    #[test]
    fn an_append_stores_under_the_message_id_and_a_repeat_stores_nothing_new() {
        let (conn, task_id) = seeded("thread-append-idempotent");
        let stored = append(&conn, task_id, Some("ses_a"), "user", Some("prompt"), "go", Some("msg_1")).unwrap();
        assert_eq!(stored.id, "msg_1");
        assert_eq!(stored.task_id, task_id);
        assert_eq!(stored.session_id.as_deref(), Some("ses_a"));
        assert_eq!(stored.kind.as_deref(), Some("prompt"));
        // The retry of a send that succeeded twice: the stored row stands.
        let again = append(&conn, task_id, Some("ses_a"), "user", Some("prompt"), "go", Some("msg_1")).unwrap();
        assert_eq!(again, stored);
        assert_eq!(list(&conn, task_id).unwrap().len(), 1);
    }

    #[test]
    fn an_append_without_an_id_gets_a_local_one() {
        let (conn, task_id) = seeded("thread-append-local-id");
        let stored = append(&conn, task_id, None, "system", Some("question"), "allow?", None).unwrap();
        assert!(stored.id.starts_with("tm_"), "unexpected id: {}", stored.id);
        assert_eq!(stored.session_id, None);
        assert_eq!(list(&conn, task_id).unwrap().len(), 1);
    }

    #[test]
    fn an_invalid_append_is_refused_before_anything_stores() {
        let (conn, task_id) = seeded("thread-append-invalid");
        assert_eq!(
            append(&conn, task_id, None, "ghost", None, "x", None).unwrap_err(),
            "unsupported message role ghost"
        );
        assert_eq!(
            append(&conn, task_id, None, "user", Some("shout"), "x", None).unwrap_err(),
            "unsupported message kind shout"
        );
        assert_eq!(
            append(&conn, task_id, None, "user", None, "", None).unwrap_err(),
            "a thread message needs text"
        );
        assert!(list(&conn, task_id).unwrap().is_empty());
    }

    #[test]
    fn deleting_the_task_cascades_the_thread_away() {
        let (conn, task_id) = seeded("thread-backfill-cascade");
        backfill(&conn, task_id, "ses_a", &[history("msg_1", "user", "go", 100)]).unwrap();

        tasks::delete_task(&conn, task_id).unwrap();

        assert!(list(&conn, task_id).unwrap().is_empty());
    }

    // ---- the agent-ask lifecycle ----

    #[test]
    fn an_ask_question_starts_pending_and_marking_once_clears_it() {
        let (conn, task_id) = seeded("thread-ask-pending");
        let stored =
            append(&conn, task_id, None, "agent", Some("ask_question"), "Which one?", None)
                .unwrap();
        assert_eq!(stored.kind.as_deref(), Some("ask_question"));
        assert_eq!(stored.answered_at, None);
        // The derivation sees the task as pending.
        assert_eq!(pending_ask_task_ids(&conn).unwrap(), vec![task_id]);
        // A legacy permission row never matches the derivation.
        append(&conn, task_id, None, "system", Some("question"), "allow?", None).unwrap();
        assert_eq!(pending_ask_task_ids(&conn).unwrap(), vec![task_id]);

        // get carries the row back unchanged...
        let fetched = get(&conn, &stored.id).unwrap().unwrap();
        assert_eq!(fetched, stored);
        // ...and marking answers it once.
        assert!(mark_answered(&conn, &stored.id).unwrap());
        let fetched = get(&conn, &stored.id).unwrap().unwrap();
        assert!(fetched.answered_at.is_some());
        // The second marking finds nothing: the row is no longer pending.
        assert!(!mark_answered(&conn, &stored.id).unwrap());
        assert!(pending_ask_task_ids(&conn).unwrap().is_empty());
        // A non-question kind never marks.
        let prompt = append(&conn, task_id, None, "user", Some("prompt"), "go", None).unwrap();
        assert!(!mark_answered(&conn, &prompt.id).unwrap());
    }

    #[test]
    fn get_answers_none_for_an_unknown_id() {
        let (conn, _task_id) = seeded("thread-ask-unknown");
        assert!(get(&conn, "nope").unwrap().is_none());
    }
}
