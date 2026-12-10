mod agent_dispatch;
mod config;
mod db;
mod dto;
mod mcp;
mod mcp_justplan;
mod mcp_tools;
mod migrations;
mod opencode;
mod projects;
mod settings;
mod tasks;
mod week;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;
use tauri::{AppHandle, Manager, State};

use crate::config::{AppConfig, ConfigPaths};
use crate::dto::{
    AgentConnectionDto, AgentIntegrationDto, AgentStatusDto, BoardDto, DatabaseInfoDto,
    McpStatusDto, ProjectDto, StatusDto, TaskDto, WeekViewDto,
};
use crate::mcp::McpRuntime;
use crate::opencode::events::EventHandle;

/// The live database connection and the file it belongs to. Swapped as a unit
/// when the user loads another database.
pub struct DatabaseState {
    pub conn: Connection,
    pub path: PathBuf,
}

pub struct AppState {
    db: Mutex<DatabaseState>,
    config_paths: ConfigPaths,
    /// The single-flight registry for agent dispatches: one dispatch in
    /// flight per task, so a double activation cannot send two prompts.
    agent_in_flight: agent_dispatch::InFlight,
}

impl AppState {
    /// Runs `f` with the live connection under the database mutex. `pub(crate)`
    /// so the MCP adapter can share the same serialization point as the
    /// Tauri commands.
    pub(crate) fn with_conn<T, F: FnOnce(&Connection) -> Result<T, String>>(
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
    workdir: Option<String>,
) -> Result<ProjectDto, String> {
    state.with_conn(|conn| {
        projects::update_project(
            conn,
            id,
            &name,
            color_index,
            icon_image.as_deref(),
            workdir.as_deref(),
        )
    })
}

#[tauri::command]
fn read_project_image(path: String) -> Result<String, String> {
    projects::read_project_image(std::path::Path::new(&path))
}

#[tauri::command]
fn delete_project(state: State<AppState>, id: i64) -> Result<(), String> {
    // Interrupt the project's active runs before the cascade takes the
    // tasks and their mappings away; best-effort — no registration means
    // nothing to interrupt.
    let registration = crate::opencode::service::registration_path().ok();
    state.with_conn(|conn| {
        if let Some(path) = registration.as_deref() {
            agent_dispatch::before_project_delete(conn, path, id);
        }
        projects::delete_project(conn, id)
    })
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
    // Interrupt the task's active run before the delete cascades its
    // mapping away; best-effort — no registration means nothing to interrupt.
    let registration = crate::opencode::service::registration_path().ok();
    state.with_conn(|conn| {
        if let Some(path) = registration.as_deref() {
            agent_dispatch::before_task_delete(conn, path, id);
        }
        tasks::delete_task(conn, id)
    })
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

// Status creation has no screen yet; the command exists so a future one
// receives the database rejection unchanged. No caller in the app today.
#[tauri::command]
fn status_create(
    state: State<AppState>,
    key: String,
    position: i64,
    label_key: String,
) -> Result<StatusDto, String> {
    state.with_conn(|conn| tasks::add_status(conn, &key, position, &label_key))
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

#[tauri::command]
fn mcp_status(state: State<AppState>, runtime: State<McpRuntime>) -> Result<McpStatusDto, String> {
    mcp_justplan::mcp_status(&state, &runtime, None)
}

#[tauri::command]
fn mcp_set_enabled(
    app: AppHandle,
    state: State<AppState>,
    runtime: State<McpRuntime>,
    enabled: bool,
) -> Result<McpStatusDto, String> {
    let handler = mcp_justplan::shared_handler(&app);
    mcp_justplan::set_mcp_enabled(&state, &runtime, handler, enabled)
}

#[tauri::command]
fn mcp_set_port(
    app: AppHandle,
    state: State<AppState>,
    runtime: State<McpRuntime>,
    port: u16,
) -> Result<McpStatusDto, String> {
    let handler = mcp_justplan::shared_handler(&app);
    mcp_justplan::set_mcp_port(&state, &runtime, handler, port)
}

/// The agent integration state: the stored preference pair the settings
/// screen renders.
#[tauri::command]
fn agent_integration_status(state: State<AppState>) -> Result<AgentIntegrationDto, String> {
    state.with_conn(|conn| {
        let (enabled, provider) = agent_dispatch::read_integration(conn)?;
        Ok(AgentIntegrationDto { enabled, provider })
    })
}

/// Persists the integration switch and syncs the event pipeline with it
/// (design D4): turning it on spawns the pipeline when none runs, turning it
/// off stops it. No interrupt is sent either way — sessions already running
/// on the provider keep running untracked until the switch is back on.
#[tauri::command]
fn agent_set_integration_enabled(
    app: AppHandle,
    state: State<AppState>,
    pipeline: State<Mutex<Option<EventHandle>>>,
    enabled: bool,
) -> Result<AgentIntegrationDto, String> {
    state.with_conn(|conn| agent_dispatch::set_integration_enabled(conn, enabled))?;
    let mut slot = pipeline.lock().map_err(|e| e.to_string())?;
    agent_dispatch::sync_pipeline_slot(&mut slot, enabled, || {
        agent_dispatch::spawn_event_pipeline(app.clone())
    });
    state.with_conn(|conn| {
        let (enabled, provider) = agent_dispatch::read_integration(conn)?;
        Ok(AgentIntegrationDto { enabled, provider })
    })
}

/// Persists the selected provider. The selector offers the implemented
/// providers only; the value is stored as chosen and used for dispatch,
/// connection test and status.
#[tauri::command]
fn agent_set_provider(
    state: State<AppState>,
    provider: String,
) -> Result<AgentIntegrationDto, String> {
    state.with_conn(|conn| {
        agent_dispatch::set_provider(conn, &provider)?;
        let (enabled, provider) = agent_dispatch::read_integration(conn)?;
        Ok(AgentIntegrationDto { enabled, provider })
    })
}

/// Runs the one-shot connection test for the selected provider and reports
/// the outcome as machine codes; the frontend maps them to its catalog
/// (design D5). The registration is re-read fresh per test, and the test
/// never starts, stops or supervises the provider (spec). The test is
/// deliberately not gated on the switch — testing is how the integration
/// gets turned on (design D3) — but the provider check runs first, and the
/// registration is not resolved: a missing registration is a reportable test
/// outcome (`not-running`), not a command failure.
#[tauri::command]
fn agent_test_connection(state: State<AppState>) -> Result<AgentConnectionDto, String> {
    state.with_conn(agent_dispatch::require_supported_provider)?;
    Ok(agent_dispatch::connection_result(
        crate::opencode::service::verify(),
    ))
}

/// Dispatches a task into its OpenCode session: the frontend renders the
/// prompt and sends the text; the backend owns the session lifecycle and the
/// mapping. The board column is never moved by the outcome. Refused while
/// the integration is off or the provider is unimplemented (design D3).
#[tauri::command]
fn agent_dispatch(
    state: State<AppState>,
    task_id: i64,
    prompt_text: String,
) -> Result<(), String> {
    state.with_conn(|conn| {
        agent_dispatch::gated_call(
            conn,
            || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
            |conn, registration| {
                agent_dispatch::dispatch(
                    conn,
                    registration,
                    task_id,
                    &prompt_text,
                    &state.agent_in_flight,
                )
            },
        )
    })
}

/// Interrupts the running session of a task; the task stays in its column.
/// Refused while the integration is off or the provider is unimplemented
/// (design D3).
#[tauri::command]
fn agent_interrupt(state: State<AppState>, task_id: i64) -> Result<(), String> {
    state.with_conn(|conn| {
        agent_dispatch::gated_call(
            conn,
            || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
            |conn, registration| agent_dispatch::interrupt(conn, registration, task_id),
        )
    })
}

/// Sends the user's decision for one of a task's pending permission requests.
/// A request already resolved elsewhere resolves silently — stale, not an
/// error — and the status resync tells the card what happened. Refused while
/// the integration is off or the provider is unimplemented (design D3).
#[tauri::command]
fn agent_reply_permission(
    state: State<AppState>,
    task_id: i64,
    request_id: String,
    allow: bool,
) -> Result<(), String> {
    state.with_conn(|conn| {
        agent_dispatch::gated_call(
            conn,
            || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
            |conn, registration| {
                agent_dispatch::reply_permission(conn, registration, task_id, &request_id, allow)
            },
        )
    })
}

/// Resolves every mapped task's current agent state from the service — the
/// resync source after a restart or a connection gap. Refused while the
/// integration is off or the provider is unimplemented (design D3).
#[tauri::command]
fn agent_statuses(state: State<AppState>) -> Result<Vec<AgentStatusDto>, String> {
    state.with_conn(|conn| {
        agent_dispatch::gated_call(
            conn,
            || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
            |conn, registration| agent_dispatch::agent_statuses(conn, registration),
        )
    })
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
                agent_in_flight: Mutex::new(HashSet::new()),
            });
            // MCP lifecycle: the runtime is managed state; an enabled
            // preference starts the listener now, and a bind failure is
            // logged and persisted as disabled so the next launch does not
            // retry a broken port silently.
            app.manage(McpRuntime::new());
            let state = app.state::<AppState>();
            let (enabled, port) = mcp_justplan::read_mcp_settings(&state)?;
            if enabled {
                let runtime = app.state::<McpRuntime>();
                if let Err(error) = runtime.start(
                    &mcp_justplan::server_config(port),
                    mcp_justplan::shared_handler(&app.handle().clone()),
                ) {
                    db::log_message(
                        &fallback,
                        &format!("could not start the MCP listener on port {port}: {error}"),
                    );
                    let _ = mcp_justplan::persist_mcp_disabled(&state);
                }
            }
            // The agent event pipeline (design D4): it runs only while the
            // integration is enabled — the stored preference spawns it at
            // startup, the switch spawns and stops it while the app runs.
            // The managed slot holds the stop handle; with no registration
            // the pipeline stays idle and the commands keep working.
            app.manage(Mutex::new(None::<EventHandle>));
            let (integration_enabled, _) = state.with_conn(agent_dispatch::read_integration)?;
            let pipeline_state = app.state::<Mutex<Option<EventHandle>>>();
            let mut pipeline = pipeline_state.lock().map_err(|e| e.to_string())?;
            agent_dispatch::sync_pipeline_slot(&mut pipeline, integration_enabled, || {
                agent_dispatch::spawn_event_pipeline(app.handle().clone())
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
            status_create,
            get_week_view,
            get_setting,
            set_setting,
            get_database_info,
            validate_database,
            load_database,
            mcp_status,
            mcp_set_enabled,
            mcp_set_port,
            agent_dispatch,
            agent_interrupt,
            agent_reply_permission,
            agent_statuses,
            agent_integration_status,
            agent_set_integration_enabled,
            agent_set_provider,
            agent_test_connection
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
        fs::rename(root.join("archive").join(db::DB_FILE_NAME), &moved).unwrap();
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
            root.join("data")
                .join(db::DB_FILE_NAME)
                .display()
                .to_string()
        );
    }

    /// The `status_create` command body: the same `with_conn` composition
    /// the registered command runs. `State` cannot be built outside the
    /// Tauri runtime, so the composition is what the test covers.
    #[test]
    fn status_create_stores_the_row_and_surfaces_the_database_rejection() {
        let state = mcp_test_state("status-create");
        let created = state
            .with_conn(|conn| tasks::add_status(conn, "review", 4, "column.review"))
            .unwrap();
        assert_eq!(created.key, "review");
        assert_eq!(created.position, 4);
        assert_eq!(created.label_key, "column.review");

        // The capacity trigger is the only authority: insert until it
        // rejects, and the rejection is the database message, unchanged.
        let seeded = state.with_conn(tasks::list_statuses).unwrap().len();
        let mut inserted = 0;
        let mut rejection = None;
        let mut rejected_key = String::new();
        for index in 0..64 {
            rejected_key = format!("extra-{index}");
            match state
                .with_conn(|conn| tasks::add_status(conn, &rejected_key, index, "column.extra"))
            {
                Ok(_) => inserted += 1,
                Err(error) => {
                    rejection = Some(error);
                    break;
                }
            }
        }
        let error = rejection.expect("the capacity trigger must reject an insert past the limit");
        assert!(
            error.contains("status limit reached"),
            "unexpected error: {error}"
        );
        let statuses = state.with_conn(tasks::list_statuses).unwrap();
        assert_eq!(statuses.len(), seeded + inserted);
        assert!(statuses.iter().all(|status| status.key != rejected_key));
    }

    #[test]
    fn the_generic_mcp_module_stays_free_of_application_and_host_dependencies() {
        // Match import paths and the host handle type, not bare words, so
        // comments explaining the boundary stay legal.
        let forbidden = [
            "use tauri",
            "use rusqlite",
            "use rand",
            "use chrono",
            "use crate::projects",
            "use crate::tasks",
            "use crate::dto",
            "AppHandle",
        ];
        let files = [
            ("mcp/mod.rs", include_str!("mcp/mod.rs")),
            ("mcp/protocol.rs", include_str!("mcp/protocol.rs")),
            ("mcp/http.rs", include_str!("mcp/http.rs")),
            ("mcp/runtime.rs", include_str!("mcp/runtime.rs")),
        ];
        for (file, source) in files {
            for token in forbidden {
                assert!(
                    !source.contains(token),
                    "{file} must not contain {token:?}: the mcp/ module is the \
                     future crate root and only imports std and serde_json"
                );
            }
        }
    }

    #[test]
    fn the_opencode_module_stays_free_of_application_and_host_dependencies() {
        // Same guard as the mcp module: match import paths and the host
        // handle type, so doc comments explaining the boundary stay legal.
        let forbidden = [
            "use tauri",
            "use rusqlite",
            "use chrono",
            "use crate::agent_dispatch",
            "use crate::db",
            "use crate::dto",
            "use crate::projects",
            "use crate::settings",
            "use crate::tasks",
            "AppHandle",
        ];
        let files = [
            ("opencode/mod.rs", include_str!("opencode/mod.rs")),
            ("opencode/http.rs", include_str!("opencode/http.rs")),
            ("opencode/service.rs", include_str!("opencode/service.rs")),
            ("opencode/client.rs", include_str!("opencode/client.rs")),
            ("opencode/events.rs", include_str!("opencode/events.rs")),
            ("opencode/testutil.rs", include_str!("opencode/testutil.rs")),
        ];
        for (file, source) in files {
            for token in forbidden {
                assert!(
                    !source.contains(token),
                    "{file} must not contain {token:?}: the opencode/ module \
                     is a pure client and only imports std and serde_json"
                );
            }
        }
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
        let second_file_text = second.join(db::DB_FILE_NAME).to_string_lossy().to_string();

        let error = swap_database(&mut current, &config, &second_file_text).unwrap_err();

        assert!(error.contains("config"), "unexpected error: {error}");
        assert_eq!(current.path, original_path);
        assert_eq!(
            current_version(&current.conn).unwrap(),
            CURRENT_SCHEMA_VERSION
        );
    }

    // ---- MCP settings and lifecycle (task 5.3) ----

    /// An `AppState` over a fresh temporary database, with config paths that
    /// point into the same temp root.
    fn mcp_test_state(tag: &str) -> AppState {
        let root = temp_dir(tag);
        let handle = open_database(&root, &root).unwrap();
        AppState {
            db: Mutex::new(DatabaseState {
                conn: handle.conn,
                path: handle.path,
            }),
            config_paths: ConfigPaths::new(&root.join("config"), &root.join("config-app")),
            agent_in_flight: Mutex::new(HashSet::new()),
        }
    }

    /// A handler that accepts everything; the lifecycle tests never call it.
    struct AcceptAll;

    impl crate::mcp::ToolHandler for AcceptAll {
        fn list_tools(
            &self,
            _ctx: &crate::mcp::RequestContext,
        ) -> Result<Vec<crate::mcp::ToolDefinition>, crate::mcp::ToolFailure> {
            Ok(vec![])
        }

        fn call_tool(
            &self,
            _name: &str,
            _arguments: &serde_json::Value,
            _ctx: &crate::mcp::RequestContext,
        ) -> Result<crate::mcp::ToolOutput, crate::mcp::ToolFailure> {
            Ok(crate::mcp::ToolOutput {
                value: serde_json::json!({}),
            })
        }
    }

    fn handler() -> std::sync::Arc<dyn crate::mcp::ToolHandler> {
        std::sync::Arc::new(AcceptAll)
    }

    /// A port that is free at this moment: bind, read, drop.
    fn free_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        port
    }

