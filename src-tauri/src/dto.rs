use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: i64,
    pub name: String,
    /// Two-character chip label, always derived from the current name.
    pub label: String,
    pub color_index: i64,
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
pub struct WeekViewDto {
    pub days: Vec<DayColumnDto>,
}
