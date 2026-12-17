//! The wire types shared by the client, the standalone server and the MCP
//! tool catalog: every DTO travels as camelCase JSON and the same shape is
//! serialized on both sides of the connection.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: i64,
    pub name: String,
    /// Two-character chip label, always derived from the current name.
    pub label: String,
    pub color_index: i64,
    /// Optional downscaled raster image as a data URL; replaces the label and
    /// background on the chip when set.
    pub icon_image: Option<String>,
    /// The project's working directory — where dispatched agent sessions are
    /// created. `None` until the user configures it; dispatch refuses
    /// without it.
    pub workdir: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TaskDto {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub description: Option<String>,
    pub status: String,
    pub position: i64,
}

/// One row of the `statuses` table: the stored key, the board order and the
/// language-catalog entry the column header resolves.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StatusDto {
    pub key: String,
    pub position: i64,
    pub label_key: String,
}

/// One board column: a status row plus the tasks it holds, ordered by
/// position. The header control is decided by column order in the UI, so no
/// add-permission field travels with the column.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoardColumnDto {
    pub status: String,
    pub label_key: String,
    pub tasks: Vec<TaskDto>,
}

/// The project board: one column per status row, in stored order.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoardDto {
    pub columns: Vec<BoardColumnDto>,
}

/// One stored task attachment as its metadata travels: the identity, the
/// sniffed content type, the stored size and the order, plus the dimensions
/// a later change fills in. Image content never rides along — a listing
/// carries metadata only, and the bytes travel solely through the
/// on-demand read.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentDto {
    pub id: i64,
    pub task_id: i64,
    /// The content type derived from the bytes at storage time.
    pub mime: String,
    pub byte_size: i64,
    /// The position in the task's image order, 0-based and gap-free.
    pub position: i64,
    /// NULL until a change that decodes images populates them.
    pub width: Option<i64>,
    pub height: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseInfoDto {
    /// Directory containing the active `planner.db`.
    pub directory: String,
    /// Full path of the active database file.
    pub path: String,
}

/// The MCP server status as the settings screen sees it, composed on the
/// client (design D14): the endpoint is the server's static `/mcp`, the
/// running flag is the liveness probe. `error` carries the probe's failure
/// reason when the server does not answer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusDto {
    /// The server's MCP port, from its config.
    pub port: u16,
    /// Whether the server currently answers the liveness probe.
    pub running: bool,
    /// The endpoint URL shown in settings, e.g. `http://127.0.0.1:47821/mcp`.
    pub endpoint: String,
    /// The probe's failure reason, when the server does not answer.
    pub error: Option<String>,
}

/// The server connection as the frontend's server-unavailable state sees it
/// (design D7): the deployment mode as a machine code, whether the liveness
/// probe answers, and the reason when it does not. Composed on the client —
/// the server knows nothing about the client's mode detection.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatusDto {
    /// The deployment mode: `portable` or `service`.
    pub mode: String,
    /// Whether the liveness probe answers.
    pub connected: bool,
    /// The server's version, when connected.
    pub version: Option<String>,
    /// Why the server is unavailable, when it is not.
    pub reason: Option<String>,
}

/// One pending permission request on a dispatched session, as the card and
/// the approval view see it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentPermissionDto {
    /// The service's request id, needed to reply.
    pub id: String,
    /// What the agent wants to do, e.g. `bash`.
    pub action: String,
    /// The resources the action touches.
    pub resources: Vec<String>,
    /// The service's human-readable explanation, when it carries one.
    pub message: Option<String>,
}

/// One mapped task's current agent state, resolved from the service. The
/// execution state is derived here and never stored: `outcome` is the
/// session's terminal result once it reached one, `permissions` the requests
/// the session is waiting on, and `error` why the state could not be
/// resolved (an unreachable service, a session gone from it).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatusDto {
    pub task_id: i64,
    pub session_id: String,
    /// `succeeded`, `failed` or `interrupted` once the run reached a
    /// terminal state; `None` while the session has not finished.
    pub outcome: Option<String>,
    /// Permission requests the session is waiting on, empty when none.
    pub permissions: Vec<AgentPermissionDto>,
    /// The task carries a pending `ask_question` in its thread: the
    /// waiting-for-answer state, derived from the database alongside the
    /// session state.
    pub pending_question: bool,
    /// Why the state could not be resolved, when the service could not answer.
    pub error: Option<String>,
}

