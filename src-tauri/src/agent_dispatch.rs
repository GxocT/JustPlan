//! App-side dispatch orchestration: the only module that knows both the
//! OpenCode client and the JustPlan database.
//!
//! Mirrors how `mcp/` pairs with `mcp_justplan.rs`: dispatch, interrupt,
//! status resolution, the task-to-session mapping (`agent_runs`), the event
//! fan-out to the frontend as `agent-event` events and the resync policy
//! live here; `lib.rs` keeps thin delegating commands and state wiring.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};

use crate::dto::{AgentPermissionDto, AgentStatusDto};
use crate::opencode::client::{self, ClientError};

/// The per-task single-flight registry, as app state: a task with a dispatch
/// in flight rejects a second activation, so a double click cannot send two
/// prompts. Held by `AppState` and injected into [`dispatch`], so tests own
/// their own registry.
pub(crate) type InFlight = Mutex<HashSet<i64>>;

/// Releases the task from the single-flight registry when the dispatch
/// finishes, whatever the outcome — a failed dispatch must not lock the task
/// out of its next attempt.
struct FlightGuard<'a> {
    registry: &'a InFlight,
    task_id: i64,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.registry.lock() {
            registry.remove(&self.task_id);
        }
    }
}

/// Turns a client failure into the message the card shows. The unavailable
/// cases name starting OpenCode as the fix (spec: dispatch reports an
/// unavailable state naming the fix, and the rest keeps working).
fn describe(error: ClientError) -> String {
    match error {
        ClientError::NoRegistration(_) => {
            "OpenCode is not running: start OpenCode and try again".to_string()
        }
        ClientError::BadUrl => {
            "the OpenCode service registration is not usable: restart OpenCode".to_string()
        }
        ClientError::Unreachable => {
            "the OpenCode service is not reachable: start OpenCode and try again".to_string()
        }
        ClientError::Unauthorized => {
            "OpenCode rejected the service credentials: restart OpenCode".to_string()
        }
        ClientError::Http(status) => format!("OpenCode answered with HTTP {status}"),
        ClientError::Malformed => "OpenCode answered with an unexpected payload".to_string(),
    }
}

/// The task-to-session mapping: the session id and the directory the
/// session was created in. The directory is what makes a changed working
/// directory start a fresh session.
struct Mapping {
    session_id: String,
    directory: String,
}

