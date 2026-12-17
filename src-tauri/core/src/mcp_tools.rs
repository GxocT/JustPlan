//! JustPlan tool catalog and pure dispatch.
//!
//! Sits between the generic `mcp/` module and the domain layer: it owns the
//! tool catalog, extracts and validates arguments by hand, calls the
//! same `projects::*` / `tasks::*` functions the UI uses, and reports every
//! mutation as a [`Change`] the adapter turns into a change event.
//! It never sees the socket or Tauri, and `dispatch` is a pure function over
//! the live `&Connection`, so a database switch is invisible here.

use std::path::Path;

use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::dto::{ProjectDto, StatusDto, TaskDto};
use crate::mcp::ToolDefinition;
use crate::{projects, task_messages, tasks};

/// What a successful mutation changed; the wire kinds are the change-event
/// payload values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Project,
    Task,
    TaskMove,
    TaskMessage,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Project => "project",
            ChangeKind::Task => "task",
            ChangeKind::TaskMove => "task-move",
            ChangeKind::TaskMessage => "task-message",
        }
    }
}

/// The mutation a successful tool call reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub project_id: i64,
}

/// A best-effort hook run before a delete cascades the task-to-session
/// mappings away. Interrupting an active agent run needs the client's
/// OpenCode registration, which this crate does not own, so the host supplies
/// the behavior; a host with no external sessions uses [`NoDeleteHook`].
pub trait DeleteHook {
    fn before_project_delete(&self, conn: &Connection, project_id: i64);
    fn before_task_delete(&self, conn: &Connection, task_id: i64);
}

/// The no-op hook: the delete proceeds without touching any external session.
pub struct NoDeleteHook;

impl DeleteHook for NoDeleteHook {
    fn before_project_delete(&self, _conn: &Connection, _project_id: i64) {}
    fn before_task_delete(&self, _conn: &Connection, _task_id: i64) {}
}

/// The guidance `server/discover` hands the model: what the server is, when
/// to use it, and the one ordering rule the schemas cannot express. Kept to
/// one short paragraph — every word rides along in the client's system
/// prompt, and the catalog already carries the rest.
pub const INSTRUCTIONS: &str = "JustPlan is the user's personal offline Kanban \
    planner. Use these tools whenever a request concerns their projects, board, tasks \
    or backlog, even when JustPlan is not named. Never read planner.db directly; \
    every read and write goes through these tools. Resolve ids with project_list or \
    task_list before mutating; ids are plain handles and the server keeps no session.";

/// The status keys as the JSON array every `status` enum takes, in the
/// order the rows were read.
fn status_keys(statuses: &[StatusDto]) -> Value {
    statuses
        .iter()
        .map(|status| Value::String(status.key.clone()))
        .collect()
}

/// The tool catalog, in the order `tools/list` reports it. The order is
/// stable for a given build; every `status` enum is the keys of the given
/// status rows, so the schemas follow the `statuses` table instead of
/// restating it. The argument schemas describe the snake_case inputs and
/// the output schemas the snake_case payloads `dispatch` returns.
pub fn catalog(statuses: &[StatusDto]) -> Vec<ToolDefinition> {
    let statuses = status_keys(statuses);
    let task = task_output_schema(&statuses);
    vec![
        ToolDefinition {
            name: "project_list".to_string(),
            description: "Lists all JustPlan projects with their id, name, two-letter \
                chip label, palette color index and has_image flag. Call this first to \
                resolve a project id."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
            title: Some("List JustPlan projects".to_string()),
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "projects": { "type": "array", "items": project_output_schema() },
                },
                "required": ["projects"],
                "additionalProperties": false,
            })),
            annotations: Some(read_annotations()),
        },
        ToolDefinition {
            name: "project_create".to_string(),
            description: "Creates a JustPlan project. The name needs at least two \
                characters after trimming."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The project name." }
                },
                "required": ["name"],
                "additionalProperties": false,
            }),
            title: Some("Create a JustPlan project".to_string()),
            output_schema: Some(project_output_schema()),
            annotations: Some(write_annotations(false)),
        },
        ToolDefinition {
            name: "project_update".to_string(),
            description: "Updates the name and/or palette color index of a JustPlan \
                project. Omitted fields keep their current values; the avatar is \
                unchanged."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The project id." },
                    "name": { "type": "string", "description": "The new project name." },
                    "color_index": { "type": "integer", "description": "The new palette color index." }
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            title: Some("Update a JustPlan project".to_string()),
            output_schema: Some(project_output_schema()),
            annotations: Some(write_annotations(true)),
        },
        ToolDefinition {
            name: "project_delete".to_string(),
            description: "Deletes a JustPlan project and all of its tasks. The cascade \
                cannot be undone."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The project id." }
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            title: Some("Delete a JustPlan project".to_string()),
            output_schema: Some(deleted_output_schema()),
            annotations: Some(delete_annotations()),
        },
        ToolDefinition {
            name: "project_set_avatar".to_string(),
            description: "Sets the avatar image of a JustPlan project. Provide exactly \
                one of data_url or path; an image above the 512 KiB cap is rejected and \
                the previous avatar stays in place."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The project id." },
                    "data_url": { "type": "string", "description": "A base64 raster image data URL." },
                    "path": { "type": "string", "description": "A local raster image file path." }
                },
                "required": ["id"],
                "anyOf": [{ "required": ["data_url"] }, { "required": ["path"] }],
                "additionalProperties": false,
            }),
            title: Some("Set a JustPlan project avatar".to_string()),
            output_schema: Some(avatar_output_schema()),
            annotations: Some(write_annotations(true)),
        },
        ToolDefinition {
            name: "task_list".to_string(),
            description: "Lists every task of one JustPlan project as a board carrying \
                one column per status in board order. Call this before moving or \
                deleting a task to resolve a task id."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "integer", "description": "The project id." }
                },
                "required": ["project_id"],
                "additionalProperties": false,
            }),
            title: Some("List JustPlan tasks".to_string()),
            output_schema: Some(board_output_schema(&task)),
            annotations: Some(read_annotations()),
        },
        ToolDefinition {
            name: "task_create".to_string(),
            description: "Creates a JustPlan task in a board column, appended \
                at the end of that column. The title and description must not be empty."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "integer", "description": "The target project." },
                    "status": { "type": "string", "enum": statuses },
                    "title": { "type": "string", "description": "The task title." },
                    "description": { "type": "string", "description": "The task description." }
                },
                "required": ["project_id", "status", "title", "description"],
                "additionalProperties": false,
            }),
            title: Some("Create a JustPlan task".to_string()),
            output_schema: Some(task.clone()),
            annotations: Some(write_annotations(false)),
        },
        ToolDefinition {
            name: "task_update".to_string(),
            description: "Updates the title and/or description of a JustPlan task. \
                Omitted fields keep their current values; status and position stay \
                owned by task_move."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "integer", "description": "The task id." },
                    "title": { "type": "string", "description": "The new task title." },
                    "description": { "type": "string", "description": "The new task description." }
                },
                "required": ["task_id"],
                "additionalProperties": false,
            }),
            title: Some("Update a JustPlan task".to_string()),
            output_schema: Some(task.clone()),
            annotations: Some(write_annotations(true)),
        },
        ToolDefinition {
            name: "task_move".to_string(),
            description: "Moves a JustPlan task to a column at a zero-based index, \
                renumbering the affected columns exactly like a board drag. The index is \
                clamped to the column length."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "integer", "description": "The task id." },
                    "status": { "type": "string", "enum": statuses, "description": "The target column." },
                    "index": { "type": "integer", "minimum": 0, "description": "The zero-based target index." }
                },
                "required": ["task_id", "status", "index"],
                "additionalProperties": false,
            }),
            title: Some("Move a JustPlan task".to_string()),
            output_schema: Some(task),
            annotations: Some(write_annotations(true)),
        },
        ToolDefinition {
            name: "task_delete".to_string(),
            description: "Deletes one JustPlan task.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The task id." }
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            title: Some("Delete a JustPlan task".to_string()),
            output_schema: Some(deleted_output_schema()),
            annotations: Some(delete_annotations()),
        },
        ToolDefinition {
            name: "agent_ask".to_string(),
            description: "Asks the user a question about a JustPlan task and records \
                it in the task's agent thread. The call does not wait for an answer; \
                the answer arrives as a new session message."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "integer", "description": "The task id." },
                    "question": { "type": "string", "description": "The question text." }
                },
                "required": ["task_id", "question"],
                "additionalProperties": false,
            }),
            title: Some("Ask a question about a JustPlan task".to_string()),
            output_schema: Some(question_output_schema()),
            annotations: Some(write_annotations(false)),
        },
    ]
}