/// The agent integration state as the settings screen sees it: the stored
/// preference pair behind the Agent Integration group.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentIntegrationDto {
    /// The stored `agent_integration_enabled` preference; off by default.
    pub enabled: bool,
    /// The selected provider; OpenCode is the only implemented one today.
    pub provider: String,
}

/// The outcome of one connection test. `reason` is a stable machine code
/// (`not-running`, `invalid-registration`, `unreachable`, `auth-failed`,
/// `unsupported-version`, `service-rejected`) which the frontend maps to its
/// catalog; `version` carries the service version on success and, for an
/// unsupported version, the answer's version so the failure can name it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentConnectionDto {
    /// Whether the test succeeded.
    pub ok: bool,
    /// The service version, when the test reached one.
    pub version: Option<String>,
    /// The machine failure code, when the test failed.
    pub reason: Option<String>,
}

/// A run record of a task: the task's current session is the session of its
/// most recent `agent_runs` row, which is what the client API exchanges.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentMappingDto {
    pub task_id: i64,
    pub project_id: i64,
    pub session_id: String,
    pub directory: String,
    /// The phase status the run was dispatched from; `None` for legacy rows
    /// and follow-up-created sessions (no automatic continuation).
    pub dispatch_status: Option<String>,
}

/// The narrow context automatic continuation reads for one task: the task's
/// current fields, its project's name and whether the thread carries a pending
/// ask question. A read: it never bumps the revision.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentFollowContextDto {
    pub task: TaskDto,
    pub project_name: String,
    pub pending_question: bool,
}

/// One row of the task chat thread (`task_messages`) as the client API
/// exchanges it: the role, the optional kind, the text and the creation
/// time. `session_id` names the session a server message came from and is
/// `None` for local-only rows; `oc_message_id` never travels — the thread
/// only needs it to store.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TaskMessageDto {
    pub id: String,
    pub task_id: i64,
    pub session_id: Option<String>,
    /// `user`, `agent` or `system`.
    pub role: String,
    /// `prompt`, `reply`, `question`, `error` or `ask_question`; `None`
    /// while unset.
    pub kind: Option<String>,
    pub text: String,
    /// When an `ask_question` was answered, in milliseconds since the
    /// epoch; `None` while the question is pending and for every other
    /// kind.
    pub answered_at: Option<i64>,
    /// The creation time in milliseconds since the epoch.
    pub created_at: i64,
}

/// One session-history message as the backfill carries it: the OpenCode
/// message id — the upsert key — the role, the text (tool parts already
/// filtered out client-side) and the service's creation time.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TaskMessageHistoryDto {
    pub id: String,
    /// `user` or `agent` — the bookkeeping history types never travel.
    pub role: String,
    pub text: String,
    pub created_at: i64,
}