    #[test]
    fn mcp_defaults_to_disabled_on_the_default_port() {
        let state = mcp_test_state("mcp-defaults");
        let runtime = McpRuntime::new();

        let (enabled, port) = mcp_justplan::read_mcp_settings(&state).unwrap();
        assert!(!enabled);
        assert_eq!(port, 47821);

        let status = mcp_justplan::mcp_status(&state, &runtime, None).unwrap();
        assert!(!status.enabled);
        assert_eq!(status.port, 47821);
        assert!(!status.running);
        assert_eq!(status.endpoint, "http://127.0.0.1:47821/mcp");
        assert_eq!(status.error, None);
    }

    #[test]
    fn enabling_and_disabling_persist_the_preference_and_the_listener() {
        let state = mcp_test_state("mcp-toggle");
        let runtime = McpRuntime::new();
        let port = free_port();
        state
            .with_conn(|conn| settings::set_setting(conn, "mcp.port", &port.to_string()))
            .unwrap();

        let status = mcp_justplan::set_mcp_enabled(&state, &runtime, handler(), true).unwrap();
        assert!(status.enabled);
        assert!(status.running);
        assert_eq!(status.port, port);
        assert_eq!(status.error, None);
        assert_eq!(
            state
                .with_conn(|conn| settings::get_setting(conn, "mcp.enabled"))
                .unwrap()
                .as_deref(),
            Some("1")
        );

        let status = mcp_justplan::set_mcp_enabled(&state, &runtime, handler(), false).unwrap();
        assert!(!status.enabled);
        assert!(!status.running);
        assert_eq!(
            state
                .with_conn(|conn| settings::get_setting(conn, "mcp.enabled"))
                .unwrap()
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn a_busy_port_leaves_mcp_disabled_with_an_inline_error() {
        let state = mcp_test_state("mcp-busy");
        let runtime = McpRuntime::new();
        // Hold the port so the synchronous bind must fail.
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = blocker.local_addr().unwrap().port();
        state
            .with_conn(|conn| settings::set_setting(conn, "mcp.port", &port.to_string()))
            .unwrap();

        let status = mcp_justplan::set_mcp_enabled(&state, &runtime, handler(), true).unwrap();
        assert!(!status.enabled);
        assert!(!status.running);
        assert!(status.error.is_some());
        // The preference is switched off so the next launch does not retry.
        assert_eq!(
            state
                .with_conn(|conn| settings::get_setting(conn, "mcp.enabled"))
                .unwrap()
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn a_port_change_while_enabled_restarts_the_listener_on_the_new_port() {
        let state = mcp_test_state("mcp-port-change");
        let runtime = McpRuntime::new();
        let first = free_port();
        let second = free_port();
        state
            .with_conn(|conn| settings::set_setting(conn, "mcp.port", &first.to_string()))
            .unwrap();
        mcp_justplan::set_mcp_enabled(&state, &runtime, handler(), true).unwrap();
        assert_eq!(runtime.addr().unwrap().port(), first);

        let status = mcp_justplan::set_mcp_port(&state, &runtime, handler(), second).unwrap();
        assert!(status.enabled);
        assert!(status.running);
        assert_eq!(status.port, second);
        assert_eq!(status.endpoint, format!("http://127.0.0.1:{second}/mcp"));
        assert_eq!(runtime.addr().unwrap().port(), second);
        // The old port is free again.
        let rebound = std::net::TcpListener::bind(("127.0.0.1", first));
        assert!(rebound.is_ok());

        runtime.stop();
    }

    #[test]
    fn a_port_change_while_disabled_only_persists_the_value() {
        let state = mcp_test_state("mcp-port-disabled");
        let runtime = McpRuntime::new();
        let port = free_port();

        let status = mcp_justplan::set_mcp_port(&state, &runtime, handler(), port).unwrap();
        assert!(!status.enabled);
        assert!(!status.running);
        assert_eq!(status.port, port);
        assert!(!runtime.is_running());
        // A port below the registered range is refused.
        assert!(mcp_justplan::set_mcp_port(&state, &runtime, handler(), 80).is_err());
    }

    // ---- End-to-end agent session over HTTP (task 7.1) ----

    /// A handler over a temporary database that records every reported
    /// change; it stands in for the Tauri adapter without an `AppHandle`.
    struct RecordingHandler {
        conn: Mutex<rusqlite::Connection>,
        changes: Mutex<Vec<crate::mcp_tools::Change>>,
    }

    impl crate::mcp::ToolHandler for RecordingHandler {
        fn list_tools(
            &self,
            _ctx: &crate::mcp::RequestContext,
        ) -> Result<Vec<crate::mcp::ToolDefinition>, crate::mcp::ToolFailure> {
            let conn = self.conn.lock().map_err(|e| crate::mcp::ToolFailure {
                message: e.to_string(),
            })?;
            let statuses = crate::tasks::list_statuses(&conn)
                .map_err(|message| crate::mcp::ToolFailure { message })?;
            Ok(crate::mcp_tools::catalog(&statuses))
        }

        fn call_tool(
            &self,
            name: &str,
            arguments: &serde_json::Value,
            _ctx: &crate::mcp::RequestContext,
        ) -> Result<crate::mcp::ToolOutput, crate::mcp::ToolFailure> {
            let conn = self.conn.lock().map_err(|e| crate::mcp::ToolFailure {
                message: e.to_string(),
            })?;
            let (value, change) = crate::mcp_tools::dispatch(&conn, name, arguments)
                .map_err(|message| crate::mcp::ToolFailure { message })?;
            drop(conn);
            if let Some(change) = change {
                self.changes.lock().unwrap().push(change);
            }
            Ok(crate::mcp::ToolOutput { value })
        }
    }

    /// The per-request `_meta` the 2026-07-28 wire format carries inside
    /// `params` (this is where real clients such as the OpenCode SDK put it).
    fn mcp_meta() -> serde_json::Value {
        serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        })
    }

    /// One MCP request over a real socket with an explicit `params` object;
    /// returns the status line and the parsed JSON body.
    fn mcp_params_round_trip(
        addr: std::net::SocketAddr,
        method: &str,
        params: serde_json::Value,
        method_header_override: Option<&str>,
    ) -> (String, serde_json::Value) {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let raw_body = serde_json::to_string(&body).unwrap();
        let mut raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\
             MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {}\r\n",
            raw_body.len(),
            method_header_override.unwrap_or(method),
        );
        if let Some(name) = params["name"].as_str() {
            raw.push_str(&format!("Mcp-Name: {name}\r\n"));
        }
        raw.push_str(&format!("\r\n{raw_body}"));

        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, payload) = response.split_once("\r\n\r\n").unwrap();
        (
            head.lines().next().unwrap().to_string(),
            serde_json::from_str(payload).unwrap(),
        )
    }

