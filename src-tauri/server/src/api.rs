//! The client RPC API: one JSON operation per application command.
//!
//! Every operation is `POST /api/{operation}` with a JSON argument object and
//! answers with the command's DTO unchanged; a failure is HTTP 400 with the
//! domain error string inside `{"error": ...}`, so the client proxy can keep
//! the exact messages the commands produced (design D4, planner-server spec).
//! Mutating operations run inside [`revision::with_mutation`], which advances
//! the change revision in the same transaction (design D6); settings and the
//! agent mappings are writes but never planner changes, so they leave the
//! revision alone.

use justplan_core::agent_mappings;
use justplan_core::{
    attachments, projects, revision, settings, task_messages, tasks,
};
use justplan_protocol::{ApiErrorDto, DatabaseInfoDto, TaskMessageHistoryDto};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::database::Database;
use crate::state::{Mode, ServerState};

/// Answers a request the router could not even read; used for oversized or
/// truncated bodies so the client sees the same error shape as a domain
/// failure.
pub fn rejection(status: u16, message: &str) -> (u16, Vec<u8>) {
    error(status, message)
}

/// Runs one operation against the shared database and returns the HTTP status
/// and the JSON body.
pub fn handle(state: &ServerState, operation: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let args = match parse_args(body) {
        Ok(args) => args,
        Err(message) => return error(400, &message),
    };
    match call(state, operation, &args) {
        Ok(value) => (200, serde_json::to_vec(&value).unwrap_or_default()),
        Err(message) => error(400, &message),
    }
}