/// The body every failed client API call returns. The HTTP status carries the
/// failure class; the message is the domain error string unchanged, the same
/// one the corresponding application command produced before the split.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ApiErrorDto {
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_wire_shape_is_camel_case_columns_with_nested_tasks() {
        let board = BoardDto {
            columns: vec![BoardColumnDto {
                status: "propose".to_string(),
                label_key: "column.propose".to_string(),
                tasks: vec![TaskDto {
                    id: 1,
                    project_id: 2,
                    title: "Write".to_string(),
                    description: None,
                    status: "propose".to_string(),
                    position: 0,
                }],
            }],
        };
        let value = serde_json::to_value(&board).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "columns": [
                    {
                        "status": "propose",
                        "labelKey": "column.propose",
                        "tasks": [
                            {
                                "id": 1,
                                "projectId": 2,
                                "title": "Write",
                                "description": null,
                                "status": "propose",
                                "position": 0,
                            }
                        ],
                    }
                ]
            })
        );
        // No add-permission flag: the header control follows column order.
        assert!(value["columns"][0].get("canAdd").is_none());
    }

    #[test]
    fn status_rows_travel_as_camel_case_and_round_trip() {
        let status = StatusDto {
            key: "apply".to_string(),
            position: 3,
            label_key: "column.apply".to_string(),
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "key": "apply",
                "position": 3,
                "labelKey": "column.apply",
            })
        );
        let back: StatusDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, status);
    }

    #[test]
    fn attachment_metadata_travels_as_camel_case_without_content() {
        let attachment = AttachmentDto {
            id: 7,
            task_id: 3,
            mime: "image/png".to_string(),
            byte_size: 2048,
            position: 1,
            width: None,
            height: None,
        };
        let value = serde_json::to_value(&attachment).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "id": 7,
                "taskId": 3,
                "mime": "image/png",
                "byteSize": 2048,
                "position": 1,
                "width": null,
                "height": null,
            })
        );
        // No image content in any list shape: the DTO simply has no field
        // for it, so neither name can ever appear.
        assert!(value.get("data").is_none());
        assert!(value.get("content").is_none());
        let back: AttachmentDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, attachment);
    }

    #[test]
    fn the_api_error_body_keeps_the_domain_message_verbatim() {
        let body = ApiErrorDto {
            error: "task title must not be empty".to_string(),
        };
        let value = serde_json::to_value(&body).unwrap();
        assert_eq!(value, serde_json::json!({ "error": "task title must not be empty" }));
        let back: ApiErrorDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, body);
    }

    #[test]
    fn the_thread_dtos_travel_as_camel_case_and_round_trip() {
        let message = TaskMessageDto {
            id: "msg_1".to_string(),
            task_id: 3,
            session_id: Some("ses_x".to_string()),
            role: "agent".to_string(),
            kind: Some("reply".to_string()),
            text: "done".to_string(),
            answered_at: None,
            created_at: 1797344940378,
        };
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "id": "msg_1",
                "taskId": 3,
                "sessionId": "ses_x",
                "role": "agent",
                "kind": "reply",
                "text": "done",
                "answeredAt": null,
                "createdAt": 1797344940378i64,
            })
        );
        // The upsert key stays on the storage side: the DTO has no field
        // for it, so it can never travel.
        assert!(value.get("ocMessageId").is_none());
        let back: TaskMessageDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, message);

        let history = TaskMessageHistoryDto {
            id: "msg_2".to_string(),
            role: "user".to_string(),
            text: "go".to_string(),
            created_at: 1,
        };
        let value = serde_json::to_value(&history).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "id": "msg_2", "role": "user", "text": "go", "createdAt": 1 })
        );
        let back: TaskMessageHistoryDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, history);
    }

    #[test]
    fn the_agent_mapping_travels_as_camel_case_with_its_project() {
        let mapping = AgentMappingDto {
            task_id: 3,
            project_id: 7,
            session_id: "ses_1".to_string(),
            directory: "C:\\work".to_string(),
            dispatch_status: Some("propose".to_string()),
        };
        let value = serde_json::to_value(&mapping).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "taskId": 3,
                "projectId": 7,
                "sessionId": "ses_1",
                "directory": "C:\\work",
                "dispatchStatus": "propose",
            })
        );
        let back: AgentMappingDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, mapping);

        let legacy = AgentMappingDto {
            dispatch_status: None,
            ..mapping
        };
        let value = serde_json::to_value(&legacy).unwrap();
        assert_eq!(value["dispatchStatus"], serde_json::json!(null));
        let back: AgentMappingDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, legacy);
    }

    #[test]
    fn the_follow_context_travels_as_camel_case_and_round_trips() {
        let context = AgentFollowContextDto {
            task: TaskDto {
                id: 4,
                project_id: 2,
                title: "Write".to_string(),
                description: Some("Updated".to_string()),
                status: "apply".to_string(),
                position: 1,
            },
            project_name: "Garden".to_string(),
            pending_question: true,
        };
        let value = serde_json::to_value(&context).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "task": {
                    "id": 4,
                    "projectId": 2,
                    "title": "Write",
                    "description": "Updated",
                    "status": "apply",
                    "position": 1,
                },
                "projectName": "Garden",
                "pendingQuestion": true,
            })
        );
        let back: AgentFollowContextDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, context);
    }

    #[test]
    fn the_integration_dtos_travel_as_camel_case_and_round_trip() {
        let integration = AgentIntegrationDto {
            enabled: true,
            provider: "opencode".to_string(),
        };
        let value = serde_json::to_value(&integration).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "enabled": true, "provider": "opencode" })
        );
        let back: AgentIntegrationDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, integration);

        // The success shape: the version travels, the reason stays null.
        let connected = AgentConnectionDto {
            ok: true,
            version: Some("2.5.0".to_string()),
            reason: None,
        };
        let value = serde_json::to_value(&connected).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "ok": true, "version": "2.5.0", "reason": null })
        );
        let back: AgentConnectionDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, connected);

        // The failure shape: the machine code travels, the version stays
        // null unless the failure was an unsupported version.
        let failed = AgentConnectionDto {
            ok: false,
            version: None,
            reason: Some("not-running".to_string()),
        };
        let value = serde_json::to_value(&failed).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "ok": false, "version": null, "reason": "not-running" })
        );
        let back: AgentConnectionDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, failed);
    }
}