/// Reads the mapping of one task. The task id travels as the text the table
/// stores; SQLite converts it to the integer `tasks.id` for the join and the
/// cascade.
fn read_mapping(conn: &Connection, task_id: i64) -> Result<Option<Mapping>, String> {
    conn.query_row(
        "SELECT session_id, directory FROM agent_runs WHERE task_id = ?1",
        params![task_id.to_string()],
        |row| {
            Ok(Mapping {
                session_id: row.get(0)?,
                directory: row.get(1)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

/// Writes or replaces the mapping of one task. Written before the prompt
/// goes out, so a failed send leaves a known idle session for the retry.
fn write_mapping(
    conn: &Connection,
    task_id: i64,
    session_id: &str,
    directory: &str,
) -> Result<(), String> {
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
    Ok(())
}

/// The project's working directory for a task, validated for dispatch: it
/// must be set, and it must exist as a directory. A missing or stale path is
/// a clear error, not a service failure (spec), and no session is created.
fn dispatch_workdir(conn: &Connection, task_id: i64) -> Result<String, String> {
    let project_id: i64 = conn
        .query_row(
            "SELECT project_id FROM tasks WHERE id = ?1",
            params![task_id],
            |row| row.get(0),
        )
        .map_err(|_| format!("task {task_id} not found"))?;
    let workdir: Option<String> = conn
        .query_row(
            "SELECT workdir FROM projects WHERE id = ?1",
            params![project_id],
            |row| row.get(0),
        )
        .map_err(|_| format!("project {project_id} not found"))?;
    let workdir = workdir
        .map(|dir| dir.trim().to_string())
        .filter(|dir| !dir.is_empty())
        .ok_or_else(|| {
            "the project has no working directory: set one before dispatching".to_string()
        })?;
    if !Path::new(&workdir).is_dir() {
        return Err(format!(
            "the working directory {workdir} does not exist or is not a directory"
        ));
    }
    Ok(workdir)
}

/// Dispatches a task: validates the working directory, creates a session
/// only when there is none or its mapped one was created elsewhere, persists
/// the mapping with its directory, then sends the prompt under the per-task
/// single-flight guard. The prompt carries a fresh idempotency id per
/// attempt, so the send itself is retry-safe; the board column is never
/// touched — task status changes come only from the agent's MCP write-back.
pub(crate) fn dispatch(
    conn: &Connection,
    registration_path: &Path,
    task_id: i64,
    prompt_text: &str,
    registry: &InFlight,
) -> Result<(), String> {
    // Single-flight: one dispatch in flight per task; a second activation
    // while the first runs is rejected, never queued into a second prompt.
    {
        let mut registry = registry.lock().map_err(|e| e.to_string())?;
        if !registry.insert(task_id) {
            return Err("a dispatch for this task is already in progress".to_string());
        }
    }
    let _guard = FlightGuard {
        registry,
        task_id,
    };

    let workdir = dispatch_workdir(conn, task_id)?;
    let session_id = match read_mapping(conn, task_id)? {
        // The mapped session was created in the current working directory:
        // a follow-up reuses it, no new session (spec).
        Some(mapping) if mapping.directory == workdir => mapping.session_id,
        // No session, or it was created elsewhere: a fresh session in the
        // current directory; the mapping is replaced and the old session is
        // left untouched (spec).
        _ => {
            let session =
                client::create_session(registration_path, &workdir).map_err(describe)?;
            write_mapping(conn, task_id, &session.id, &workdir)?;
            session.id
        }
    };

    let message_id = client::fresh_message_id();
    client::send_prompt(registration_path, &session_id, prompt_text, &message_id)
        .map_err(describe)?;
    Ok(())
}

/// Interrupts the mapped session's active run. Interrupting never moves the
/// task between board columns (spec); the interrupted status arrives through
/// the event stream, not from this call.
pub(crate) fn interrupt(
    conn: &Connection,
    registration_path: &Path,
    task_id: i64,
) -> Result<(), String> {
    let mapping = read_mapping(conn, task_id)?
        .ok_or_else(|| "this task has no OpenCode session to interrupt".to_string())?;
    client::interrupt_session(registration_path, &mapping.session_id).map_err(describe)
}

/// Resolves every mapped task's current state from the service: the session
/// outcome plus the pending permission requests. The event stream is
/// live-only, so this is the resync source after a gap or a restart.
/// Per-task failures travel as the row's `error` — one unreachable session
/// never loses the others.
pub(crate) fn agent_statuses(
    conn: &Connection,
    registration_path: &Path,
) -> Result<Vec<AgentStatusDto>, String> {
    let mut stmt = conn
        .prepare("SELECT task_id, session_id FROM agent_runs ORDER BY task_id")
        .map_err(|e| e.to_string())?;
    // The task id travels as the text the table stores; every row was
    // written from an i64, so the parse cannot fail — an unparseable row
    // would be a corrupted mapping, skipped rather than fatal.
    let mappings: Vec<(i64, String)> = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|(task_id, session_id)| Some((task_id.parse().ok()?, session_id)))
        .collect();

    let mut statuses = Vec::new();
    for (task_id, session_id) in mappings {
        let mut outcome = None;
        let mut permissions = Vec::new();
        let mut error = None;
        match client::get_session(registration_path, &session_id) {
            Ok(session) => outcome = session.outcome,
            Err(client_error) => error = Some(describe(client_error)),
        }
        // Pending approvals are fetched only for a session that answered:
        // they are what the card shows while the agent waits.
        if error.is_none() {
            match client::list_permissions(registration_path, &session_id) {
                Ok(requests) => {
                    permissions = requests
                        .into_iter()
                        .map(|request| AgentPermissionDto {
                            id: request.id,
                            action: request.action,
                            resources: request.resources,
                            message: request.message,
                        })
                        .collect();
                }
                Err(client_error) => error = Some(describe(client_error)),
            }
        }
        statuses.push(AgentStatusDto {
            task_id,
            session_id,
            outcome,
            permissions,
            error,
        });
    }
    Ok(statuses)
}

/// Best-effort hook before a task delete: interrupts the mapped run while
/// the mapping still exists, so no orphan keeps working on a deleted task.
/// A failure is reported, never returned — a local board operation must not
/// be held hostage by an external service; the cascade removes the mapping
/// either way.
pub(crate) fn before_task_delete(
    conn: &Connection,
    registration_path: &Path,
    task_id: i64,
) {
    match read_mapping(conn, task_id) {
        Ok(Some(mapping)) => {
            if let Err(error) = client::interrupt_session(registration_path, &mapping.session_id)
            {
                // A session gone from the service has nothing to interrupt;
                // anything else is worth a line, but never the delete.
                if !matches!(error, ClientError::Http(404)) {
                    eprintln!(
                        "agent_dispatch: could not interrupt the run of task {task_id}: {}",
                        describe(error)
                    );
                }
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!(
            "agent_dispatch: could not read the mapping of task {task_id}: {error}"
        ),
    }
}

/// The project variant of [`before_task_delete`]: every mapped run of the
/// project, before the cascade takes the tasks and their mappings away.
pub(crate) fn before_project_delete(
    conn: &Connection,
    registration_path: &Path,
    project_id: i64,
) {
    let task_ids: Vec<i64> = conn
        .prepare(
            "SELECT r.task_id FROM agent_runs r \
             JOIN tasks t ON r.task_id = t.id WHERE t.project_id = ?1",
        )
        .map_err(|e| e.to_string())
        .and_then(|mut stmt| {
            stmt.query_map(params![project_id], |row| row.get::<_, String>(0))
                .map(|rows| {
                    rows.filter_map(Result::ok)
                        .filter_map(|task_id| task_id.parse().ok())
                        .collect()
                })
                .map_err(|e| e.to_string())
        })
        .unwrap_or_else(|error| {
            eprintln!(
                "agent_dispatch: could not list the runs of project {project_id}: {error}"
            );
            Vec::new()
        });
    for task_id in task_ids {
        before_task_delete(conn, registration_path, task_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::testutil::{
        registration_json, status_response, Stub, TempRegistration,
    };
    use rusqlite::Connection;
    use std::sync::Arc;

    /// A migrated database in a fresh temp directory, foreign keys on.
    fn seeded_db(tag: &str) -> Connection {
        let dir = crate::db::temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();
        conn
    }

    /// A project whose working directory is `workdir`, plus one task in it;
    /// returns the task id.
    fn task_in_project_with(conn: &Connection, workdir: &str) -> i64 {
        let project = crate::projects::add_project(conn, "Garden").unwrap();
        if !workdir.is_empty() {
            crate::projects::update_project(
                conn,
                project.id,
                "Garden",
                0,
                None,
                Some(workdir),
            )
            .unwrap();
        }
        crate::tasks::add_task(conn, project.id, "todo", "Water plants", "Morning routine")
            .unwrap()
            .id
    }

    /// A real directory to point a project at.
    fn real_dir(tag: &str) -> String {
        crate::db::temp_dir(tag).display().to_string()
    }

    /// A task id for tests that only need a row the mapping can point at.
    fn lone_task(conn: &Connection, tag: &str) -> i64 {
        task_in_project_with(conn, &real_dir(tag))
    }

    /// A minimal session-create answer: a fresh session, no outcome.
    const CREATED: &str = r#"{"data":{"id":"ses_new"}}"#;
    /// A minimal prompt answer: the stored inbox item.
    const PROMPTED: &str = r#"{"data":{"id":"msg_stored"}}"#;
    /// An interrupt answer.
    const INTERRUPTED: &str = r#"{"interrupted":true}"#;

    #[test]
    fn dispatch_creates_a_session_in_the_workdir_and_sends_the_prompt() {
        let conn = seeded_db("dispatch-create");
        let workdir = real_dir("dispatch-create-dir");
        let task_id = task_in_project_with(&conn, &workdir);
        let stub = Stub::start(vec![
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-create", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&conn, &temp.path, task_id, "Apply task T-42", &registry).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        // The session is created in the project's working directory.
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": workdir } })
        );
        // The prompt goes to the new session with the rendered text.
        assert_eq!(requests[1].path, "/api/session/ses_new/prompt");
        let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(body["text"], serde_json::json!("Apply task T-42"));
        assert!(body["id"].as_str().unwrap().starts_with("msg_"));
        // The mapping is persisted with its directory.
        let mapping = read_mapping(&conn, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_new");
        assert_eq!(mapping.directory, workdir);
        stub.stop();
    }

    #[test]
    fn dispatch_without_a_working_directory_fails_and_creates_no_session() {
        let conn = seeded_db("dispatch-noworkdir");
        let task_id = task_in_project_with(&conn, "");
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("dispatch-noworkdir", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        let error = dispatch(&conn, &temp.path, task_id, "text", &registry).unwrap_err();
        assert!(error.contains("working directory"), "unexpected error: {error}");
        // No session was created: the service was never called.
        assert_eq!(stub.request_count(), 0);
        assert!(read_mapping(&conn, task_id).unwrap().is_none());
        stub.stop();
    }

    #[test]
    fn dispatch_with_a_stale_working_directory_fails_and_creates_no_session() {
        let conn = seeded_db("dispatch-stale");
        let root = crate::db::temp_dir("dispatch-stale-root");
        // A path that does not exist, and a path that is a file, not a dir.
        let missing = root.join("gone").display().to_string();
        let file = root.join("plain.txt");
        std::fs::write(&file, b"x").unwrap();
        let task_id = task_in_project_with(&conn, &missing);
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("dispatch-stale", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        let error = dispatch(&conn, &temp.path, task_id, "text", &registry).unwrap_err();
        assert!(
            error.contains("does not exist or is not a directory"),
            "unexpected error: {error}"
        );
        assert_eq!(stub.request_count(), 0);

        // Point the project at the file: still not a directory.
        crate::projects::update_project(
            &conn,
            1,
            "Garden",
            0,
            None,
            Some(&file.display().to_string()),
        )
        .unwrap();
        let error = dispatch(&conn, &temp.path, task_id, "text", &registry).unwrap_err();
        assert!(
            error.contains("does not exist or is not a directory"),
            "unexpected error: {error}"
        );
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn dispatch_reuses_the_mapped_session_in_the_same_directory() {
        let conn = seeded_db("dispatch-reuse");
        let workdir = real_dir("dispatch-reuse-dir");
        let task_id = task_in_project_with(&conn, &workdir);
        // An existing mapping in the current directory: a follow-up.
        write_mapping(&conn, task_id, "ses_idle", &workdir).unwrap();
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp =
            TempRegistration::new("dispatch-reuse", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&conn, &temp.path, task_id, "follow-up", &registry).unwrap();

        let requests = stub.requests();
        // No session create: the prompt goes to the mapped session.
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/api/session/ses_idle/prompt");
        stub.stop();
    }

    #[test]
    fn a_changed_working_directory_creates_a_fresh_session_and_replaces_the_mapping() {
        let conn = seeded_db("dispatch-changed");
        let old_dir = real_dir("dispatch-changed-old");
        let new_dir = real_dir("dispatch-changed-new");
        let task_id = task_in_project_with(&conn, &old_dir);
        // The mapped session was created in the old directory.
        write_mapping(&conn, task_id, "ses_old", &old_dir).unwrap();
        crate::projects::update_project(&conn, 1, "Garden", 0, None, Some(&new_dir)).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_fresh"}}"#),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "dispatch-changed",
            &registration_json(&stub.url, "pw"),
        );
        let registry = Mutex::new(HashSet::new());

        dispatch(&conn, &temp.path, task_id, "new directory", &registry).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        // A fresh session in the new directory...
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": new_dir } })
        );
        // ...and the prompt goes to it, not to the old session.
        assert_eq!(requests[1].path, "/api/session/ses_fresh/prompt");
        // The mapping is replaced; the old session is left untouched (no
        // call ever mentions it).
        let mapping = read_mapping(&conn, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_fresh");
        assert_eq!(mapping.directory, new_dir);
        assert!(!requests
            .iter()
            .any(|request| request.path.contains("ses_old")));
        stub.stop();
    }

    #[test]
    fn each_dispatch_carries_a_fresh_message_id() {
        let conn = seeded_db("dispatch-fresh-id");
        let workdir = real_dir("dispatch-fresh-id-dir");
        let task_id = task_in_project_with(&conn, &workdir);
        write_mapping(&conn, task_id, "ses_idle", &workdir).unwrap();
        let stub = Stub::start(vec![
            status_response(200, PROMPTED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-fresh-id", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&conn, &temp.path, task_id, "first", &registry).unwrap();
        dispatch(&conn, &temp.path, task_id, "second", &registry).unwrap();

        let ids: Vec<String> = stub
            .requests()
            .iter()
            .map(|request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                body["id"].as_str().unwrap().to_string()
            })
            .collect();
        assert_ne!(ids[0], ids[1], "both sends carried the same id: {ids:?}");
        stub.stop();
    }

    #[test]
    fn a_double_activation_sends_one_prompt() {
        let root = crate::db::temp_dir("dispatch-double");
        let db_path = root.join("planner.db");
        let workdir = real_dir("dispatch-double-dir");
        let task_id = {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            crate::db::migrate(&conn).unwrap();
            task_in_project_with(&conn, &workdir)
        };
        // Two connections to the same database: the first dispatch holds its
        // own connection while the stub blocks it inside the HTTP call.
        let open = |path: &std::path::Path| {
            let conn = Connection::open(path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn
        };
        let conn_a = open(&db_path);
        let conn_b = open(&db_path);

        // The stub blocks the first request until the test releases it, so
        // the second activation lands while the first is still in flight.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(Some(release_rx));
        let stub = Stub::start_with_hook(
            vec![status_response(200, CREATED), status_response(200, PROMPTED)],
            Arc::new(move |_count: usize| {
                let mut slot = release_rx.lock().unwrap();
                if let Some(receiver) = slot.as_mut() {
                    let _ = receiver.recv();
                    *slot = None;
                }
            }),
        );
        let temp =
            TempRegistration::new("dispatch-double", &registration_json(&stub.url, "pw"));
        let registry: Arc<InFlight> = Arc::new(Mutex::new(HashSet::new()));

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let handle = {
            let registration_path = temp.path.clone();
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                let result = dispatch(
                    &conn_a,
                    &registration_path,
                    task_id,
                    "double",
                    &registry,
                );
                result_tx.send(result).unwrap();
            })
        };
        // Wait until the first dispatch holds the single-flight slot: it is
        // taken before the first HTTP call, so the stub is about to block.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !registry.lock().unwrap().contains(&task_id) {
            assert!(
                std::time::Instant::now() < deadline,
                "the first dispatch never took the slot"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // The second activation is rejected, never queued into a prompt.
        let error =
            dispatch(&conn_b, &temp.path, task_id, "double", &registry).unwrap_err();
        assert!(
            error.contains("already in progress"),
            "unexpected error: {error}"
        );

        // Release the stub; the first dispatch completes and frees the slot.
        release_tx.send(()).unwrap();
        handle.join().unwrap();
        let result = result_rx.recv().unwrap();
        result.unwrap();

        // Exactly one prompt for the dispatch: one create, one prompt.
        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path.ends_with("/prompt"))
                .count(),
            1
        );
        assert!(!registry.lock().unwrap().contains(&task_id));
        stub.stop();
    }

    #[test]
    fn interrupt_sends_the_interrupt_for_the_mapped_session() {
        let conn = seeded_db("dispatch-interrupt");
        let task_id = lone_task(&conn, "dispatch-interrupt-task");
        write_mapping(&conn, task_id, "ses_run", "C:\\work").unwrap();
        let stub = Stub::start(vec![status_response(200, INTERRUPTED)]);
        let temp =
            TempRegistration::new("dispatch-interrupt", &registration_json(&stub.url, "pw"));

        interrupt(&conn, &temp.path, task_id).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session/ses_run/interrupt");
        stub.stop();
    }

    #[test]
    fn interrupt_without_a_session_reports_instead_of_calling() {
        let conn = seeded_db("dispatch-interrupt-missing");
        let stub = Stub::start(vec![]);
        let temp = TempRegistration::new(
            "dispatch-interrupt-missing",
            &registration_json(&stub.url, "pw"),
        );

        let error = interrupt(&conn, &temp.path, 7).unwrap_err();
        assert!(error.contains("no OpenCode session"), "unexpected error: {error}");
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn agent_statuses_resolves_outcomes_and_pending_permissions() {
        let conn = seeded_db("dispatch-statuses");
        let task_id = lone_task(&conn, "dispatch-statuses-task");
        write_mapping(&conn, task_id, "ses_run", "C:\\work").unwrap();
        let stub = Stub::start(vec![
            status_response(
                200,
                r#"{"data":{"id":"ses_run","outcome":"succeeded"}}"#,
            ),
            status_response(
                200,
                r#"{"data":[{"id":"perm_x","sessionID":"ses_run","action":"bash","resources":["git push"],"message":"Push?"}]}"#,
            ),
        ]);
        let temp =
            TempRegistration::new("dispatch-statuses", &registration_json(&stub.url, "pw"));

        let statuses = agent_statuses(&conn, &temp.path).unwrap();

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].task_id, task_id);
        assert_eq!(statuses[0].session_id, "ses_run");
        assert_eq!(statuses[0].outcome.as_deref(), Some("succeeded"));
        assert_eq!(statuses[0].permissions.len(), 1);
        assert_eq!(statuses[0].permissions[0].id, "perm_x");
        assert_eq!(statuses[0].permissions[0].action, "bash");
        assert_eq!(statuses[0].error, None);
        stub.stop();
    }

    #[test]
    fn agent_statuses_reports_service_failures_per_row() {
        let conn = seeded_db("dispatch-statuses-error");
        let task_id = lone_task(&conn, "dispatch-statuses-error-task");
        write_mapping(&conn, task_id, "ses_gone", "C:\\work").unwrap();
        // The session is gone from the service: the row keeps its identity
        // and carries the error, no outcome, no permissions.
        let stub = Stub::start(vec![status_response(
            404,
            r#"{"_tag":"SessionNotFoundError","id":"ses_gone","message":"gone"}"#,
        )]);
        let temp = TempRegistration::new(
            "dispatch-statuses-error",
            &registration_json(&stub.url, "pw"),
        );

        let statuses = agent_statuses(&conn, &temp.path).unwrap();

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].outcome, None);
        assert!(statuses[0].permissions.is_empty());
        let error = statuses[0].error.as_deref().unwrap();
        assert!(error.contains("HTTP 404"), "unexpected error: {error}");
        stub.stop();
    }

    #[test]
    fn agent_statuses_without_a_registration_names_the_fix() {
        let conn = seeded_db("dispatch-statuses-noreg");
        let task_id = lone_task(&conn, "dispatch-statuses-noreg-task");
        write_mapping(&conn, task_id, "ses_run", "C:\\work").unwrap();
        let dir = crate::db::temp_dir("dispatch-statuses-noreg-dir");
        let missing = dir.join("service.json");

        let statuses = agent_statuses(&conn, &missing).unwrap();

        assert_eq!(statuses.len(), 1);
        let error = statuses[0].error.as_deref().unwrap();
        assert!(
            error.contains("start OpenCode"),
            "the error must name the fix: {error}"
        );
    }

    #[test]
    fn before_task_delete_interrupts_the_mapped_run() {
        let conn = seeded_db("dispatch-before-task-delete");
        let workdir = real_dir("dispatch-before-task-delete-dir");
        let task_id = task_in_project_with(&conn, &workdir);
        write_mapping(&conn, task_id, "ses_run", &workdir).unwrap();
        let stub = Stub::start(vec![status_response(200, INTERRUPTED)]);
        let temp = TempRegistration::new(
            "dispatch-before-task-delete",
            &registration_json(&stub.url, "pw"),
        );

        before_task_delete(&conn, &temp.path, task_id);

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/api/session/ses_run/interrupt");
        // The delete itself still cascades the mapping away.
        crate::tasks::delete_task(&conn, task_id).unwrap();
        assert!(read_mapping(&conn, task_id).unwrap().is_none());
        stub.stop();
    }

    #[test]
    fn before_project_delete_interrupts_every_mapped_run_of_the_project() {
        let conn = seeded_db("dispatch-before-project-delete");
        let workdir = real_dir("dispatch-before-project-delete-dir");
        let project = crate::projects::add_project(&conn, "Garden").unwrap();
        let first =
            crate::tasks::add_task(&conn, project.id, "todo", "First", "First desc").unwrap().id;
        let second =
            crate::tasks::add_task(&conn, project.id, "todo", "Second", "Second desc").unwrap().id;
        let other = crate::projects::add_project(&conn, "Depot").unwrap();
        let outsider =
            crate::tasks::add_task(&conn, other.id, "todo", "Outsider", "Outsider desc").unwrap().id;
        write_mapping(&conn, first, "ses_a", &workdir).unwrap();
        write_mapping(&conn, second, "ses_b", &workdir).unwrap();
        write_mapping(&conn, outsider, "ses_c", &workdir).unwrap();
        let stub = Stub::start(vec![
            status_response(200, INTERRUPTED),
            status_response(200, INTERRUPTED),
        ]);
        let temp = TempRegistration::new(
            "dispatch-before-project-delete",
            &registration_json(&stub.url, "pw"),
        );

        before_project_delete(&conn, &temp.path, project.id);

        // Only the project's two runs are interrupted; the other project's
        // session is untouched.
        let requests = stub.requests();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"/api/session/ses_a/interrupt"));
        assert!(paths.contains(&"/api/session/ses_b/interrupt"));
        assert!(!paths.contains(&"/api/session/ses_c/interrupt"));
        stub.stop();
    }

    #[test]
    fn a_failed_interrupt_never_blocks_the_delete() {
        let conn = seeded_db("dispatch-interrupt-fails");
        let workdir = real_dir("dispatch-interrupt-fails-dir");
        let task_id = task_in_project_with(&conn, &workdir);
        write_mapping(&conn, task_id, "ses_run", &workdir).unwrap();
        // The service is away: the interrupt fails, the hook reports and
        // returns; the delete proceeds.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let temp = TempRegistration::new(
            "dispatch-interrupt-fails",
            &format!(
                r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
            ),
        );

        before_task_delete(&conn, &temp.path, task_id);

        crate::tasks::delete_task(&conn, task_id).unwrap();
        assert!(read_mapping(&conn, task_id).unwrap().is_none());
    }
}