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
/// ties within a millisecond. Stale pending ask questions are repaired first,
/// so the listing and its DTOs always agree with the status derivation.
pub fn list(conn: &Connection, task_id: i64) -> Result<Vec<TaskMessageDto>, String> {
    repair_stale_asks(conn, Some(task_id))?;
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

/// Resolves every pending ask question of one task in one statement: a
/// delivered reply closes all open questions of the task, so an older
/// question cannot outlive a later answer. Returns the number of rows
/// resolved; a repeat finds none pending.
pub fn resolve_pending_asks(conn: &Connection, task_id: i64) -> Result<usize, String> {
    let changed = conn
        .execute(
            "UPDATE task_messages SET answered_at = ?2
             WHERE task_id = ?1 AND kind = 'ask_question' AND answered_at IS NULL",
            params![task_id.to_string(), chrono::Local::now().timestamp_millis()],
        )
        .map_err(|e| e.to_string())?;
    Ok(changed)
}

/// Repairs stale pending ask questions from stored thread history: a pending
/// ask is resolved when the task's thread contains a user prompt ordered after
/// it by the thread's own order (`created_at`, then `id`). `task_id` scopes
/// the repair to one task; `None` repairs every task. Idempotent — a repeat
/// finds no stale rows.
pub fn repair_stale_asks(conn: &Connection, task_id: Option<i64>) -> Result<usize, String> {
    let now = chrono::Local::now().timestamp_millis();
    let changed = match task_id {
        Some(task_id) => conn.execute(
            "UPDATE task_messages AS question
             SET answered_at = ?2
             WHERE question.task_id = ?1
               AND question.kind = 'ask_question'
               AND question.answered_at IS NULL
               AND EXISTS (
                   SELECT 1 FROM task_messages AS prompt
                   WHERE prompt.task_id = question.task_id
                     AND prompt.role = 'user'
                     AND prompt.kind = 'prompt'
                     AND (prompt.created_at > question.created_at
                          OR (prompt.created_at = question.created_at
                              AND prompt.id > question.id))
               )",
            params![task_id.to_string(), now],
        ),
        None => conn.execute(
            "UPDATE task_messages AS question
             SET answered_at = ?1
             WHERE question.kind = 'ask_question'
               AND question.answered_at IS NULL
               AND EXISTS (
                   SELECT 1 FROM task_messages AS prompt
                   WHERE prompt.task_id = question.task_id
                     AND prompt.role = 'user'
                     AND prompt.kind = 'prompt'
                     AND (prompt.created_at > question.created_at
                          OR (prompt.created_at = question.created_at
                              AND prompt.id > question.id))
               )",
            params![now],
        ),
    }
    .map_err(|e| e.to_string())?;
    Ok(changed)
}

/// The task ids that carry a pending ask question — `kind = 'ask_question'`
/// with `answered_at` NULL — for the execution-status derivation. Stale rows
/// with a later delivered prompt are repaired first. Legacy `question` rows
/// are permission rows and never match.
pub fn pending_ask_task_ids(conn: &Connection) -> Result<Vec<i64>, String> {
    repair_stale_asks(conn, None)?;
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

    fn second_task(conn: &Connection, name: &str) -> i64 {
        let project = projects::add_project(conn, name).unwrap();
        tasks::add_task(conn, project.id, "propose", "Task", "Description", &[])
            .unwrap()
            .id
    }

    fn insert_at(
        conn: &Connection,
        id: &str,
        task_id: i64,
        role: &str,
        kind: &str,
        created_at: i64,
    ) {
        conn.execute(
            "INSERT INTO task_messages
                (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, NULL, ?6)",
            params![id, task_id.to_string(), role, kind, id, created_at],
        )
        .unwrap();
    }

    #[test]
    fn resolve_pending_asks_is_task_scoped_and_only_touches_pending_questions() {
        let (conn, task_id) = seeded("thread-resolve-asks");
        let other_task = second_task(&conn, "Other");
        let first = append(&conn, task_id, None, "agent", Some("ask_question"), "First?", None)
            .unwrap();
        let second =
            append(&conn, task_id, None, "agent", Some("ask_question"), "Second?", None)
                .unwrap();
        let other = append(&conn, other_task, None, "agent", Some("ask_question"), "Other?", None)
            .unwrap();
        let prompt = append(&conn, task_id, None, "user", Some("prompt"), "go", None).unwrap();
        let permission =
            append(&conn, task_id, None, "system", Some("question"), "allow?", None).unwrap();
        assert!(mark_answered(&conn, &first.id).unwrap());
        let first_answered_at = get(&conn, &first.id).unwrap().unwrap().answered_at;

        // One statement resolves the task's remaining pending ask only.
        assert_eq!(resolve_pending_asks(&conn, task_id).unwrap(), 1);
        assert!(get(&conn, &second.id).unwrap().unwrap().answered_at.is_some());
        assert_eq!(
            get(&conn, &first.id).unwrap().unwrap().answered_at,
            first_answered_at
        );
        assert_eq!(get(&conn, &other.id).unwrap().unwrap().answered_at, None);
        assert_eq!(get(&conn, &prompt.id).unwrap().unwrap().answered_at, None);
        assert_eq!(get(&conn, &permission.id).unwrap().unwrap().answered_at, None);
        // A repeat finds nothing left to resolve.
        assert_eq!(resolve_pending_asks(&conn, task_id).unwrap(), 0);
    }

    #[test]
    fn thread_listing_repairs_stale_asks_and_keeps_latest_questions_pending() {
        let (conn, task_a) = seeded("thread-repair-list");
        let task_b = second_task(&conn, "Project B");
        let task_c = second_task(&conn, "Project C");
        let task_d = second_task(&conn, "Project D");
        let task_e = second_task(&conn, "Project E");

        // Ask followed by a later delivered prompt: stale.
        insert_at(&conn, "q_a", task_a, "agent", "ask_question", 100);
        insert_at(&conn, "p_a", task_a, "user", "prompt", 200);
        // Same-millisecond tie with a smaller prompt id: the prompt is ordered
        // before the question, so the question stays pending.
        insert_at(&conn, "q_b", task_b, "agent", "ask_question", 100);
        insert_at(&conn, "p_b0", task_b, "user", "prompt", 100);
        // Same-millisecond tie with a greater prompt id: later, so repaired.
        insert_at(&conn, "q_c", task_c, "agent", "ask_question", 100);
        insert_at(&conn, "q_c1", task_c, "user", "prompt", 100);
        // Latest unanswered question with an earlier prompt: stays pending.
        insert_at(&conn, "p_d", task_d, "user", "prompt", 100);
        insert_at(&conn, "q_d", task_d, "agent", "ask_question", 200);
        // A later agent reply is not a delivered user prompt.
        insert_at(&conn, "q_e", task_e, "agent", "ask_question", 100);
        insert_at(&conn, "r_e", task_e, "agent", "reply", 200);

        let thread_a = list(&conn, task_a).unwrap();
        let question_a = thread_a.iter().find(|m| m.id == "q_a").unwrap();
        let repaired_at = question_a.answered_at.expect("stale ask must be answered");
        assert!(repaired_at > 0);
        // Repeat repair is idempotent and the timestamp does not move.
        assert_eq!(repair_stale_asks(&conn, Some(task_a)).unwrap(), 0);
        let thread_a = list(&conn, task_a).unwrap();
        assert_eq!(
            thread_a.iter().find(|m| m.id == "q_a").unwrap().answered_at,
            Some(repaired_at)
        );

        let thread_c = list(&conn, task_c).unwrap();
        assert!(thread_c.iter().find(|m| m.id == "q_c").unwrap().answered_at.is_some());

        let thread_b = list(&conn, task_b).unwrap();
        assert_eq!(thread_b.iter().find(|m| m.id == "q_b").unwrap().answered_at, None);
        let thread_d = list(&conn, task_d).unwrap();
        assert_eq!(thread_d.iter().find(|m| m.id == "q_d").unwrap().answered_at, None);
        let thread_e = list(&conn, task_e).unwrap();
        assert_eq!(thread_e.iter().find(|m| m.id == "q_e").unwrap().answered_at, None);
    }

    #[test]
    fn pending_derivation_repairs_stale_asks_and_stays_repaired() {
        let (conn, stale_task) = seeded("thread-repair-pending");
        let waiting_task = second_task(&conn, "Waiting");
        insert_at(&conn, "q_stale", stale_task, "agent", "ask_question", 100);
        insert_at(&conn, "p_later", stale_task, "user", "prompt", 200);
        insert_at(&conn, "q_waiting", waiting_task, "agent", "ask_question", 300);

        assert_eq!(pending_ask_task_ids(&conn).unwrap(), vec![waiting_task]);
        let repaired = get(&conn, "q_stale").unwrap().unwrap();
        assert!(repaired.answered_at.is_some());
        // Repeat reads keep the repaired row resolved and the question pending.
        assert_eq!(pending_ask_task_ids(&conn).unwrap(), vec![waiting_task]);
        assert_eq!(repair_stale_asks(&conn, None).unwrap(), 0);
        assert!(list(&conn, stale_task)
            .unwrap()
            .iter()
            .find(|m| m.id == "q_stale")
            .unwrap()
            .answered_at
            .is_some());
        assert_eq!(
            list(&conn, waiting_task)
                .unwrap()
                .iter()
                .find(|m| m.id == "q_waiting")
                .unwrap()
                .answered_at,
            None
        );
    }
}
