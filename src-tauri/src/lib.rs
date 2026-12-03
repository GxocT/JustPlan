mod db;
mod dto;
mod migrations;
mod projects;
mod settings;
mod tasks;
mod week;

use std::sync::Mutex;

use rusqlite::Connection;
use tauri::{Manager, State};

use crate::dto::{BoardDto, ProjectDto, TaskDto, WeekViewDto};

pub struct AppState {
    conn: Mutex<Connection>,
}

impl AppState {
    fn with_conn<T, F: FnOnce(&Connection) -> Result<T, String>>(
        &self,
        f: F,
    ) -> Result<T, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        f(&conn)
    }
}

#[tauri::command]
fn list_projects(state: State<AppState>) -> Result<Vec<ProjectDto>, String> {
    state.with_conn(projects::list_projects)
}

#[tauri::command]
fn add_project(state: State<AppState>, name: String) -> Result<ProjectDto, String> {
    state.with_conn(|conn| projects::add_project(conn, &name))
}

#[tauri::command]
fn rename_project(state: State<AppState>, id: i64, name: String) -> Result<ProjectDto, String> {
    state.with_conn(|conn| projects::rename_project(conn, id, &name))
}

#[tauri::command]
fn delete_project(state: State<AppState>, id: i64) -> Result<(), String> {
    state.with_conn(|conn| projects::delete_project(conn, id))
}

#[tauri::command]
fn add_task(
    state: State<AppState>,
    project_id: i64,
    status: String,
    title: String,
    description: String,
) -> Result<TaskDto, String> {
    state.with_conn(|conn| tasks::add_task(conn, project_id, &status, &title, &description))
}

#[tauri::command]
fn update_task(
    state: State<AppState>,
    id: i64,
    title: String,
    description: String,
) -> Result<TaskDto, String> {
    state.with_conn(|conn| tasks::update_task(conn, id, &title, &description))
}

#[tauri::command]
fn delete_task(state: State<AppState>, id: i64) -> Result<(), String> {
    state.with_conn(|conn| tasks::delete_task(conn, id))
}

#[tauri::command]
fn get_board(state: State<AppState>, project_id: i64) -> Result<BoardDto, String> {
    state.with_conn(|conn| tasks::get_board(conn, project_id))
}

#[tauri::command]
fn move_task(
    state: State<AppState>,
    task_id: i64,
    target_status: String,
    target_index: i64,
) -> Result<TaskDto, String> {
    state.with_conn(|conn| tasks::move_task(conn, task_id, &target_status, target_index))
}

#[tauri::command]
fn get_week_view(state: State<AppState>) -> Result<WeekViewDto, String> {
    state.with_conn(week::get_week_view)
}

#[tauri::command]
fn get_setting(state: State<AppState>, key: String) -> Result<Option<String>, String> {
    state.with_conn(|conn| settings::get_setting(conn, &key))
}

#[tauri::command]
fn set_setting(state: State<AppState>, key: String, value: String) -> Result<(), String> {
    state.with_conn(|conn| settings::set_setting(conn, &key, &value))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            // Portable first: `data\planner.db` next to the executable; fall
            // back to the OS app-data directory when it is not writable.
            let exe_dir = std::env::current_exe()?
                .parent()
                .ok_or("could not resolve the executable directory")?
                .to_path_buf();
            let primary = exe_dir.join("data");
            let fallback = app.path().app_data_dir()?;
            let handle = db::open_database(&primary, &fallback)?;
            app.manage(AppState {
                conn: Mutex::new(handle.conn),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            add_project,
            rename_project,
            delete_project,
            add_task,
            update_task,
            delete_task,
            get_board,
            move_task,
            get_week_view,
            get_setting,
            set_setting
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
