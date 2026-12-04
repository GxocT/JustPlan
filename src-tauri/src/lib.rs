mod config;
mod db;
mod dto;
mod migrations;
mod projects;
mod settings;
mod tasks;
mod week;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;
use tauri::{Manager, State};

use crate::config::{AppConfig, ConfigPaths};
use crate::dto::{BoardDto, DatabaseInfoDto, ProjectDto, TaskDto, WeekViewDto};

/// The live database connection and the file it belongs to. Swapped as a unit
/// when the user loads another database.
pub struct DatabaseState {
    pub conn: Connection,
    pub path: PathBuf,
}

pub struct AppState {
    db: Mutex<DatabaseState>,
    config_paths: ConfigPaths,
}

impl AppState {
    fn with_conn<T, F: FnOnce(&Connection) -> Result<T, String>>(
        &self,
        f: F,
    ) -> Result<T, String> {
        let db = self.db.lock().map_err(|e| e.to_string())?;
        f(&db.conn)
    }
}

fn database_info(db: &DatabaseState) -> Result<DatabaseInfoDto, String> {
    let directory = db
        .path
        .parent()
        .ok_or_else(|| "the database path has no parent directory".to_string())?;
    Ok(DatabaseInfoDto {
        directory: directory.display().to_string(),
        path: db.path.display().to_string(),
    })
}