fn call(state: &ServerState, operation: &str, args: &Map<String, Value>) -> Result<Value, String> {
    let db = &state.db;
    match operation {
        "shutdown" => {
            // Only the portable process may end itself; the service manager
            // owns the service lifetime (planner-server spec).
            if state.mode == Mode::Service {
                return Err(
                    "the server cannot be shut down while running as a service".to_string()
                );
            }
            state.shutdown.request();
            Ok(Value::Null)
        }
        "project_list" => db.with(|conn| json(projects::list_projects(conn)?)),
        "project_add" => {
            let name = arg_str(args, "name")?;
            mutate(db, |conn| json(projects::add_project(conn, &name)?))
        }
        "project_update" => {
            let id = arg_id(args, "id")?;
            let name = arg_str(args, "name")?;
            let color_index = arg_id(args, "color_index")?;
            let icon_image = arg_opt_str(args, "icon_image")?;
            let workdir = arg_opt_str(args, "workdir")?;
            mutate(db, |conn| {
                json(projects::update_project(
                    conn,
                    id,
                    &name,
                    color_index,
                    icon_image.as_deref(),
                    workdir.as_deref(),
                )?)
            })
        }
        "project_delete" => {
            let id = arg_id(args, "id")?;
            // The client interrupts its OpenCode runs before it calls this;
            // the server only owns the cascade (design D12).
            mutate(db, |conn| json(projects::delete_project(conn, id)?))
        }
        "project_move" => {
            let project_id = arg_id(args, "project_id")?;
            let target_index = arg_id(args, "target_index")?;
            mutate(db, |conn| {
                json(projects::move_project(conn, project_id, target_index)?)
            })
        }
        "task_add" => {
            let project_id = arg_id(args, "project_id")?;
            let status = arg_str(args, "status")?;
            let title = arg_str(args, "title")?;
            let description = arg_str(args, "description")?;
            // The optional image batch rides along with the creation: the
            // task and its images commit as one operation. Absent means
            // none, so today's callers keep working.
            let images = arg_str_array(args, "images")?;
            mutate(db, |conn| {
                json(tasks::add_task(
                    conn,
                    project_id,
                    &status,
                    &title,
                    &description,
                    &images,
                )?)
            })
        }
        "task_update" => {
            let id = arg_id(args, "id")?;
            let title = arg_str(args, "title")?;
            let description = arg_str(args, "description")?;
            mutate(db, |conn| {
                json(tasks::update_task(conn, id, &title, &description)?)
            })
        }
        "task_delete" => {
            let id = arg_id(args, "id")?;
            mutate(db, |conn| json(tasks::delete_task(conn, id)?))
        }
        "task_move" => {
            let task_id = arg_id(args, "task_id")?;
            let target_status = arg_str(args, "target_status")?;
            let target_index = arg_id(args, "target_index")?;
            mutate(db, |conn| {
                json(tasks::move_task(
                    conn,
                    task_id,
                    &target_status,
                    target_index,
                )?)
            })
        }
        // The task attachments: a listing carries metadata only, the bytes
        // travel solely through the on-demand read, and the mutating pair
        // runs inside `mutate()` so the revision advances with them.
        "task_attachment_list" => {
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(attachments::list_for_task(conn, task_id)?))
        }
        "task_attachment_get" => {
            let task_id = arg_id(args, "task_id")?;
            let attachment_id = arg_id(args, "attachment_id")?;
            db.with(|conn| json(attachments::get(conn, task_id, attachment_id)?))
        }
        "task_attachment_add" => {
            let task_id = arg_id(args, "task_id")?;
            let images = arg_str_array(args, "images")?;
            mutate(db, |conn| json(attachments::add_many(conn, task_id, &images)?))
        }
        "task_attachment_delete" => {
            let task_id = arg_id(args, "task_id")?;
            let attachment_id = arg_id(args, "attachment_id")?;
            mutate(db, |conn| json(attachments::delete(conn, task_id, attachment_id)?))
        }
        "board_get" => {
            let project_id = arg_id(args, "project_id")?;
            db.with(|conn| json(tasks::get_board(conn, project_id)?))
        }
        "status_list" => db.with(|conn| json(tasks::list_statuses(conn)?)),
        "status_create" => {
            let key = arg_str(args, "key")?;
            let position = arg_id(args, "position")?;
            let label_key = arg_str(args, "label_key")?;
            mutate(db, |conn| {
                json(tasks::add_status(conn, &key, position, &label_key)?)
            })
        }
        "setting_get" => {
            let key = arg_str(args, "key")?;
            db.with(|conn| json(settings::get_setting(conn, &key)?))
        }
        "setting_set" => {
            let key = arg_str(args, "key")?;
            let value = arg_str(args, "value")?;
            db.with(|conn| json(settings::set_setting(conn, &key, &value)?))
        }
        "database_info" => {
            let directory = db
                .path()
                .parent()
                .ok_or_else(|| "the database path has no parent directory".to_string())?;
            Ok(json(DatabaseInfoDto {
                directory: directory.display().to_string(),
                path: db.path().display().to_string(),
            })?)
        }
        "revision" => db.with(|conn| json(revision::current(conn)?)),
        "agent_mapping_get" => {
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(agent_mappings::get(conn, task_id)?))
        }
        "agent_mapping_set" => {
            let task_id = arg_id(args, "task_id")?;
            let session_id = arg_str(args, "session_id")?;
            let directory = arg_str(args, "directory")?;
            let dispatch_status = arg_opt_str(args, "dispatch_status")?;
            db.with(|conn| {
                json(agent_mappings::set(
                    conn,
                    task_id,
                    &session_id,
                    &directory,
                    dispatch_status.as_deref(),
                )?)
            })
        }
        "agent_mapping_list" => db.with(|conn| json(agent_mappings::list(conn)?)),
        "agent_dispatch_target" => {
            // The dispatch working directory, resolved task→project→workdir
            // on the server (design D15): a read, so the revision stays
            // alone; no directory is `null`, an unknown task is the
            // task-not-found error, and the client validates the answer.
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(tasks::dispatch_target(conn, task_id)?))
        }
        "task_status_get" => {
            // The stored status key of a task: the dispatch gate resolves it
            // through the server (design D4). A read, so the revision stays
            // alone; an unknown task is the task-not-found error.
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(tasks::task_status(conn, task_id)?))
        }
        "agent_follow_context" => {
            // The narrow context automatic continuation reads for one task:
            // task fields, project name and pending-ask state. A read, so the
            // revision stays alone; an unknown task is the task-not-found
            // error.
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(tasks::follow_context(conn, task_id)?))
        }
        // The task chat thread: a listing and the backfill's reconcile.
        // Chat rows are not planner changes — like the agent mappings they
        // leave the revision alone; the frontend learns of new messages
        // through the thread fetch and the agent events, not the poll.
        "task_message_list" => {
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(task_messages::list(conn, task_id)?))
        }
        "task_message_backfill" => {
            let task_id = arg_id(args, "task_id")?;
            let session_id = arg_str(args, "session_id")?;
            let messages = arg_history(args, "messages")?;
            db.with(|conn| {
                json(task_messages::backfill(conn, task_id, &session_id, &messages)?)
            })
        }
        "task_message_append" => {
            let task_id = arg_id(args, "task_id")?;
            let session_id = arg_opt_str(args, "session_id")?;
            let role = arg_str(args, "role")?;
            let kind = arg_opt_str(args, "kind")?;
            let text = arg_str(args, "text")?;
            let oc_message_id = arg_opt_str(args, "oc_message_id")?;
            db.with(|conn| {
                json(task_messages::append(
                    conn,
                    task_id,
                    session_id.as_deref(),
                    &role,
                    kind.as_deref(),
                    &text,
                    oc_message_id.as_deref(),
                )?)
            })
        }
        // The ask lifecycle's server side: the client's answer command marks
        // the question answered only after delivery, so the marking is its
        // own op — answered once, a repeat reports false. Like the other
        // thread rows it leaves the revision alone; the client re-resolves
        // the agent statuses itself after a successful answer.
        "task_message_mark_answered" => {
            let id = arg_str(args, "id")?;
            db.with(|conn| json(task_messages::mark_answered(conn, &id)?))
        }
        // Task-scoped resolution: a delivered reply closes every pending ask
        // question of the task in one atomic statement. Like the other
        // thread rows it leaves the revision alone.
        "task_message_resolve_asks" => {
            let task_id = arg_id(args, "task_id")?;
            db.with(|conn| json(task_messages::resolve_pending_asks(conn, task_id)?))
        }
        // The ask lifecycle's reads: one row by id (the answer command
        // resolves the question's task before sending) and the pending set
        // (the execution-status derivation). Both reads leave the revision
        // alone.
        "task_message_get" => {
            let id = arg_str(args, "id")?;
            db.with(|conn| json(task_messages::get(conn, &id)?))
        }
        "task_message_pending_ask_tasks" => {
            db.with(|conn| json(task_messages::pending_ask_task_ids(conn)?))
        }
        other => Err(format!("unknown operation {other}")),
    }
}