    /// One MCP request over a real socket; returns the status line and the
    /// parsed JSON body. `method_header_override` desynchronizes the
    /// `Mcp-Method` header from the request method.
    fn mcp_round_trip(
        addr: std::net::SocketAddr,
        method: &str,
        tool: Option<(&str, serde_json::Value)>,
        method_header_override: Option<&str>,
    ) -> (String, serde_json::Value) {
        let params = match &tool {
            Some((name, arguments)) => serde_json::json!({
                "name": name,
                "arguments": arguments,
                "_meta": mcp_meta(),
            }),
            None => serde_json::json!({ "_meta": mcp_meta() }),
        };
        mcp_params_round_trip(addr, method, params, method_header_override)
    }

    #[test]
    fn a_full_agent_session_runs_over_http_against_a_temporary_database() {
        let root = temp_dir("mcp-integration");
        let handle = open_database(&root, &root).unwrap();
        let handler = std::sync::Arc::new(RecordingHandler {
            conn: Mutex::new(handle.conn),
            changes: Mutex::new(vec![]),
        });
        let runtime = McpRuntime::new();
        let addr = runtime
            .start(
                &crate::mcp::ServerConfig {
                    port: 0,
                    server_name: "justplan-test".to_string(),
                    server_version: "0.0.0".to_string(),
                    instructions: Some(crate::mcp_justplan::INSTRUCTIONS.to_string()),
                },
                handler.clone(),
            )
            .expect("the ephemeral bind must succeed");

        // server/discover announces the revision and the identity.
        let (status, body) = mcp_round_trip(addr, "server/discover", None, None);
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let result = &body["result"];
        assert_eq!(result["resultType"], serde_json::json!("complete"));
        assert_eq!(
            result["supportedVersions"][0],
            serde_json::json!("2026-07-28")
        );
        // Identity is `_meta`-only; no top-level `serverInfo` field.
        assert!(result.get("serverInfo").is_none());
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            serde_json::json!("justplan-test")
        );
        // The guidance the model reads: terse, and naming the application.
        let instructions = result["instructions"].as_str().unwrap();
        assert!(
            instructions.split_whitespace().count() <= 60,
            "the instructions run to {} words",
            instructions.split_whitespace().count()
        );
        assert!(instructions.contains("JustPlan"));