/// The behavior hints of a tool that only reads the board.
fn read_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "openWorldHint": false,
    })
}

/// The behavior hints of a tool that changes the board without destroying
/// anything. `idempotent` marks the calls whose second run changes nothing.
fn write_annotations(idempotent: bool) -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": idempotent,
        "openWorldHint": false,
    })
}

/// The behavior hints of a delete. `idempotentHint` stays false on purpose:
/// the second call fails, and a client may read the hint as a safe repeat.
fn delete_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false,
    })
}

/// JSON Schema 2020-12 for the project wire shape every project tool returns:
/// the chip label and the `has_image` flag, database-aligned field names,
/// never the image data itself.
fn project_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "name": { "type": "string" },
            "label": { "type": "string" },
            "color_index": { "type": "integer" },
            "has_image": { "type": "boolean" },
        },
        "required": ["id", "name", "label", "color_index", "has_image"],
        "additionalProperties": false,
    })
}

/// JSON Schema 2020-12 for the task DTO the task tools return; `description`
/// is nullable because the column accepts an empty description.
fn task_output_schema(statuses: &Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "project_id": { "type": "integer" },
            "title": { "type": "string" },
            "description": { "type": ["string", "null"] },
            "status": { "type": "string", "enum": statuses },
            "position": { "type": "integer" },
        },
        "required": ["id", "project_id", "title", "description", "status", "position"],
        "additionalProperties": false,
    })
}

/// JSON Schema 2020-12 for the board payload: the project id plus one
/// column object per status row in table order. The status values travel
/// as data inside the columns, so the schema never restates the status
/// set and the board shape is independent of it.
fn board_output_schema(task: &Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "project_id": { "type": "integer" },
            "columns": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string" },
                        "tasks": { "type": "array", "items": task },
                    },
                    "required": ["status", "tasks"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["project_id", "columns"],
        "additionalProperties": false,
    })
}

/// JSON Schema 2020-12 for the acknowledgement a delete returns.
fn deleted_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "deleted": { "type": "boolean" },
            "id": { "type": "integer" },
        },
        "required": ["deleted", "id"],
        "additionalProperties": false,
    })
}

/// JSON Schema 2020-12 for the `project_set_avatar` acknowledgement.
fn avatar_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "has_image": { "type": "boolean" },
        },
        "required": ["id", "has_image"],
        "additionalProperties": false,
    })
}

/// JSON Schema 2020-12 for the `agent_ask` result: the id the created
/// question travels under in the task's thread.
fn question_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "question_id": { "type": "string" },
        },
        "required": ["question_id"],
        "additionalProperties": false,
    })
}

/// Runs one tool against the live connection and returns the success
/// payload plus the [`Change`] to report, if the tool mutated anything.
/// Every failure — bad argument types, missing entities, violated business
/// rules — is an `Err` message for the adapter to render as `isError`.
pub fn dispatch(
    conn: &Connection,
    tool: &str,
    arguments: &Value,
) -> Result<(Value, Option<Change>), String> {
    dispatch_with(conn, tool, arguments, &NoDeleteHook)
}

/// [`dispatch`] with a host-supplied pre-delete hook; a host that owns
/// external agent sessions passes one so a delete interrupts them first.
///
/// A mutating tool runs inside one transaction that also advances the change
/// revision, so a committed change and the polled value never disagree. The
/// two read-only tools touch nothing.
pub fn dispatch_with(
    conn: &Connection,
    tool: &str,
    arguments: &Value,
    hook: &dyn DeleteHook,
) -> Result<(Value, Option<Change>), String> {
    let args = arguments
        .as_object()
        .ok_or_else(|| "arguments must be an object".to_string())?;
    let call = |conn: &Connection| match tool {
        "project_list" => project_list(conn, args),
        "project_create" => project_create(conn, args),
        "project_update" => project_update(conn, args),
        "project_delete" => project_delete(conn, args, hook),
        "project_set_avatar" => project_set_avatar(conn, args),
        "task_list" => task_list(conn, args),
        "task_create" => task_create(conn, args),
        "task_update" => task_update(conn, args),
        "task_move" => task_move(conn, args),
        "task_delete" => task_delete(conn, args, hook),
        "agent_ask" => agent_ask(conn, args),
        other => Err(format!("unknown tool {other}")),
    };
    if is_read_only(tool) {
        call(conn)
    } else {
        crate::revision::with_mutation(conn, call)
    }
}

/// The catalog marks exactly these tools `readOnlyHint`; everything else —
/// including an unknown name, whose transaction rolls back on the error —
/// bumps the revision.
fn is_read_only(tool: &str) -> bool {
    matches!(tool, "project_list" | "task_list")
}

/// The wire shape of a project: the chip label and the `has_image` flag,
/// database-aligned field names, never the image data itself.
fn project_json(project: &ProjectDto) -> Value {
    json!({
        "id": project.id,
        "name": project.name,
        "label": project.label,
        "color_index": project.color_index,
        "has_image": project.icon_image.is_some(),
    })
}

/// The wire shape of a task: database column names verbatim, so the payload
/// keys read the same as the arguments and the status values.
fn task_json(task: &TaskDto) -> Value {
    json!({
        "id": task.id,
        "project_id": task.project_id,
        "title": task.title,
        "description": task.description,
        "status": task.status,
        "position": task.position,
    })
}

fn project_list(
    conn: &Connection,
    _args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let projects: Vec<Value> = projects::list_projects(conn)?
        .iter()
        .map(project_json)
        .collect();
    Ok((json!({ "projects": projects }), None))
}