/// Runs a mutating operation and its revision bump in one transaction.
fn mutate<T>(
    db: &Database,
    work: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    db.with(|conn| revision::with_mutation(conn, work))
}

fn json<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn error(status: u16, message: &str) -> (u16, Vec<u8>) {
    let body = ApiErrorDto {
        error: message.to_string(),
    };
    (status, serde_json::to_vec(&body).unwrap_or_default())
}

fn parse_args(body: &[u8]) -> Result<Map<String, Value>, String> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(args)) => Ok(args),
        Ok(_) => Err("arguments must be a JSON object".to_string()),
        Err(error) => Err(format!("could not parse the arguments: {error}")),
    }
}

fn arg_str(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("argument {key} must be a string"))
}

fn arg_opt_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("argument {key} must be a string or null")),
    }
}

fn arg_id(args: &Map<String, Value>, key: &str) -> Result<i64, String> {
    args.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("argument {key} must be an integer"))
}

/// A string array argument; absent or null reads as an empty array, so the
/// image batches stay optional for their operations.
fn arg_str_array(args: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(
                    item.as_str()
                        .ok_or_else(|| format!("argument {key} must be an array of strings"))?
                        .to_string(),
                );
            }
            Ok(values)
        }
        Some(_) => Err(format!("argument {key} must be an array of strings")),
    }
}