        // tools/list reports the ten-tool catalog in its stable order.
        let (status, body) = mcp_round_trip(addr, "tools/list", None, None);
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let tools = body["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 10);
        assert_eq!(tools[0]["name"], serde_json::json!("project_list"));
        assert_eq!(tools[9]["name"], serde_json::json!("task_delete"));
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert!(
                tool["title"]
                    .as_str()
                    .is_some_and(|title| !title.is_empty()),
                "{name} has no title"
            );
            assert_eq!(
                tool["outputSchema"]["type"],
                serde_json::json!("object"),
                "{name} declares no output schema"
            );
            let annotations = &tool["annotations"];
            assert_eq!(
                annotations["openWorldHint"],
                serde_json::json!(false),
                "{name} is not closed-world"
            );
            assert_eq!(
                annotations["readOnlyHint"].as_bool().unwrap(),
                name.ends_with("_list"),
                "{name} read-only hint"
            );
            assert_eq!(
                annotations["destructiveHint"].as_bool().unwrap_or(false),
                name.ends_with("_delete"),
                "{name} destructive hint"
            );
        }

        // A pagination cursor is refused: the catalog never paginates.
        for cursor in [serde_json::json!("page-2"), serde_json::Value::Null] {
            let (status, body) = mcp_params_round_trip(
                addr,
                "tools/list",
                serde_json::json!({ "cursor": cursor, "_meta": mcp_meta() }),
                None,
            );
            assert!(status.starts_with("HTTP/1.1 400"), "{status}");
            assert_eq!(body["error"]["code"], serde_json::json!(-32602));
        }

