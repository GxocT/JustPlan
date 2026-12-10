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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeekTaskDto {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DayColumnDto {
    /// ISO date (yyyy-mm-dd) of this day column.
    pub date: String,
    pub tasks: Vec<WeekTaskDto>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseInfoDto {
    /// Directory containing the active `planner.db`.
    pub directory: String,
    /// Full path of the active database file.
    pub path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeekViewDto {
    pub days: Vec<DayColumnDto>,
}

/// The MCP listener state as the settings screen sees it. `error` carries a
/// bind failure as a normal outcome: the switch stays consistent because
/// `enabled` and `running` are already false.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusDto {
    /// The stored `mcp.enabled` preference.
    pub enabled: bool,
    /// The stored `mcp.port`, default 47821.
    pub port: u16,
    /// Whether the listener is currently bound.
    pub running: bool,
    /// The endpoint URL shown in settings, e.g. `http://127.0.0.1:47821/mcp`.
    pub endpoint: String,
    /// The last bind failure message, when there is one.
    pub error: Option<String>,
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
    /// Why the state could not be resolved, when the service could not answer.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_wire_shape_is_camel_case_columns_with_nested_tasks() {
        let board = BoardDto {
            columns: vec![BoardColumnDto {
                status: "todo".to_string(),
                label_key: "column.todo".to_string(),
                tasks: vec![TaskDto {
                    id: 1,
                    project_id: 2,
                    title: "Write".to_string(),
                    description: None,
                    status: "todo".to_string(),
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
                        "status": "todo",
                        "labelKey": "column.todo",
                        "tasks": [
                            {
                                "id": 1,
                                "projectId": 2,
                                "title": "Write",
                                "description": null,
                                "status": "todo",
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
            key: "in_progress".to_string(),
            position: 2,
            label_key: "column.inProgress".to_string(),
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "key": "in_progress",
                "position": 2,
                "labelKey": "column.inProgress",
            })
        );
        let back: StatusDto = serde_json::from_value(value).unwrap();
        assert_eq!(back, status);
    }
}