fn project_create(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let name = arg_str(args, "name")?;
    let created = projects::add_project(conn, name)?;
    Ok((
        project_json(&created),
        Some(Change {
            kind: ChangeKind::Project,
            project_id: created.id,
        }),
    ))
}

fn project_update(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let id = arg_id(args, "id")?;
    // Existence pre-check; the current row supplies the field the call omits
    // and the avatar that `update_project` rewrites alongside it.
    let current = projects::get_project(conn, id)?;
    let name = arg_opt_str(args, "name")?;
    let color_index = match args.get("color_index") {
        Some(_) => Some(arg_id(args, "color_index")?),
        None => None,
    };
    if name.is_none() && color_index.is_none() {
        return Err("provide at least one of name or color_index".to_string());
    }
    let updated = projects::update_project(
        conn,
        id,
        name.unwrap_or(&current.name),
        color_index.unwrap_or(current.color_index),
        current.icon_image.as_deref(),
        current.workdir.as_deref(),
    )?;
    Ok((
        project_json(&updated),
        Some(Change {
            kind: ChangeKind::Project,
            project_id: updated.id,
        }),
    ))
}

fn project_delete(
    conn: &Connection,
    args: &Map<String, Value>,
    hook: &dyn DeleteHook,
) -> Result<(Value, Option<Change>), String> {
    let id = arg_id(args, "id")?;
    // Existence pre-check: the UI delete is intentionally idempotent, the
    // MCP wrapper is not.
    projects::get_project(conn, id)?;
    // Interrupt the project's active runs before the cascade takes the
    // tasks and their mappings away; best-effort, like the UI delete.
    hook.before_project_delete(conn, id);
    projects::delete_project(conn, id)?;
    Ok((
        json!({ "deleted": true, "id": id }),
        Some(Change {
            kind: ChangeKind::Project,
            project_id: id,
        }),
    ))
}

fn project_set_avatar(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let id = arg_id(args, "id")?;
    // The current row supplies name and color: `update_project` rewrites all
    // three fields together.
    let current = projects::get_project(conn, id)?;
    let data_url = match (args.get("data_url"), args.get("path")) {
        (Some(_), Some(_)) => return Err("provide exactly one of data_url or path".to_string()),
        (Some(url), None) => url
            .as_str()
            .ok_or_else(|| "argument `data_url` must be a string".to_string())?
            .to_string(),
        (None, Some(path)) => {
            let path = path
                .as_str()
                .ok_or_else(|| "argument `path` must be a string".to_string())?;
            // Read and re-encode locally; the stored-image cap is validated
            // by `update_project` below, so an oversized file leaves the row
            // untouched.
            projects::read_project_image(Path::new(path))?
        }
        (None, None) => return Err("provide one of data_url or path".to_string()),
    };
    projects::update_project(
        conn,
        id,
        &current.name,
        current.color_index,
        Some(&data_url),
        current.workdir.as_deref(),
    )?;
    Ok((
        json!({ "id": id, "has_image": true }),
        Some(Change {
            kind: ChangeKind::Project,
            project_id: id,
        }),
    ))
}