        // project_create
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some((
                "project_create",
                serde_json::json!({ "name": "Integration" }),
            )),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(body["result"]["isError"], serde_json::json!(false));
        let project_id = body["result"]["structuredContent"]["id"].as_i64().unwrap();
        assert_eq!(
            body["result"]["structuredContent"]["has_image"],
            serde_json::json!(false)
        );

        // task_create into To-Do
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some((
                "task_create",
                serde_json::json!({
                    "project_id": project_id,
                    "status": "todo",
                    "title": "Session task",
                    "description": "End to end",
                }),
            )),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let task_id = body["result"]["structuredContent"]["id"].as_i64().unwrap();
        assert_eq!(
            body["result"]["structuredContent"]["status"],
            serde_json::json!("todo")
        );

        // task_move into Backlog
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some((
                "task_move",
                serde_json::json!({ "task_id": task_id, "status": "backlog", "index": 0 }),
            )),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(
            body["result"]["structuredContent"]["status"],
            serde_json::json!("backlog")
        );

        // task_list shows the board: the project id and the columns in
        // table order; the task sits in Backlog, To-Do is empty.
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some(("task_list", serde_json::json!({ "project_id": project_id }))),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let board = &body["result"]["structuredContent"];
        assert_eq!(board["project_id"], serde_json::json!(project_id));
        let columns = board["columns"].as_array().unwrap();
        let keys: Vec<&str> = columns
            .iter()
            .map(|column| column["status"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["backlog", "todo", "in_progress", "done"]);
        assert_eq!(columns[0]["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(columns[1]["tasks"].as_array().unwrap().len(), 0);

        // task_delete
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some(("task_delete", serde_json::json!({ "id": task_id }))),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(
            body["result"]["structuredContent"]["deleted"],
            serde_json::json!(true)
        );

        // project_delete cascades
        let (status, body) = mcp_round_trip(
            addr,
            "tools/call",
            Some(("project_delete", serde_json::json!({ "id": project_id }))),
            None,
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(
            body["result"]["structuredContent"]["deleted"],
            serde_json::json!(true)
        );

        // A desynchronized Mcp-Method header is refused before routing.
        let (status, body) = mcp_round_trip(addr, "tools/list", None, Some("tools/call"));
        assert!(status.starts_with("HTTP/1.1 400"), "{status}");
        assert_eq!(body["error"]["code"], serde_json::json!(-32020));

        // Exactly one change per mutation, in order; reads stay silent.
        let changes = handler.changes.lock().unwrap();
        let recorded: Vec<(&str, i64)> = changes
            .iter()
            .map(|c| (c.kind.as_str(), c.project_id))
            .collect();
        assert_eq!(
            recorded,
            vec![
                ("project", project_id),
                ("task", project_id),
                ("task-move", project_id),
                ("task", project_id),
                ("project", project_id),
            ]
        );

        runtime.stop();
    }

    // ---- agent integration wiring (tasks 1.2, 3.1) ----

    #[test]
    fn every_agent_command_is_registered_in_the_invoke_handler() {
        // The handler list is the only wiring that makes a command reachable
        // from the frontend: a defined-but-unregistered command is invisible
        // to the app (a runtime "unknown command"). The check stays
        // structural on purpose — the compiler cannot check registration —
        // but both sets derive from the source, so no hardcoded list can
        // drift (design D4).
        let source = include_str!("lib.rs");
        let lines: Vec<&str> = source.lines().collect();
        // Every `#[tauri::command]` function named `agent_*`: the attribute
        // line is immediately followed by the signature in this file.
        let defined: Vec<String> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.trim() == "#[tauri::command]")
            .filter_map(|(index, _)| lines.get(index + 1)?.trim_start().strip_prefix("fn agent_"))
            .map(|rest| {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                format!("agent_{name}")
            })
            .collect();
        assert!(!defined.is_empty(), "no agent commands found in the source");
        // Every `agent_*` entry of the handler list.
        let start = source
            .find("tauri::generate_handler![")
            .expect("the invoke handler");
        let end = source[start..]
            .find("])")
            .map(|end| start + end)
            .expect("the handler list");
        let registered: Vec<String> = source[start..end]
            .lines()
            .map(str::trim)
            .map(|line| line.trim_end_matches(','))
            .filter(|entry| entry.starts_with("agent_"))
            .map(str::to_string)
            .collect();
        for name in &defined {
            assert!(
                registered.contains(name),
                "{name} is defined but not registered in the invoke handler"
            );
        }
        for name in &registered {
            assert!(
                defined.contains(name),
                "{name} is registered in the invoke handler but not defined as a #[tauri::command]"
            );
        }
    }

    #[test]
    fn every_agent_command_routes_through_its_gate_seam() {
        // `State` cannot be built outside the Tauri runtime, so the wiring
        // stays structural: each of the four service commands routes through
        // the shared `gated_call` seam and the connection test through the
        // provider seam. The seams' behavior is covered by the agent_dispatch
        // tests; this check is a one-line containment per command, not body
        // parsing (design D4).
        let source = include_str!("lib.rs");
        let check = |signature: &str, token: &str| {
            let start = source
                .find(signature)
                .unwrap_or_else(|| panic!("{signature} is missing"));
            // The command's region ends at the next command attribute, or at
            // the end of the file for the last one.
            let end = source[start..]
                .find("#[tauri::command]")
                .map(|end| start + end)
                .unwrap_or(source.len());
            assert!(
                source[start..end].contains(token),
                "{signature} does not reference {token}"
            );
        };
        for command in [
            "fn agent_dispatch(",
            "fn agent_interrupt(",
            "fn agent_reply_permission(",
            "fn agent_statuses(",
        ] {
            check(command, "agent_dispatch::gated_call");
        }
        check("fn agent_test_connection(", "require_supported_provider");
    }
}
