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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoardDto {
    pub backlog: Vec<TaskDto>,
    pub todo: Vec<TaskDto>,
    pub in_progress: Vec<TaskDto>,
    pub done: Vec<TaskDto>,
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