fn task_list(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let project_id = arg_id(args, "project_id")?;
    projects::get_project(conn, project_id)?;
    // The columns payload: one object per status row in table order, the
    // status traveling as data inside the column, so the board shape never
    // restates the status set. `label_key` is UI-only and stays off the wire.
    let columns: Vec<Value> = tasks::board_columns(conn, project_id)?
        .into_iter()
        .map(|(status, tasks)| {
            json!({
                "status": status,
                "tasks": tasks.iter().map(task_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok((
        json!({ "project_id": project_id, "columns": columns }),
        None,
    ))
}

fn task_create(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let project_id = arg_id(args, "project_id")?;
    let status = arg_str(args, "status")?;
    let title = arg_str(args, "title")?;
    let description = arg_str(args, "description")?;
    // MCP task creation carries no images: the agent path has no access to
    // task attachments (out of scope for this change).
    let created = tasks::add_task(conn, project_id, status, title, description, &[])?;
    Ok((
        task_json(&created),
        Some(Change {
            kind: ChangeKind::Task,
            project_id: created.project_id,
        }),
    ))
}

fn task_update(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let task_id = arg_id(args, "task_id")?;
    // Existence pre-check; the current row supplies whatever the call omits.
    let current = tasks::get_task(conn, task_id)?;
    let title = arg_opt_str(args, "title")?;
    let description = arg_opt_str(args, "description")?;
    if title.is_none() && description.is_none() {
        return Err("provide at least one of title or description".to_string());
    }
    // A legacy NULL description has no value to carry over; the empty
    // fallback is rejected by the non-empty rule inside `update_task`.
    let description = description.unwrap_or(current.description.as_deref().unwrap_or(""));
    let updated = tasks::update_task(conn, task_id, title.unwrap_or(&current.title), description)?;
    Ok((
        task_json(&updated),
        Some(Change {
            kind: ChangeKind::Task,
            project_id: updated.project_id,
        }),
    ))
}

fn task_move(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let task_id = arg_id(args, "task_id")?;
    let status = arg_str(args, "status")?;
    let index = arg_id(args, "index")?;
    let moved = tasks::move_task(conn, task_id, status, index)?;
    Ok((
        task_json(&moved),
        Some(Change {
            kind: ChangeKind::TaskMove,
            project_id: moved.project_id,
        }),
    ))
}

fn task_delete(
    conn: &Connection,
    args: &Map<String, Value>,
    hook: &dyn DeleteHook,
) -> Result<(Value, Option<Change>), String> {
    let id = arg_id(args, "id")?;
    // Read first: the pre-check makes a missing id an error, and the row
    // carries the project id the change event needs.
    let task = tasks::get_task(conn, id)?;
    // Interrupt the task's active run before the delete cascades its
    // mapping away; best-effort, like the UI delete.
    hook.before_task_delete(conn, id);
    tasks::delete_task(conn, id)?;
    Ok((
        json!({ "deleted": true, "id": id }),
        Some(Change {
            kind: ChangeKind::Task,
            project_id: task.project_id,
        }),
    ))
}

fn agent_ask(
    conn: &Connection,
    args: &Map<String, Value>,
) -> Result<(Value, Option<Change>), String> {
    let task_id = arg_id(args, "task_id")?;
    let question = arg_str(args, "question")?.trim();
    if question.is_empty() {
        return Err("the question must not be empty".to_string());
    }
    // Existence pre-check: an unknown task fails visibly and records
    // nothing; the row carries the project id the change event needs.
    let task = tasks::get_task(conn, task_id)?;
    // The question is a local-only thread row: kind `ask_question`, no
    // service message id, pending by its NULL `answered_at`. The write
    // runs inside the mutation transaction, so the revision advance that
    // notifies the client commits together with the row.
    let created = task_messages::append(
        conn,
        task.id,
        None,
        "agent",
        Some("ask_question"),
        question,
        None,
    )?;
    Ok((
        json!({ "question_id": created.id }),
        Some(Change {
            kind: ChangeKind::TaskMessage,
            project_id: task.project_id,
        }),
    ))
}

/// A required string argument.
fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument `{key}` must be a string"))
}

/// An optional string argument: a missing key is `None`, a present key must
/// still be a string.
fn arg_opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("argument `{key}` must be a string")),
    }
}

/// A required integer argument; fractional and string values are rejected.
fn arg_id(args: &Map<String, Value>, key: &str) -> Result<i64, String> {
    match args.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .ok_or_else(|| format!("argument `{key}` must be an integer")),
        _ => Err(format!("argument `{key}` must be an integer")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn empty_db(tag: &str) -> Connection {
        let dir = crate::db::temp_dir(tag);
        let conn = Connection::open(dir.join("planner.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::migrate(&conn).unwrap();
        conn
    }

    /// A database with one project named "Garden"; returns it and its id.
    fn seeded_db(tag: &str) -> (Connection, i64) {
        let conn = empty_db(tag);
        let project = projects::add_project(&conn, "Garden").unwrap();
        (conn, project.id)
    }

    fn call(
        conn: &Connection,
        tool: &str,
        arguments: Value,
    ) -> Result<(Value, Option<Change>), String> {
        dispatch(conn, tool, &arguments)
    }

    /// The valid small PNG data URL the stored-image rules accept.
    const VALID_IMAGE: &str = "data:image/png;base64,iVBORw0KGgo=";

    /// The catalog built from the status rows of a migrated database: what
    /// the adapter feeds it in production and what these tests assert the
    /// enums against.
    fn catalogued(tag: &str) -> Vec<ToolDefinition> {
        let conn = empty_db(tag);
        let statuses = tasks::list_statuses(&conn).unwrap();
        catalog(&statuses)
    }

    /// The task array of one column of a `task_list` payload.
    fn tasks_of<'a>(board: &'a Value, status: &str) -> &'a Vec<Value> {
        board["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|column| column["status"] == json!(status))
            .unwrap_or_else(|| panic!("board has no column {status:?}"))["tasks"]
            .as_array()
            .unwrap()
    }

    // 4.1 — catalog shape.

    #[test]
    fn the_catalog_is_a_derived_unique_set_dispatch_knows() {
        let conn = empty_db("tools-catalog-list");
        let tools = catalog(&tasks::list_statuses(&conn).unwrap());
        assert!(!tools.is_empty(), "the catalog is empty");
        // The set is derived, not restated: every entry is unique and
        // dispatch knows it (an argument error at worst, never "unknown
        // tool"), and no description names a fixed count or status values.
        let mut seen = std::collections::HashSet::new();
        for tool in &tools {
            assert!(seen.insert(tool.name.clone()), "duplicate {}", tool.name);
            assert_eq!(tool.input_schema["type"], json!("object"));
            assert!(!tool.description.is_empty());
            assert!(
                tool.description.contains("JustPlan"),
                "{} does not name the application: {}",
                tool.name,
                tool.description
            );
            assert!(
                tool.title.as_deref().is_some_and(|title| !title.is_empty()),
                "{} has no title",
                tool.name
            );
            let output = tool
                .output_schema
                .as_ref()
                .unwrap_or_else(|| panic!("{} declares no output schema", tool.name));
            assert_eq!(
                output["type"],
                json!("object"),
                "{} output schema",
                tool.name
            );
            // Every schema is closed: undeclared keys are refused.
            assert_eq!(
                output["additionalProperties"],
                json!(false),
                "{} output schema is not closed",
                tool.name
            );
            assert!(
                output["required"]
                    .as_array()
                    .is_some_and(|required| !required.is_empty()),
                "{} output schema requires nothing",
                tool.name
            );
            match dispatch(&conn, &tool.name, &json!({})) {
                Ok(_) => {}
                Err(error) => assert!(
                    !error.starts_with("unknown tool"),
                    "{} is in the catalog but dispatch does not know it: {error}",
                    tool.name
                ),
            }
        }
    }

    #[test]
    fn the_list_descriptions_state_their_id_resolution_role() {
        // The one hint the schemas cannot express: ids come from these tools,
        // so a model that guesses them has a stale-id failure waiting.
        let tools = catalogued("tools-catalog-descriptions");
        for (name, needle) in [("project_list", "project id"), ("task_list", "task id")] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert!(
                tool.description.contains(needle),
                "{name} does not explain how {needle}s are obtained: {}",
                tool.description
            );
        }
    }

    #[test]
    fn the_board_schema_carries_the_status_values_as_column_data() {
        let tools = catalogued("tools-board-schema");
        let tool = tools.iter().find(|tool| tool.name == "task_list").unwrap();
        let output = tool.output_schema.as_ref().unwrap();
        // The board shape: the project id plus a columns array; the status
        // travels as data inside each column, so the schema is independent
        // of the status set and never restates it.
        assert_eq!(output["required"], json!(["project_id", "columns"]));
        let column = &output["properties"]["columns"]["items"];
        assert_eq!(column["type"], json!("object"));
        assert_eq!(column["required"], json!(["status", "tasks"]));
        assert_eq!(column["properties"]["status"]["type"], json!("string"));
        assert!(column["properties"]["status"].get("enum").is_none());
        assert_eq!(column["properties"]["tasks"]["type"], json!("array"));
    }

    #[test]
    fn the_annotations_agree_with_each_tools_behavior() {
        let tools = catalogued("tools-catalog-annotations");
        for tool in &tools {
            let annotations = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{} declares no annotations", tool.name));
            assert_eq!(
                annotations["openWorldHint"],
                json!(false),
                "{}: the domain is the local database",
                tool.name
            );
            let read_only = annotations["readOnlyHint"].as_bool().unwrap();
            assert_eq!(
                read_only,
                tool.name.ends_with("_list"),
                "{}: read-only hint",
                tool.name
            );
            let destructive = annotations["destructiveHint"].as_bool().unwrap_or(false);
            assert_eq!(
                destructive,
                tool.name.ends_with("_delete"),
                "{}: destructive hint",
                tool.name
            );
            if read_only {
                continue;
            }
            let idempotent = annotations["idempotentHint"].as_bool().unwrap_or(false);
            assert_eq!(
                idempotent,
                matches!(
                    tool.name.as_str(),
                    "task_move" | "project_set_avatar" | "task_update" | "project_update"
                ),
                "{}: idempotent hint",
                tool.name
            );
        }
    }

    #[test]
    fn the_catalog_declares_the_documented_required_arguments() {
        let conn = empty_db("tools-required-args");
        let rows = tasks::list_statuses(&conn).unwrap();
        let tools = catalog(&rows);
        let required = |name: &str| -> Value {
            tools
                .iter()
                .find(|t| t.name == name)
                .unwrap()
                .input_schema
                .get("required")
                .cloned()
                .unwrap_or(Value::Null)
        };
        assert_eq!(required("project_list"), Value::Null);
        assert_eq!(required("project_create"), json!(["name"]));
        assert_eq!(required("project_update"), json!(["id"]));
        assert_eq!(required("project_delete"), json!(["id"]));
        assert_eq!(required("project_set_avatar"), json!(["id"]));
        assert_eq!(required("task_list"), json!(["project_id"]));
        assert_eq!(
            required("task_create"),
            json!(["project_id", "status", "title", "description"])
        );
        assert_eq!(required("task_update"), json!(["task_id"]));
        assert_eq!(required("task_move"), json!(["task_id", "status", "index"]));
        assert_eq!(required("task_delete"), json!(["id"]));
        assert_eq!(required("agent_ask"), json!(["task_id", "question"]));
        // The status enum mirrors the status rows.
        let create = tools.iter().find(|t| t.name == "task_create").unwrap();
        assert_eq!(
            create.input_schema["properties"]["status"]["enum"],
            status_keys(&rows)
        );
    }

    #[test]
    fn a_seeded_extra_status_row_extends_every_status_enum() {
        let conn = empty_db("tools-catalog-extra-status");
        // The seeded set sits at the cap: free an unreferenced row first.
        conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
            .unwrap();
        tasks::add_status(&conn, "review", 4, "column.review").unwrap();
        let rows = tasks::list_statuses(&conn).unwrap();
        let tools = catalog(&rows);
        let keys = status_keys(&rows);
        assert!(
            keys.as_array().unwrap().contains(&json!("review")),
            "the extra row is missing from the derived keys: {keys}"
        );
        for name in ["task_create", "task_move"] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert_eq!(
                tool.input_schema["properties"]["status"]["enum"], keys,
                "{name} enum"
            );
        }
        let create = tools
            .iter()
            .find(|tool| tool.name == "task_create")
            .unwrap();
        assert_eq!(
            create.output_schema.as_ref().unwrap()["properties"]["status"]["enum"],
            keys
        );
    }

    // 4.2 — project tools.

    #[test]
    fn project_create_enforces_the_name_rule_and_reports_a_change() {
        let (conn, _) = seeded_db("tools-create-name");
        let error = call(&conn, "project_create", json!({ "name": "A" })).unwrap_err();
        assert!(
            error.contains("two characters"),
            "unexpected error: {error}"
        );

        let (value, change) = call(&conn, "project_create", json!({ "name": "Kitchen" })).unwrap();
        assert_eq!(value["name"], json!("Kitchen"));
        assert_eq!(value["has_image"], json!(false));
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::Project,
                project_id: value["id"].as_i64().unwrap(),
            })
        );
    }

    #[test]
    fn project_update_replaces_only_the_provided_fields() {
        let (conn, id) = seeded_db("tools-project-update");
        call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "data_url": VALID_IMAGE }),
        )
        .unwrap();
        let original_color = projects::get_project(&conn, id).unwrap().color_index;

        // Name only: the color and the avatar survive, the label follows.
        let (value, change) = project_update(
            &conn,
            json!({ "id": id, "name": "Home Office" })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["name"], json!("Home Office"));
        assert_eq!(value["label"], json!("HO"));
        assert_eq!(value["color_index"], json!(original_color));
        assert_eq!(value["has_image"], json!(true));
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::Project,
                project_id: id,
            })
        );

        // Color only: the name survives.
        let (value, _) = project_update(
            &conn,
            json!({ "id": id, "color_index": 3 }).as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(value["name"], json!("Home Office"));
        assert_eq!(value["color_index"], json!(3));
        assert_eq!(value["has_image"], json!(true));

        // Both at once: both are replaced.
        let (value, _) = project_update(
            &conn,
            json!({ "id": id, "name": "Garden Party", "color_index": 7 })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["name"], json!("Garden Party"));
        assert_eq!(value["label"], json!("GP"));
        assert_eq!(value["color_index"], json!(7));
        assert_eq!(value["has_image"], json!(true));

        // The stored avatar itself is untouched.
        let stored = projects::get_project(&conn, id).unwrap();
        assert_eq!(stored.icon_image.as_deref(), Some(VALID_IMAGE));
    }

    #[test]
    fn project_update_rejects_an_id_only_call_and_invalid_values() {
        let (conn, id) = seeded_db("tools-project-update-invalid");

        // Id only: no field to change.
        let error = project_update(&conn, json!({ "id": id }).as_object().unwrap()).unwrap_err();
        assert!(
            error.contains("name") && error.contains("color_index"),
            "unexpected error: {error}"
        );

        // A name below two characters fails the existing rule.
        let short = project_update(&conn, json!({ "id": id, "name": "A" }).as_object().unwrap())
            .unwrap_err();
        assert!(
            short.contains("two characters"),
            "unexpected error: {short}"
        );

        // A palette entry outside the range fails the existing rule.
        let color = project_update(
            &conn,
            json!({ "id": id, "color_index": projects::PALETTE_LEN })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(color.contains("out of range"), "unexpected error: {color}");

        // A missing project fails the existence pre-check.
        let missing = project_update(
            &conn,
            json!({ "id": 999, "name": "Loft" }).as_object().unwrap(),
        )
        .unwrap_err();
        assert!(missing.contains("not found"), "unexpected error: {missing}");

        // The row stayed untouched throughout.
        let stored = projects::get_project(&conn, id).unwrap();
        assert_eq!(stored.name, "Garden");
    }

    #[test]
    fn project_list_projects_has_image_without_the_image_data() {
        let (conn, id) = seeded_db("tools-list-shape");
        call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "data_url": VALID_IMAGE }),
        )
        .unwrap();
        let (value, change) = call(&conn, "project_list", json!({})).unwrap();
        assert_eq!(change, None);
        let projects = value["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0]["has_image"], json!(true));
        // No image data ever leaves through the list.
        assert!(projects[0].get("iconImage").is_none());
        assert!(projects[0].get("icon_image").is_none());
    }

    #[test]
    fn project_delete_requires_an_existing_project_and_cascades() {
        let (conn, id) = seeded_db("tools-delete-cascade");
        call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "propose", "title": "Water", "description": "D" }),
        )
        .unwrap();

        let missing = call(&conn, "project_delete", json!({ "id": 999 })).unwrap_err();
        assert!(missing.contains("not found"), "unexpected error: {missing}");

        let (value, change) = call(&conn, "project_delete", json!({ "id": id })).unwrap();
        assert_eq!(value, json!({ "deleted": true, "id": id }));
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::Project,
                project_id: id,
            })
        );
        // The cascade removed the task too.
        let task_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(task_rows, 0);
    }

    #[test]
    fn set_avatar_accepts_a_data_url_and_a_local_path() {
        let (conn, id) = seeded_db("tools-avatar-accept");
        let (value, change) = call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "data_url": VALID_IMAGE }),
        )
        .unwrap();
        assert_eq!(value, json!({ "id": id, "has_image": true }));
        assert_eq!(change.unwrap().kind, ChangeKind::Project);

        // A local file goes through the same read-and-validate pipeline.
        let dir = crate::db::temp_dir("tools-avatar-path");
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[0u8; 8]);
        let path = dir.join("icon.png");
        std::fs::write(&path, &png).unwrap();
        let (value, _) = call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "path": path.to_string_lossy() }),
        )
        .unwrap();
        assert_eq!(value, json!({ "id": id, "has_image": true }));

        // Both or neither source is rejected.
        assert!(
            call(
                &conn,
                "project_set_avatar",
                json!({ "id": id, "data_url": VALID_IMAGE, "path": "x" })
            )
            .is_err()
        );
        assert!(call(&conn, "project_set_avatar", json!({ "id": id })).is_err());
    }

    #[test]
    fn an_oversized_avatar_leaves_the_stored_row_unchanged() {
        let (conn, id) = seeded_db("tools-avatar-oversized");
        call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "data_url": VALID_IMAGE }),
        )
        .unwrap();

        let oversized = format!("data:image/png;base64,{}", "A".repeat(700_000));
        let error = call(
            &conn,
            "project_set_avatar",
            json!({ "id": id, "data_url": oversized }),
        )
        .unwrap_err();
        assert!(error.contains("512 KiB"), "unexpected error: {error}");

        // The previous avatar and the row identity survived.
        let (value, _) = call(&conn, "project_list", json!({})).unwrap();
        assert_eq!(value["projects"][0]["has_image"], json!(true));
        let stored = projects::get_project(&conn, id).unwrap();
        assert_eq!(stored.icon_image.as_deref(), Some(VALID_IMAGE));
    }

    // 4.3 — task tools.

    #[test]
    fn task_create_appends_and_task_list_carries_columns_in_table_order() {
        let (conn, id) = seeded_db("tools-task-create");
        let first = call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "propose", "title": "One", "description": "D1" }),
        )
        .unwrap();
        let second = call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "propose", "title": "Two", "description": "D2" }),
        )
        .unwrap();
        assert_eq!(first.0["position"], json!(0));
        assert_eq!(second.0["position"], json!(1));
        assert_eq!(first.1.unwrap().kind, ChangeKind::Task);

        let (value, change) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
        assert_eq!(change, None);
        // The columns payload: the project id, then one column object per
        // status row in table order; the status travels as data and the
        // tasks carry snake_case fields.
        assert_eq!(value["project_id"], json!(id));
        let keys: Vec<&str> = value["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|column| column["status"].as_str().unwrap())
            .collect();
        assert_eq!(
            keys,
            ["backlog", "explore", "propose", "apply", "verify", "archive", "done"]
        );
        assert_eq!(tasks_of(&value, "propose").len(), 2);
        assert!(tasks_of(&value, "apply").is_empty());
        assert_eq!(tasks_of(&value, "propose")[0]["project_id"], json!(id));
        assert_eq!(tasks_of(&value, "propose")[0]["title"], json!("One"));
    }

    #[test]
    fn task_update_replaces_only_the_provided_fields() {
        let (conn, project_id) = seeded_db("tools-task-update");
        let (created, _) = call(
            &conn,
            "task_create",
            json!({ "project_id": project_id, "status": "propose", "title": "Old", "description": "Old desc" }),
        )
        .unwrap();
        let task_id = created["id"].as_i64().unwrap();

        // Title only: the description, status and position survive.
        let (value, change) = task_update(
            &conn,
            json!({ "task_id": task_id, "title": "New" })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["title"], json!("New"));
        assert_eq!(value["description"], json!("Old desc"));
        assert_eq!(value["status"], json!("propose"));
        assert_eq!(value["position"], created["position"]);
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::Task,
                project_id,
            })
        );

        // Description only: the title survives.
        let (value, _) = task_update(
            &conn,
            json!({ "task_id": task_id, "description": "New desc" })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["title"], json!("New"));
        assert_eq!(value["description"], json!("New desc"));

        // Both at once: both are replaced.
        let (value, _) = task_update(
            &conn,
            json!({ "task_id": task_id, "title": "Latest", "description": "Latest desc" })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["title"], json!("Latest"));
        assert_eq!(value["description"], json!("Latest desc"));
    }

    #[test]
    fn task_update_rejects_an_id_only_call_and_empty_fields() {
        let (conn, project_id) = seeded_db("tools-task-update-invalid");
        let (created, _) = call(
            &conn,
            "task_create",
            json!({ "project_id": project_id, "status": "propose", "title": "Keep", "description": "Kept" }),
        )
        .unwrap();
        let task_id = created["id"].as_i64().unwrap();

        // Id only: no field to change, and the row stays untouched.
        let error =
            task_update(&conn, json!({ "task_id": task_id }).as_object().unwrap()).unwrap_err();
        assert!(
            error.contains("title") && error.contains("description"),
            "unexpected error: {error}"
        );

        // Empty-after-trim fields fail the existing non-empty rule.
        let blank_title = task_update(
            &conn,
            json!({ "task_id": task_id, "title": "  " })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(
            blank_title.contains("must not be empty"),
            "unexpected error: {blank_title}"
        );
        let blank_desc = task_update(
            &conn,
            json!({ "task_id": task_id, "description": " " })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(
            blank_desc.contains("must not be empty"),
            "unexpected error: {blank_desc}"
        );

        // A wrong-typed field is refused by the argument helper.
        let wrong_type = task_update(
            &conn,
            json!({ "task_id": task_id, "title": 5 })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(
            wrong_type.contains("must be a string"),
            "unexpected error: {wrong_type}"
        );

        // A missing task fails the existence pre-check.
        let missing = task_update(
            &conn,
            json!({ "task_id": 999, "title": "x" }).as_object().unwrap(),
        )
        .unwrap_err();
        assert!(missing.contains("not found"), "unexpected error: {missing}");

        // None of the failures touched the row.
        let stored = tasks::get_task(&conn, task_id).unwrap();
        assert_eq!(stored.title, "Keep");
        assert_eq!(stored.description.as_deref(), Some("Kept"));
    }

    #[test]
    fn task_list_requires_an_existing_project() {
        let (conn, _) = seeded_db("tools-task-list-missing");
        let error = call(&conn, "task_list", json!({ "project_id": 999 })).unwrap_err();
        assert!(error.contains("not found"), "unexpected error: {error}");
    }

    #[test]
    fn task_move_reorders_within_and_across_columns() {
        let (conn, id) = seeded_db("tools-task-move");
        let mut ids = Vec::new();
        for title in ["A", "B", "C"] {
            let (_, change) = call(
                &conn,
                "task_create",
                json!({ "project_id": id, "status": "propose", "title": title, "description": "D" }),
            )
            .unwrap();
            assert_eq!(change.unwrap().kind, ChangeKind::Task);
            let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
            ids.push(
                tasks_of(&board, "propose").last().unwrap()["id"]
                    .as_i64()
                    .unwrap(),
            );
        }

        // Same column: C to the front.
        let (moved, change) = call(
            &conn,
            "task_move",
            json!({ "task_id": ids[2], "status": "propose", "index": 0 }),
        )
        .unwrap();
        assert_eq!(moved["position"], json!(0));
        assert_eq!(change.unwrap().kind, ChangeKind::TaskMove);
        let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
        let titles: Vec<&str> = tasks_of(&board, "propose")
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["C", "A", "B"]);

        // Across columns: A to apply (the only card there).
        call(
            &conn,
            "task_move",
            json!({ "task_id": ids[0], "status": "apply", "index": 1 }),
        )
        .unwrap();
        let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
        let propose_titles: Vec<&str> = tasks_of(&board, "propose")
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert_eq!(propose_titles, ["C", "B"]);
        assert_eq!(tasks_of(&board, "apply")[0]["title"], json!("A"));
    }

    #[test]
    fn task_delete_keeps_the_remaining_order() {
        let (conn, id) = seeded_db("tools-task-delete");
        let mut ids = Vec::new();
        for title in ["A", "B", "C"] {
            call(
                &conn,
                "task_create",
                json!({ "project_id": id, "status": "backlog", "title": title, "description": "D" }),
            )
            .unwrap();
            let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
            ids.push(
                tasks_of(&board, "backlog").last().unwrap()["id"]
                    .as_i64()
                    .unwrap(),
            );
        }

        let missing = call(&conn, "task_delete", json!({ "id": 999 })).unwrap_err();
        assert!(missing.contains("not found"), "unexpected error: {missing}");

        let (value, change) = call(&conn, "task_delete", json!({ "id": ids[1] })).unwrap();
        assert_eq!(value, json!({ "deleted": true, "id": ids[1] }));
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::Task,
                project_id: id,
            })
        );
        let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
        let titles: Vec<&str> = tasks_of(&board, "backlog")
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["A", "C"]);
    }

    #[test]
    fn the_status_table_drives_the_board_and_the_task_mutations() {
        let (conn, id) = seeded_db("tools-task-list-table");
        // The seeded set sits at the cap: free an unreferenced row first.
        conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
            .unwrap();
        tasks::add_status(&conn, "review", 7, "column.review").unwrap();

        // task_create accepts the extra status and appends to its column.
        let created = call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "review", "title": "Review", "description": "D" }),
        )
        .unwrap();
        let task_id = created.0["id"].as_i64().unwrap();

        // The board carries it as a column, after the seeded ones.
        let (board, _) = call(&conn, "task_list", json!({ "project_id": id })).unwrap();
        let keys: Vec<&str> = board["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|column| column["status"].as_str().unwrap())
            .collect();
        assert_eq!(
            keys,
            ["backlog", "explore", "propose", "apply", "verify", "done", "review"]
        );
        assert_eq!(tasks_of(&board, "review")[0]["title"], json!("Review"));

        // task_move accepts it too.
        call(
            &conn,
            "task_move",
            json!({ "task_id": task_id, "status": "review", "index": 0 }),
        )
        .unwrap();

        // A status absent from the table fails both writes with the
        // friendly message the protocol layer renders as `isError`.
        let error = call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "someday", "title": "X", "description": "D" }),
        )
        .unwrap_err();
        assert_eq!(error, "unknown status \"someday\"");
        let error = call(
            &conn,
            "task_move",
            json!({ "task_id": task_id, "status": "someday", "index": 0 }),
        )
        .unwrap_err();
        assert_eq!(error, "unknown status \"someday\"");
    }

    // ---- the agent ask tool (agent-ask) ----

    #[test]
    fn the_ask_tool_sits_after_the_task_tools_with_its_schemas_and_hints() {
        let tools = catalogued("tools-ask-catalog");
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        // The stable position: after the task tools, the last entry.
        assert_eq!(names.last().copied(), Some("agent_ask"), "{names:?}");
        let task_delete = names
            .iter()
            .position(|name| *name == "task_delete")
            .unwrap();
        assert!(task_delete < names.len() - 1, "the ask tool moved before task_delete");
        let tool = tools.last().unwrap();
        assert_eq!(tool.name, "agent_ask");
        // The argument schema is closed and both arguments required.
        assert_eq!(tool.input_schema["required"], json!(["task_id", "question"]));
        assert_eq!(tool.input_schema["additionalProperties"], json!(false));
        // The output schema describes the created question's id, closed.
        let output = tool.output_schema.as_ref().unwrap();
        assert_eq!(output["required"], json!(["question_id"]));
        assert_eq!(output["properties"]["question_id"]["type"], json!("string"));
        assert_eq!(output["additionalProperties"], json!(false));
        // The annotations are the mutating, non-idempotent set: every call
        // records another question.
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations["readOnlyHint"], json!(false));
        assert_eq!(annotations["idempotentHint"], json!(false));
        assert_eq!(annotations["destructiveHint"], json!(false));
    }

    fn ask_call(
        conn: &Connection,
        task_id: Value,
        question: Value,
    ) -> Result<(Value, Option<Change>), String> {
        dispatch(conn, "agent_ask", &json!({ "task_id": task_id, "question": question }))
    }

    #[test]
    fn agent_ask_records_a_pending_question_and_a_second_ask_adds_another() {
        let (conn, project_id) = seeded_db("tools-ask-record");
        let (created, _) = call(
            &conn,
            "task_create",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "D" }),
        )
        .unwrap();
        let task_id = created["id"].as_i64().unwrap();

        let (value, change) = ask_call(&conn, json!(task_id), json!("Which roses?")).unwrap();
        let question_id = value["question_id"]
            .as_str()
            .unwrap_or_else(|| panic!("no question id in {value}"))
            .to_string();
        assert!(!question_id.is_empty());
        assert_eq!(
            change,
            Some(Change {
                kind: ChangeKind::TaskMessage,
                project_id,
            })
        );
        // The thread carries the question as a pending ask row.
        let thread = task_messages::list(&conn, task_id).unwrap();
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].id, question_id);
        assert_eq!(thread[0].role, "agent");
        assert_eq!(thread[0].kind.as_deref(), Some("ask_question"));
        assert_eq!(thread[0].text, "Which roses?");
        assert_eq!(thread[0].answered_at, None);
        // The derivation sees the task as pending.
        assert_eq!(task_messages::pending_ask_task_ids(&conn).unwrap(), vec![task_id]);

        // A second ask adds a second pending question: both stay pending.
        let (value, _) = ask_call(&conn, json!(task_id), json!("And the lilies?")).unwrap();
        assert_ne!(value["question_id"], json!(question_id));
        let thread = task_messages::list(&conn, task_id).unwrap();
        assert_eq!(thread.len(), 2);
        assert!(
            thread
                .iter()
                .all(|message| message.kind.as_deref() == Some("ask_question")
                    && message.answered_at.is_none())
        );
        assert_eq!(task_messages::pending_ask_task_ids(&conn).unwrap(), vec![task_id]);
    }

    #[test]
    fn agent_ask_rejects_an_unknown_task_and_an_empty_question_without_recording() {
        let (conn, project_id) = seeded_db("tools-ask-reject");
        let (created, _) = call(
            &conn,
            "task_create",
            json!({ "project_id": project_id, "status": "propose", "title": "Water", "description": "D" }),
        )
        .unwrap();
        let task_id = created["id"].as_i64().unwrap();

        // An unknown task fails the existence pre-check.
        let error = ask_call(&conn, json!(999), json!("Which roses?")).unwrap_err();
        assert!(error.contains("not found"), "unexpected error: {error}");
        // A question empty after trimming fails the rule.
        let error = ask_call(&conn, json!(task_id), json!("   ")).unwrap_err();
        assert!(error.contains("empty"), "unexpected error: {error}");
        // Neither call recorded anything.
        assert!(task_messages::list(&conn, task_id).unwrap().is_empty());
        assert!(task_messages::pending_ask_task_ids(&conn).unwrap().is_empty());
    }

    // 4.4 — change reporting.

    #[test]
    fn reads_report_no_change_and_mutations_exactly_one() {
        let (conn, id) = seeded_db("tools-change-report");
        // Reads.
        assert_eq!(call(&conn, "project_list", json!({})).unwrap().1, None);
        assert_eq!(
            call(&conn, "task_list", json!({ "project_id": id }))
                .unwrap()
                .1,
            None
        );
        // Mutations.
        let (_, change) = call(&conn, "project_create", json!({ "name": "Loft" })).unwrap();
        assert_eq!(change.unwrap().kind, ChangeKind::Project);
        let (_, change) = call(
            &conn,
            "task_create",
            json!({ "project_id": id, "status": "propose", "title": "T", "description": "D" }),
        )
        .unwrap();
        assert_eq!(change.unwrap().kind, ChangeKind::Task);
        let (_, change) = call(&conn, "task_delete", json!({ "id": 1 })).unwrap();
        assert_eq!(change.unwrap().kind, ChangeKind::Task);
        let (_, change) = call(&conn, "project_delete", json!({ "id": id })).unwrap();
        assert_eq!(change.unwrap().kind, ChangeKind::Project);
    }

    #[test]
    fn a_failed_call_reports_no_payload_and_no_change() {
        let (conn, id) = seeded_db("tools-failure-shape");
        // A missing entity, a bad argument type and a violated rule all fail
        // as Err with no partial result.
        assert!(call(&conn, "project_delete", json!({ "id": 999 })).is_err());
        assert!(call(&conn, "task_delete", json!({ "id": 999 })).is_err());
        assert!(
            call(
                &conn,
                "task_move",
                json!({ "task_id": 1, "status": "propose", "index": "x" })
            )
            .is_err()
        );
        assert!(call(&conn, "project_set_avatar", json!({ "id": id })).is_err());
        assert!(call(&conn, "no_such_tool", json!({})).is_err());
        // The database is untouched.
        assert_eq!(projects::list_projects(&conn).unwrap().len(), 1);
    }

    // 4.5 — output-schema conformance. The wire carries no validation crate,
    // so these assertions are what keep `dispatch` and `catalog` from
    // drifting apart.

    /// One declared type, or the first of a declared list, against a value.
    fn assert_type(value: &Value, schema: &Value, key: &str) {
        let declared: Vec<Value> = match schema["type"].as_array() {
            Some(types) => types.clone(),
            None => vec![schema["type"].clone()],
        };
        let matches = declared.iter().any(|declared| match declared.as_str() {
            Some("object") => value.is_object(),
            Some("array") => value.is_array(),
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("integer") => value.as_i64().is_some(),
            _ => false,
        });
        assert!(matches, "{key} does not match its declared type: {value}");
        if let Some(values) = schema["enum"].as_array() {
            assert!(
                values.contains(value),
                "{key} is not one of its enum values: {value}"
            );
        }
        // Nested objects carry their own required keys (the board columns);
        // the top-level check below only covers the outermost object.
        if value.is_object()
            && let Some(required) = schema["required"].as_array()
        {
            for key in required {
                let key = key.as_str().unwrap();
                assert!(
                    value.get(key).is_some(),
                    "{key} object is missing the required key {key}: {value}"
                );
            }
        }
        if let Some(items) = schema["items"].as_object()
            && let Some(array) = value.as_array()
        {
            let items = Value::Object(items.clone());
            for entry in array {
                assert_type(entry, &items, key);
            }
        }
    }

    /// Asserts `value` conforms to `schema`: every declared property, the
    /// required keys and the closed key set of the payload.
    fn assert_conforms(value: &Value, schema: &Value) {
        let properties = schema["properties"].as_object().unwrap();
        for key in schema["required"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            let entry = value
                .get(key)
                .unwrap_or_else(|| panic!("missing required key {key}: {value}"));
            assert_type(entry, properties.get(key).unwrap(), key);
        }
        let value_keys: std::collections::BTreeSet<String> =
            value.as_object().unwrap().keys().cloned().collect();
        let schema_keys: std::collections::BTreeSet<String> = properties.keys().cloned().collect();
        assert_eq!(
            value_keys, schema_keys,
            "payload keys and declared schema keys differ: {value}"
        );
        for (key, schema) in properties {
            if let Some(entry) = value.get(key) {
                assert_type(entry, schema, key);
            }
        }
    }

    #[test]
    fn every_tool_result_conforms_to_its_declared_output_schema() {
        let (conn, project_id) = seeded_db("tools-output-conformance");
        let tools = catalog(&tasks::list_statuses(&conn).unwrap());
        let schema_of = |name: &str| -> Value {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .output_schema
                .clone()
                .unwrap()
        };

        let (value, _) = call(&conn, "project_list", json!({})).unwrap();
        assert_conforms(&value, &schema_of("project_list"));

        let (value, _) = call(&conn, "project_create", json!({ "name": "Kitchen" })).unwrap();
        assert_conforms(&value, &schema_of("project_create"));

        let (value, _) = call(
            &conn,
            "project_update",
            json!({ "id": project_id, "name": "Kitchen Sink" }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("project_update"));

        let (value, _) = call(
            &conn,
            "project_set_avatar",
            json!({ "id": project_id, "data_url": VALID_IMAGE }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("project_set_avatar"));

        let (value, _) = call(
            &conn,
            "task_create",
            json!({
                "project_id": project_id,
                "status": "propose",
                "title": "Water",
                "description": "Every morning",
            }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("task_create"));
        let task_id = value["id"].as_i64().unwrap();

        let (value, _) = call(
            &conn,
            "agent_ask",
            json!({ "task_id": task_id, "question": "Which one?" }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("agent_ask"));

        let (value, _) = call(
            &conn,
            "task_update",
            json!({ "task_id": task_id, "title": "Watered" }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("task_update"));

        let (value, _) = call(
            &conn,
            "task_move",
            json!({ "task_id": task_id, "status": "backlog", "index": 0 }),
        )
        .unwrap();
        assert_conforms(&value, &schema_of("task_move"));

        let (value, _) = call(&conn, "task_list", json!({ "project_id": project_id })).unwrap();
        assert_conforms(&value, &schema_of("task_list"));

        let (value, _) = call(&conn, "task_delete", json!({ "id": task_id })).unwrap();
        assert_conforms(&value, &schema_of("task_delete"));

        let (value, _) = call(&conn, "project_delete", json!({ "id": project_id })).unwrap();
        assert_conforms(&value, &schema_of("project_delete"));
    }

    // ---- change revision (task 2.2) ----

    #[test]
    fn dispatch_advances_the_revision_for_mutations_only() {
        let conn = empty_db("tools-revision");
        let start = crate::revision::current(&conn).unwrap();

        let (_, change) = call(&conn, "project_list", json!({})).unwrap();
        assert_eq!(change, None);
        assert_eq!(crate::revision::current(&conn).unwrap(), start);

        let (_, change) = call(&conn, "project_create", json!({ "name": "Garden" })).unwrap();
        assert!(change.is_some());
        assert_eq!(crate::revision::current(&conn).unwrap(), start + 1);

        // A rejected mutation rolls back and leaves the revision alone.
        let error = call(&conn, "project_create", json!({ "name": "  " })).unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(crate::revision::current(&conn).unwrap(), start + 1);
    }
}