/// The backfill's message batch: an array of history objects, each with the
/// message id, the role, the text and the creation time. Absent reads as an
/// empty batch, so a session without messages reconciles to nothing.
fn arg_history(args: &Map<String, Value>, key: &str) -> Result<Vec<TaskMessageHistoryDto>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(serde_json::from_value(item.clone()).map_err(|error| {
                    format!("argument {key} must be an array of history messages: {error}")
                })?);
            }
            Ok(values)
        }
        Some(_) => Err(format!("argument {key} must be an array of history messages")),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::db::{self, temp_dir};
    use crate::handler::{self, PlannerHandler};
    use crate::listener::ServerHandle;
    use justplan_core::{projects, tasks};
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::Arc;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn serve(tag: &str) -> (ServerHandle, Arc<ServerState>) {
        serve_mode(tag, Mode::Portable)
    }

    fn serve_mode(tag: &str, mode: Mode) -> (ServerHandle, Arc<ServerState>) {
        let root = temp_dir(tag);
        let db = Arc::new(Database::open_at(&root.join("data").join(db::DB_FILE_NAME)).unwrap());
        let state = Arc::new(ServerState::new(Arc::clone(&db), mode));
        let handle = crate::listener::start(
            &handler::server_config(0),
            PlannerHandler::shared(db),
            TOKEN.to_string(),
            Arc::clone(&state),
        )
        .expect("the ephemeral bind must succeed");
        (handle, state)
    }

    /// One API call over a real socket; returns the status line and the body
    /// as JSON.
    fn post(addr: SocketAddr, operation: &str, body: Value) -> (String, Value) {
        post_raw(
            addr,
            operation,
            &serde_json::to_string(&body).unwrap(),
            Some(TOKEN),
        )
    }

    fn post_raw(
        addr: SocketAddr,
        operation: &str,
        body: &str,
        token: Option<&str>,
    ) -> (String, Value) {
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let raw = format!(
            "POST /api/{operation} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, payload) = response.split_once("\r\n\r\n").unwrap();
        let status = head.lines().next().unwrap().to_string();
        let body = if payload.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(payload).unwrap_or(Value::Null)
        };
        (status, body)
    }

    #[test]
    fn every_operation_round_trips_through_the_api() {
        let (handle, state) = serve("api-round-trip");
        let addr = handle.addr();
        let revision_start = state.db.with(revision::current).unwrap();

        // Projects.
        let (status, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {project}");
        let project_id = project["id"].as_i64().unwrap();
        assert_eq!(project["label"], json!("GA"));

        let (status, projects) = post(addr, "project_list", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {projects}");
        assert_eq!(projects.as_array().unwrap().len(), 1);

        let (status, updated) = post(
            addr,
            "project_update",
            json!({ "id": project_id, "name": "Yard", "color_index": 2 }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {updated}");
        assert_eq!(updated["name"], json!("Yard"));
        assert_eq!(updated["colorIndex"], json!(2));

        // The rail reorder: a second project joins, then moves to the front;
        // the listing answers in the stored order and the move advances the
        // revision like every planner mutation.
        let (status, second) = post(addr, "project_add", json!({ "name": "Depot" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {second}");
        let second_id = second["id"].as_i64().unwrap();
        let (status, moved_project) = post(
            addr,
            "project_move",
            json!({ "project_id": second_id, "target_index": 0 }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {moved_project}");
        assert_eq!(moved_project["id"], json!(second_id));
        let (status, listed) = post(addr, "project_list", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        let order: Vec<i64> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(order, vec![second_id, project_id]);

        // Tasks and the board.
        let (status, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {task}");
        let task_id = task["id"].as_i64().unwrap();

        let (status, board) = post(addr, "board_get", json!({ "project_id": project_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {board}");
        let columns = board["columns"].as_array().unwrap();
        assert_eq!(columns.len(), 7);
        assert_eq!(columns[2]["tasks"].as_array().unwrap().len(), 1);

        let (status, moved) = post(
            addr,
            "task_move",
            json!({ "task_id": task_id, "target_status": "backlog", "target_index": 0 }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {moved}");
        assert_eq!(moved["status"], json!("backlog"));

        let (status, updated) = post(
            addr,
            "task_update",
            json!({ "id": task_id, "title": "Water the roses", "description": "Deeply" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {updated}");
        assert_eq!(updated["title"], json!("Water the roses"));

        // Statuses.
        let (status, statuses) = post(addr, "status_list", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {statuses}");
        assert_eq!(statuses.as_array().unwrap().len(), 7);
        // The seeded set sits at the cap: free an unreferenced row first so
        // the extra status fits.
        state.db
            .with(|conn| {
                conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        let (status, created) = post(
            addr,
            "status_create",
            json!({ "key": "review", "position": 7, "label_key": "column.review" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {created}");
        assert_eq!(created["key"], json!("review"));

        // Settings and the database info.
        let (status, missing) = post(addr, "setting_get", json!({ "key": "theme" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {missing}");
        assert_eq!(missing, json!(null));
        let (status, _) = post(addr, "setting_set", json!({ "key": "theme", "value": "dark" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, stored) = post(addr, "setting_get", json!({ "key": "theme" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {stored}");
        assert_eq!(stored, json!("dark"));

        let (status, info) = post(addr, "database_info", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {info}");
        assert_eq!(info["path"], json!(state.db.path().display().to_string()));

        // The run log: each set appends a run; get and list resolve the
        // most recent one.
        let (status, _) = post(
            addr,
            "agent_mapping_set",
            json!({ "task_id": task_id, "session_id": "ses_1", "directory": "C:\\work" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, _) = post(
            addr,
            "agent_mapping_set",
            json!({
                "task_id": task_id,
                "session_id": "ses_2",
                "directory": "D:\\other",
                "dispatch_status": "verify",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, mapping) = post(addr, "agent_mapping_get", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {mapping}");
        assert_eq!(mapping["sessionId"], json!("ses_2"));
        assert_eq!(mapping["directory"], json!("D:\\other"));
        assert_eq!(mapping["projectId"], json!(project_id));
        assert_eq!(mapping["dispatchStatus"], json!("verify"));
        let (status, all) = post(addr, "agent_mapping_list", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {all}");
        assert_eq!(all.as_array().unwrap().len(), 1);
        assert_eq!(all[0]["projectId"], json!(project_id));
        assert_eq!(all[0]["dispatchStatus"], json!("verify"));

        // A set without a dispatch status stores null.
        let (status, legacy) = post(
            addr,
            "agent_mapping_set",
            json!({ "task_id": task_id, "session_id": "ses_3", "directory": "E:\\legacy" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {legacy}");
        assert_eq!(legacy["dispatchStatus"], json!(null));
        let (status, mapping) = post(addr, "agent_mapping_get", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {mapping}");
        assert_eq!(mapping["sessionId"], json!("ses_3"));
        assert_eq!(mapping["dispatchStatus"], json!(null));

        // Every planner mutation advanced the revision; the reads and the
        // mapping writes did not.
        let revision_after = state.db.with(revision::current).unwrap();
        assert_eq!(revision_after, revision_start + 8);

        // Deletes: the task takes its run records with it.
        let (status, _) = post(addr, "task_delete", json!({ "id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, gone) = post(addr, "agent_mapping_get", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {gone}");
        assert_eq!(gone, json!(null));
        let (status, _) = post(addr, "project_delete", json!({ "id": project_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(state.db.with(revision::current).unwrap(), revision_after + 2);

        handle.stop();
    }

    #[test]
    fn agent_follow_context_returns_task_project_pending_and_bumps_nothing() {
        let (handle, state) = serve("api-follow-context");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let (_, task) = post(
            addr,
            "task_add",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Water plants",
                "description": "Morning routine",
            }),
        );
        let task_id = task["id"].as_i64().unwrap();
        let (_, other_task) = post(
            addr,
            "task_add",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Mow lawn",
                "description": "Edges too",
            }),
        );
        let other_id = other_task["id"].as_i64().unwrap();
        let revision_before = state.db.with(revision::current).unwrap();

        // An existing task with no pending ask: full fields and project name.
        let (status, context) =
            post(addr, "agent_follow_context", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {context}");
        assert_eq!(context["task"]["id"], json!(task_id));
        assert_eq!(context["task"]["projectId"], json!(project_id));
        assert_eq!(context["task"]["title"], json!("Water plants"));
        assert_eq!(context["task"]["description"], json!("Morning routine"));
        assert_eq!(context["task"]["status"], json!("propose"));
        assert_eq!(context["projectName"], json!("Garden"));
        assert_eq!(context["pendingQuestion"], json!(false));

        // A genuinely pending ask flips the flag.
        let (status, _) = post(
            addr,
            "task_message_append",
            json!({
                "task_id": task_id,
                "role": "agent",
                "kind": "ask_question",
                "text": "Which roses?",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (_, context) = post(addr, "agent_follow_context", json!({ "task_id": task_id }));
        assert_eq!(context["pendingQuestion"], json!(true));

        // A stale ask (a later user prompt exists) is repaired and reported
        // as not pending.
        state
            .db
            .with(|conn| {
                conn.execute_batch(&format!(
                    "INSERT INTO task_messages
                        (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
                     VALUES ('q_stale', '{}', NULL, 'agent', 'ask_question', 'Old?', NULL, 100);
                     INSERT INTO task_messages
                        (id, task_id, session_id, role, kind, text, oc_message_id, created_at)
                     VALUES ('p_later', '{}', NULL, 'user', 'prompt', 'go', 'msg_go', 200);",
                    other_id, other_id
                ))
                .map(|_| ())
                .map_err(|e| e.to_string())
            })
            .unwrap();
        let (_, context) = post(addr, "agent_follow_context", json!({ "task_id": other_id }));
        assert_eq!(context["pendingQuestion"], json!(false));
        let (_, stale) = post(addr, "task_message_get", json!({ "id": "q_stale" }));
        assert!(stale["answeredAt"].as_i64().is_some());

        // An unknown task is the task-not-found error.
        let (status, missing) = post(addr, "agent_follow_context", json!({ "task_id": 9999 }));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {missing}");
        assert_eq!(missing["error"], json!("task 9999 not found"));

        // Every read leaves the revision alone (chat rows are not planner
        // changes either).
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);
        handle.stop();
    }

    /// A minimal PNG data URL: the 8-byte PNG signature, sniffable as
    /// image/png whatever the header claims.
    const PNG_URL: &str = "data:image/png;base64,iVBORw0KGgo=";
    /// A minimal JPEG data URL: the start-of-image marker plus one byte.
    const JPEG_URL: &str = "data:image/jpeg;base64,/9j/4A==";

    #[test]
    fn the_task_attachment_operations_round_trip() {
        let (handle, state) = serve("api-attachments");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let (_, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        let task_id = task["id"].as_i64().unwrap();
        let (_, other_task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Mow", "description": "Lawn" }),
        );
        let other_id = other_task["id"].as_i64().unwrap();
        let revision_before = state.db.with(revision::current).unwrap();

        // A successful batch advances the revision by exactly one and
        // answers with the metadata, in the order sent.
        let (status, added) = post(
            addr,
            "task_attachment_add",
            json!({ "task_id": task_id, "images": [PNG_URL, JPEG_URL] }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {added}");
        let added = added.as_array().unwrap();
        assert_eq!(added.len(), 2);
        assert_eq!(added[0]["position"], json!(0));
        assert_eq!(added[1]["position"], json!(1));
        assert_eq!(added[0]["taskId"], json!(task_id));
        assert_eq!(added[0]["mime"], json!("image/png"));
        assert_eq!(added[1]["mime"], json!("image/jpeg"));
        assert_eq!(added[0]["byteSize"], json!(8));
        // Metadata only: no content in any list shape.
        assert!(added[0].get("data").is_none());
        assert!(added[0].get("content").is_none());
        assert_eq!(
            state.db.with(revision::current).unwrap(),
            revision_before + 1
        );
        let first_id = added[0]["id"].as_i64().unwrap();
        let second_id = added[1]["id"].as_i64().unwrap();

        // The listing returns the metadata in order; reads leave the
        // revision alone.
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["id"], json!(first_id));
        assert_eq!(listed[1]["id"], json!(second_id));
        assert!(listed[0].get("data").is_none());

        // One image is read on demand, as its stored data URL.
        let (status, url) = post(
            addr,
            "task_attachment_get",
            json!({ "task_id": task_id, "attachment_id": first_id }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {url}");
        assert_eq!(url, json!(PNG_URL));
        assert_eq!(
            state.db.with(revision::current).unwrap(),
            revision_before + 1
        );

        // A cross-task read is refused: the image of one task requested
        // through another task's identifier is not found.
        let (status, body) = post(
            addr,
            "task_attachment_get",
            json!({ "task_id": other_id, "attachment_id": second_id }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(
            body["error"],
            json!(format!("attachment {second_id} not found"))
        );

        // Removal takes effect at once: the remaining image keeps its
        // content and renumbers without a gap.
        let (status, _) = post(
            addr,
            "task_attachment_delete",
            json!({ "task_id": task_id, "attachment_id": first_id }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], json!(second_id));
        assert_eq!(listed[0]["position"], json!(0));
        // The delete advanced the revision once more; the reads did not.
        assert_eq!(
            state.db.with(revision::current).unwrap(),
            revision_before + 2
        );

        // Removing the same image again is not found, and the failed
        // calls change nothing.
        let (status, body) = post(
            addr,
            "task_attachment_delete",
            json!({ "task_id": task_id, "attachment_id": first_id }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(
            body["error"],
            json!(format!("attachment {first_id} not found"))
        );
        let (status, body) = post(
            addr,
            "task_attachment_add",
            json!({ "task_id": 9999, "images": [PNG_URL] }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("task 9999 not found"));
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": task_id }));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(
            state.db.with(revision::current).unwrap(),
            revision_before + 2
        );

        handle.stop();
    }

    #[test]
    fn a_rejected_batch_stores_nothing_and_leaves_the_revision_alone() {
        let (handle, state) = serve("api-attachments-atomic");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let (_, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        let task_id = task["id"].as_i64().unwrap();
        let revision_before = state.db.with(revision::current).unwrap();

        // The fourth of five images is not a supported format: the call is
        // rejected and the task's image set is exactly what it was before.
        let (status, body) = post(
            addr,
            "task_attachment_add",
            json!({
                "task_id": task_id,
                // "R0lGODlh" decodes to the GIF signature — valid base64,
                // content the attachment rules do not accept.
                "images": [PNG_URL, PNG_URL, PNG_URL, "data:image/gif;base64,R0lGODlh", PNG_URL],
            }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("image 4 is not a supported image"));
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": task_id }));
        assert_eq!(listed.as_array().unwrap().len(), 0);
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);

        handle.stop();
    }

    #[test]
    fn task_add_carries_an_optional_image_batch() {
        let (handle, _state) = serve("api-task-add-images");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();

        // With images: the task and its images become retrievable
        // together, in the order they were sent.
        let (status, task) = post(
            addr,
            "task_add",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Water",
                "description": "Can",
                "images": [PNG_URL, JPEG_URL],
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {task}");
        let task_id = task["id"].as_i64().unwrap();
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["position"], json!(0));
        assert_eq!(listed[0]["mime"], json!("image/png"));
        assert_eq!(listed[1]["position"], json!(1));
        assert_eq!(listed[1]["mime"], json!("image/jpeg"));

        // Without the argument: behaves exactly as before — no images.
        let (status, plain) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Mow", "description": "Lawn" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {plain}");
        let plain_id = plain["id"].as_i64().unwrap();
        let (status, listed) =
            post(addr, "task_attachment_list", json!({ "task_id": plain_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        assert_eq!(listed.as_array().unwrap().len(), 0);

        // A rejected image prevents the creation: the error names the
        // element and the board is unchanged.
        let (status, body) = post(
            addr,
            "task_add",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Ghost",
                "description": "Never",
                "images": [PNG_URL, "data:image/png;base64,@@@@"],
            }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("image 2 is not valid base64"));
        let (status, board) = post(addr, "board_get", json!({ "project_id": project_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {board}");
        let on_board: usize = board["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|column| column["tasks"].as_array().unwrap().len())
            .sum();
        assert_eq!(on_board, 2);

        handle.stop();
    }

    #[test]
    fn the_dispatch_target_resolves_through_the_api() {
        let (handle, state) = serve("api-dispatch-target");
        let addr = handle.addr();

        // A project with a working directory and one task in it.
        let (status, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {project}");
        let project_id = project["id"].as_i64().unwrap();
        let (status, _) = post(
            addr,
            "project_update",
            json!({
                "id": project_id,
                "name": "Garden",
                "color_index": 0,
                "workdir": "C:\\Projects\\Garden",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {task}");
        let task_id = task["id"].as_i64().unwrap();

        // A project without a working directory and its task.
        let (status, bare) = post(addr, "project_add", json!({ "name": "Depot" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {bare}");
        let bare_id = bare["id"].as_i64().unwrap();
        let (status, bare_task) = post(
            addr,
            "task_add",
            json!({ "project_id": bare_id, "status": "propose", "title": "Stock", "description": "Shelves" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {bare_task}");
        let bare_task_id = bare_task["id"].as_i64().unwrap();
        let revision = state.db.with(revision::current).unwrap();

        // The dispatch target is the project's working directory.
        let (status, target) =
            post(addr, "agent_dispatch_target", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {target}");
        assert_eq!(target, json!("C:\\Projects\\Garden"));

        // The project without a working directory answers with no directory.
        let (status, target) = post(
            addr,
            "agent_dispatch_target",
            json!({ "task_id": bare_task_id }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {target}");
        assert_eq!(target, json!(null));

        // An unknown task fails with the task-not-found error.
        let (status, body) =
            post(addr, "agent_dispatch_target", json!({ "task_id": 9999 }));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("task 9999 not found"));

        // The resolution is a read: the revision stays where the setup left it.
        assert_eq!(state.db.with(revision::current).unwrap(), revision);

        handle.stop();
    }

    #[test]
    fn the_thread_operations_reconcile_history_idempotently() {
        let (handle, state) = serve("api-thread-messages");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let (_, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        let task_id = task["id"].as_i64().unwrap();
        let revision_before = state.db.with(revision::current).unwrap();

        // The backfill stores the batch...
        let messages = json!([
            { "id": "msg_1", "role": "user", "text": "go", "createdAt": 100 },
            { "id": "msg_2", "role": "agent", "text": "done", "createdAt": 200 },
        ]);
        let (status, _) = post(
            addr,
            "task_message_backfill",
            json!({ "task_id": task_id, "session_id": "ses_1", "messages": messages }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        // ...and repeating it changes nothing: the message ids are the
        // idempotency key.
        let (status, _) = post(
            addr,
            "task_message_backfill",
            json!({ "task_id": task_id, "session_id": "ses_1", "messages": messages }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");

        let (status, listed) =
            post(addr, "task_message_list", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["id"], json!("msg_1"));
        assert_eq!(listed[0]["kind"], json!("prompt"));
        assert_eq!(listed[0]["sessionId"], json!("ses_1"));
        assert_eq!(listed[0]["createdAt"], json!(100));
        assert_eq!(listed[1]["id"], json!("msg_2"));
        assert_eq!(listed[1]["kind"], json!("reply"));
        assert_eq!(listed[1]["createdAt"], json!(200));

        // The rows are chat, not planner changes: the revision stays where
        // the setup left it.
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);

        // A role outside the thread's vocabulary is refused with the
        // domain message.
        let (status, body) = post(
            addr,
            "task_message_backfill",
            json!({
                "task_id": task_id,
                "session_id": "ses_1",
                "messages": [{ "id": "msg_3", "role": "system", "text": "noise", "createdAt": 300 }],
            }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("unsupported backfill role system"));

        // The append side: a message enters under its message id, and a
        // repeat of the same id stores nothing new.
        let (status, appended) = post(
            addr,
            "task_message_append",
            json!({
                "task_id": task_id,
                "session_id": "ses_2",
                "role": "user",
                "kind": "prompt",
                "text": "follow-up",
                "oc_message_id": "msg_follow",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {appended}");
        assert_eq!(appended["id"], json!("msg_follow"));
        let (status, again) = post(
            addr,
            "task_message_append",
            json!({
                "task_id": task_id,
                "session_id": "ses_2",
                "role": "user",
                "kind": "prompt",
                "text": "follow-up",
                "oc_message_id": "msg_follow",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {again}");
        let (status, listed) =
            post(addr, "task_message_list", json!({ "task_id": task_id }));
        assert_eq!(listed.as_array().unwrap().len(), 3);
        // The append is chat too: the revision never moved.
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);

        handle.stop();
    }

    #[test]
    fn the_answer_marking_answers_a_pending_question_once() {
        let (handle, state) = serve("api-thread-mark-answered");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let (_, task) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "Can" }),
        );
        let task_id = task["id"].as_i64().unwrap();
        let revision_before = state.db.with(revision::current).unwrap();

        let (status, question) = post(
            addr,
            "task_message_append",
            json!({
                "task_id": task_id,
                "role": "agent",
                "kind": "ask_question",
                "text": "Which roses?",
            }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {question}");
        let question_id = question["id"].as_str().unwrap().to_string();
        assert_eq!(question["answeredAt"], json!(null));

        // The first marking answers it; the row carries the timestamp.
        let (status, marked) = post(
            addr,
            "task_message_mark_answered",
            json!({ "id": question_id }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {marked}");
        assert_eq!(marked, json!(true));
        let (status, listed) =
            post(addr, "task_message_list", json!({ "task_id": task_id }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {listed}");
        assert_eq!(listed[0]["answeredAt"].as_i64().unwrap() > 0, true);
        // A repeat finds the row no longer pending.
        let (status, marked) = post(
            addr,
            "task_message_mark_answered",
            json!({ "id": question_id }),
        );
        assert_eq!(marked, json!(false));
        // Unknown ids and other kinds never match.
        let (status, marked) = post(
            addr,
            "task_message_mark_answered",
            json!({ "id": "nope" }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {marked}");
        assert_eq!(marked, json!(false));
        let prompt = state.db
            .with(|conn| {
                justplan_core::task_messages::append(
                    conn,
                    task_id,
                    None,
                    "user",
                    Some("prompt"),
                    "go",
                    None,
                )
            })
            .unwrap();
        let (status, marked) = post(
            addr,
            "task_message_mark_answered",
            json!({ "id": prompt.id }),
        );
        assert_eq!(marked, json!(false));
        // The marking is thread state, not a planner change.
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);

        handle.stop();
    }

    #[test]
    fn resolving_asks_is_task_scoped_and_reads_repair_stale_questions() {
        let (handle, state) = serve("api-resolve-asks");
        let addr = handle.addr();
        let (_, project) = post(addr, "project_add", json!({ "name": "Garden" }));
        let project_id = project["id"].as_i64().unwrap();
        let add_task = |title: &str| {
            let (status, task) = post(
                addr,
                "task_add",
                json!({ "project_id": project_id, "status": "propose", "title": title, "description": "D" }),
            );
            assert!(status.starts_with("HTTP/1.1 200"), "{status}: {task}");
            task["id"].as_i64().unwrap()
        };
        let task_a = add_task("A");
        let task_b = add_task("B");
        let task_c = add_task("C");
        let task_d = add_task("D");
        let revision_before = state.db.with(revision::current).unwrap();
        let append = |task_id: i64, role: &str, kind: &str, text: &str| {
            let (status, row) = post(
                addr,
                "task_message_append",
                json!({ "task_id": task_id, "role": role, "kind": kind, "text": text }),
            );
            assert!(status.starts_with("HTTP/1.1 200"), "{status}: {row}");
            row["id"].as_str().unwrap().to_string()
        };

        let _ = append(task_a, "agent", "ask_question", "First?");
        let second_a = append(task_a, "agent", "ask_question", "Second?");
        let _ = append(task_b, "agent", "ask_question", "Other?");
        // Resolve all pending asks of task A in one call; a repeat finds none.
        let (status, resolved) = post(
            addr,
            "task_message_resolve_asks",
            json!({ "task_id": task_a }),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {resolved}");
        assert_eq!(resolved, json!(2));
        let (_, resolved) = post(
            addr,
            "task_message_resolve_asks",
            json!({ "task_id": task_a }),
        );
        assert_eq!(resolved, json!(0));
        let (_, listed) = post(addr, "task_message_list", json!({ "task_id": task_a }));
        assert!(listed
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["answeredAt"].as_i64().is_some()));
        assert_eq!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == json!(second_a))
                .unwrap()["answeredAt"]
                .as_i64()
                .unwrap()
                > 0,
            true
        );
        // Task B is untouched: still pending and still markable one row at a
        // time through the unchanged single-id operation.
        let (_, pending) = post(addr, "task_message_pending_ask_tasks", json!({}));
        assert_eq!(pending, json!([task_b]));
        let (_, listed) = post(addr, "task_message_list", json!({ "task_id": task_b }));
        let other_id = listed[0]["id"].as_str().unwrap().to_string();
        assert_eq!(listed[0]["answeredAt"], json!(null));
        let (_, marked) = post(
            addr,
            "task_message_mark_answered",
            json!({ "id": other_id }),
        );
        assert_eq!(marked, json!(true));

        // Thread reads repair a stale ask followed by a delivered prompt and
        // keep a genuinely latest question pending.
        let stale_c = append(task_c, "agent", "ask_question", "Stale?");
        let _ = append(task_c, "user", "prompt", "follow-up");
        let latest_c = append(task_c, "agent", "ask_question", "Latest?");
        let (_, listed) = post(addr, "task_message_list", json!({ "task_id": task_c }));
        let stale_row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(stale_c))
            .unwrap();
        assert!(stale_row["answeredAt"].as_i64().unwrap() > 0);
        let latest_row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(latest_c))
            .unwrap();
        assert_eq!(latest_row["answeredAt"], json!(null));

        // Pending derivation repairs without the thread ever being opened.
        let stale_d = append(task_d, "agent", "ask_question", "Stale?");
        let _ = append(task_d, "user", "prompt", "follow-up");
        let (_, pending) = post(addr, "task_message_pending_ask_tasks", json!({}));
        assert_eq!(pending, json!([task_c]));
        let (_, listed) = post(addr, "task_message_list", json!({ "task_id": task_d }));
        let stale_row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(stale_d))
            .unwrap();
        assert!(stale_row["answeredAt"].as_i64().unwrap() > 0);
        // Resolution and repair are thread state, not planner changes.
        assert_eq!(state.db.with(revision::current).unwrap(), revision_before);

        handle.stop();
    }

    #[test]
    fn business_failures_keep_the_command_message() {
        let (handle, state) = serve("api-error-parity");
        let addr = handle.addr();
        let (status, body) = post(addr, "project_add", json!({ "name": "Garden" }));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {body}");
        let project_id = body["id"].as_i64().unwrap();

        let (status, body) = post(
            addr,
            "task_add",
            json!({ "project_id": project_id, "status": "propose", "title": "  ", "description": "D" }),
        );
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");

        // The exact string the domain operation returns: the API adds no
        // wording of its own.
        let expected = state
            .db
            .with(|conn| tasks::add_task(conn, project_id, "propose", "  ", "D", &[]))
            .unwrap_err();
        assert_eq!(body["error"], json!(expected));

        let (status, body) = post(addr, "project_add", json!({ "name": "A" }));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        let expected = state.db.with(|conn| projects::add_project(conn, "A")).unwrap_err();
        assert_eq!(body["error"], json!(expected));

        // An unknown operation is its own 400, not a panic or a silent OK.
        let (status, body) = post(addr, "no_such_operation", json!({}));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("unknown operation no_such_operation"));

        handle.stop();
    }

    #[test]
    fn api_calls_require_the_token_and_post() {
        let (handle, _state) = serve("api-auth-method");
        let addr = handle.addr();
        let (status, body) = post_raw(addr, "project_list", "{}", None);
        assert!(status.starts_with("HTTP/1.1 401"), "{status}: {body}");

        let mut stream = TcpStream::connect(addr).unwrap();
        let raw = format!(
            "GET /api/project_list HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        );
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let head = response.lines().next().unwrap();
        assert!(head.starts_with("HTTP/1.1 405"), "{response}");
        assert!(response.contains("Allow: POST"), "{response}");

        handle.stop();
    }

    #[test]
    fn an_oversized_or_malformed_body_is_rejected_with_an_error_body() {
        let (handle, _state) = serve("api-bodies");
        let addr = handle.addr();

        let (status, body) = post_raw(addr, "project_list", "[]", Some(TOKEN));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("arguments must be a JSON object"));

        let (status, body) = post_raw(addr, "project_add", "{", Some(TOKEN));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("could not parse"),
            "{body}"
        );

        let (status, body) = post_raw(addr, "project_add", "{}", Some(TOKEN));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(body["error"], json!("argument name must be a string"));

        handle.stop();
    }

    #[test]
    fn shutdown_is_authenticated_and_refused_in_service_mode() {
        let (handle, state) = serve("api-shutdown");
        let addr = handle.addr();

        // No token: rejected before the operation runs.
        let (status, _) = post_raw(addr, "shutdown", "", None);
        assert!(status.starts_with("HTTP/1.1 401"), "{status}");
        assert!(!state.shutdown.is_requested());

        // Service mode: refused, and the server keeps serving.
        let (service, service_state) = serve_mode("api-shutdown-service", Mode::Service);
        let (status, body) = post(service.addr(), "shutdown", json!({}));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}: {body}");
        assert_eq!(
            body["error"],
            json!("the server cannot be shut down while running as a service")
        );
        assert!(!service_state.shutdown.is_requested());
        let (status, _) = post(service.addr(), "project_list", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");

        // Portable with the token: the latch is set so the process loop can
        // drain and exit.
        let (status, body) = post(addr, "shutdown", json!({}));
        assert!(status.starts_with("HTTP/1.1 200"), "{status}: {body}");
        assert!(state.shutdown.is_requested());

        handle.stop();
        service.stop();
    }
}