/// Re-validates a candidate database file, opens it, writes the bootstrap
/// config and only then swaps the live connection. Any failure leaves the
/// current database active and untouched.
fn swap_database(
    current: &mut DatabaseState,
    config_paths: &ConfigPaths,
    path: &str,
) -> Result<DatabaseInfoDto, String> {
    let file = Path::new(path);
    if !db::validate_database(file) {
        return Err(format!("{path} is not a supported JustPlan database"));
    }
    let handle = db::open_existing(file)?;
    let config = AppConfig {
        database_path: Some(path.to_string()),
    };
    config::write_config(config_paths, &config)?;
    let info = DatabaseInfoDto {
        directory: file
            .parent()
            .ok_or_else(|| "the database path has no parent directory".to_string())?
            .display()
            .to_string(),
        path: handle.path.display().to_string(),
    };
    let previous = std::mem::replace(
        current,
        DatabaseState {
            conn: handle.conn,
            path: handle.path,
        },
    );
    drop(previous);
    Ok(info)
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
fn update_project(
    state: State<AppState>,
    id: i64,
    name: String,
    color_index: i64,
    icon_image: Option<String>,
) -> Result<ProjectDto, String> {
    state.with_conn(|conn| {
        projects::update_project(conn, id, &name, color_index, icon_image.as_deref())
    })
}

#[tauri::command]
fn read_project_image(path: String) -> Result<String, String> {
    projects::read_project_image(std::path::Path::new(&path))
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

#[tauri::command]
fn get_database_info(state: State<AppState>) -> Result<DatabaseInfoDto, String> {
    let current = state.db.lock().map_err(|e| e.to_string())?;
    database_info(&current)
}

/// Non-migrating check for the picker: invalid files are simply `false`, so
/// the UI can keep Load inactive without an error dialog.
#[tauri::command]
fn validate_database(path: String) -> bool {
    db::validate_database(Path::new(&path))
}

#[tauri::command]
fn load_database(state: State<AppState>, path: String) -> Result<DatabaseInfoDto, String> {
    let mut current = state.db.lock().map_err(|e| e.to_string())?;
    swap_database(&mut current, &state.config_paths, &path)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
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
            let config_paths = ConfigPaths::new(&exe_dir, &fallback);
            let configured = config::read_config(&config_paths).and_then(|config| config.database_path);
            // A configured database wins; if it cannot be opened the portable
            // default is used and the failure is logged, so the drive can
            // return later without losing the choice.
            let handle = match configured.as_deref() {
                Some(path) => match db::open_existing(Path::new(path)) {
                    Ok(handle) => handle,
                    Err(error) => {
                        db::log_message(
                            &fallback,
                            &format!(
                                "could not open configured database {path}: {error}; using the portable database"
                            ),
                        );
                        db::open_database(&primary, &fallback)?
                    }
                },
                None => db::open_database(&primary, &fallback)?,
            };
            app.manage(AppState {
                db: Mutex::new(DatabaseState {
                    conn: handle.conn,
                    path: handle.path,
                }),
                config_paths,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_projects,
            add_project,
            update_project,
            read_project_image,
            delete_project,
            add_task,
            update_task,
            delete_task,
            get_board,
            move_task,
            get_week_view,
            get_setting,
            set_setting,
            get_database_info,
            validate_database,
            load_database
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{CURRENT_SCHEMA_VERSION, current_version, open_database, temp_dir};
    use std::fs;

    fn opened_state(dir: &Path) -> DatabaseState {
        let handle = open_database(dir, dir).unwrap();
        DatabaseState {
            conn: handle.conn,
            path: handle.path,
        }
    }

    #[test]
    fn switching_between_two_databases_uses_and_reports_the_new_one() {
        let root = temp_dir("swap-two");
        let first = root.join("first");
        let second = root.join("second");
        let mut current = opened_state(&first);
        // Create the second database separately and close it before the switch.
        drop(open_database(&second, &second).unwrap());
        let config = ConfigPaths::new(&root.join("config"), &root.join("config-app"));
        let second_file = second.join(db::DB_FILE_NAME);
        let second_file_text = second_file.to_string_lossy().to_string();

        let info = swap_database(&mut current, &config, &second_file_text).unwrap();

        assert_eq!(info.directory, second.display().to_string());
        assert_eq!(info.path, second_file_text);
        assert_eq!(current.path, second_file);
        assert_eq!(
            current_version(&current.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            config::read_config(&config).unwrap().database_path,
            Some(second_file_text)
        );
    }

    #[test]
    fn a_switch_accepts_a_renamed_database_file() {
        let root = temp_dir("swap-renamed");
        let first = root.join("first");
        let mut current = opened_state(&first);
        let moved = root.join("archive").join("my plan.sqlite");
        drop(open_database(&root.join("archive"), &root.join("archive")).unwrap());
        fs::rename(
            root.join("archive").join(db::DB_FILE_NAME),
            &moved,
        )
        .unwrap();
        let config = ConfigPaths::new(&root.join("config"), &root.join("config-app"));
        let moved_text = moved.to_string_lossy().to_string();

        let info = swap_database(&mut current, &config, &moved_text).unwrap();

        assert_eq!(info.path, moved_text);
        assert_eq!(current.path, moved);
    }

    #[test]
    fn a_failed_switch_keeps_the_current_database_and_the_config() {
        let root = temp_dir("swap-abort");
        let first = root.join("first");
        let initial = opened_state(&first);
        let original_path = initial.path.clone();
        let mut current = initial;
        let config = ConfigPaths::new(&root.join("config"), &root.join("config-app"));
        let missing = root
            .join("missing")
            .join(db::DB_FILE_NAME)
            .to_string_lossy()
            .to_string();

        let error = swap_database(&mut current, &config, &missing).unwrap_err();

        assert!(!error.is_empty());
        assert_eq!(current.path, original_path);
        assert_eq!(
            current_version(&current.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        assert!(config::read_config(&config).is_none());
    }

    #[test]
    fn database_info_reports_the_active_directory_and_file() {
        let root = temp_dir("database-info");
        let state = opened_state(&root.join("data"));

        let info = database_info(&state).unwrap();

        assert_eq!(info.directory, root.join("data").display().to_string());
        assert_eq!(
            info.path,
            root.join("data").join(db::DB_FILE_NAME).display().to_string()
        );
    }

    #[test]
    fn a_switch_is_aborted_when_the_bootstrap_config_cannot_be_written() {
        let root = temp_dir("swap-config-failure");
        let first = root.join("first");
        let second = root.join("second");
        let initial = opened_state(&first);
        let original_path = initial.path.clone();
        let mut current = initial;
        drop(open_database(&second, &second).unwrap());

        std::fs::write(root.join("config"), b"not a directory").unwrap();
        std::fs::write(root.join("config-app"), b"not a directory").unwrap();
        let config = ConfigPaths {
            primary: root.join("config").join(crate::config::CONFIG_FILE_NAME),
            fallback: root
                .join("config-app")
                .join(crate::config::CONFIG_FILE_NAME),
        };
        let second_file_text = second
            .join(db::DB_FILE_NAME)
            .to_string_lossy()
            .to_string();

        let error = swap_database(&mut current, &config, &second_file_text).unwrap_err();

        assert!(error.contains("config"), "unexpected error: {error}");
        assert_eq!(current.path, original_path);
        assert_eq!(
            current_version(&current.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
    }
}
