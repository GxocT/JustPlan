mod agent_attention;
mod agent_dispatch;
mod opencode;
mod phase_contracts;
mod revision_poll;
pub mod server_client;
mod server_http;
mod server_process;
mod server_update;
mod service_install;
mod service_mode;
mod taskbar_overlay;

#[cfg(test)]
mod server_test_harness;
#[cfg(test)]
mod server_test_stub;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager, State};

use justplan_core::{db, projects};
use justplan_protocol::{
    AgentConnectionDto, AgentIntegrationDto, AgentStatusDto, AttachmentDto, BoardDto,
    DatabaseInfoDto, McpStatusDto, ProjectDto, ServerStatusDto, StatusDto, TaskDto,
    TaskMessageDto,
};
use crate::agent_attention::{AgentAttentionSnapshotDto, AttentionTracker};
use crate::opencode::events::EventHandle;
use crate::server_client::{ConnectionState, Mode, ServerClient};
use crate::taskbar_overlay::TaskbarBadge;

pub struct AppState {
    /// The single-flight registry for agent dispatches: one dispatch in
    /// flight per task, so a double activation cannot send two prompts.
    agent_in_flight: agent_dispatch::InFlight,
    /// The connection service every data command goes through; the server
    /// owns the planner database now.
    server: Arc<ServerClient>,
    /// Runtime-only agent attention counts and transition observations.
    attention: Arc<AttentionTracker>,
    /// The taskbar overlay seam: the Windows worker in production, a
    /// recording fake in tests.
    taskbar: Arc<dyn TaskbarBadge>,
}

impl AppState {
    /// The connection service the agent integration reads its mappings
    /// through (design D12).
    pub(crate) fn server(&self) -> &Arc<ServerClient> {
        &self.server
    }

    pub(crate) fn attention(&self) -> &Arc<AttentionTracker> {
        &self.attention
    }

    pub(crate) fn agent_in_flight(&self) -> &agent_dispatch::InFlight {
        &self.agent_in_flight
    }

    fn agent_attention_state(&self) -> AgentAttentionSnapshotDto {
        self.attention.snapshot()
    }

    fn agent_attention_set_view(&self, active_project_id: Option<i64>, board_visible: bool) {
        self.attention.set_view(active_project_id, board_visible);
    }

    fn agent_attention_reset(&self) {
        self.attention.reset();
    }

    fn agent_attention_set_taskbar_badge(&self, count: u32, description: String) {
        self.taskbar.set_badge(count, &description);
    }

    /// Persists the integration switch before the pipeline slot is synced.
    fn persist_integration_enabled(&self, enabled: bool) -> Result<(), String> {
        agent_dispatch::set_integration_enabled(&self.server, enabled)
    }

    /// Settles the switch after the pipeline slot synced: turning the
    /// integration off clears every runtime attention count and observation.
    fn finish_integration_toggle(&self, enabled: bool) -> Result<AgentIntegrationDto, String> {
        if !enabled {
            self.attention.reset();
        }
        let (enabled, provider) = agent_dispatch::read_integration(&self.server)?;
        Ok(AgentIntegrationDto { enabled, provider })
    }
}

/// Calls one server operation and parses the reply into `$ty`, the DTO the
/// command returns. The server's failure message passes through unchanged
/// (design D4); a parse failure can only mean client and server disagree
/// about a DTO, which is a bug, not a user error. The macro names the type
/// so the call site stays one line without a generic `Deserialize` bound.
macro_rules! api_call {
    ($server:expr, $operation:expr, $arguments:expr, $ty:ty) => {{
        let body = $server
            .call($operation, $arguments)
            .map_err(|failure| failure.to_string())?;
        serde_json::from_value::<$ty>(body).map_err(|error| {
            format!("{} returned an unexpected payload: {error}", $operation)
        })
    }};
}

/// The connection snapshot the frontend renders (design D7): the mode as a
/// machine code, the probe's answer and the reason when unavailable. One
/// source for both the `server_status` command and the `server:state`
/// event, so the two can never disagree.
fn status_dto(mode: Mode, state: &ConnectionState) -> ServerStatusDto {
    let (connected, version, reason) = match state {
        ConnectionState::Connected { version } => (true, Some(version.clone()), None),
        ConnectionState::Unavailable { reason } => (false, None, Some(reason.clone())),
    };
    ServerStatusDto {
        mode: match mode {
            Mode::Portable => "portable",
            Mode::Service => "service",
        }
        .to_string(),
        connected,
        version,
        reason,
    }
}

/// The data commands as methods: the `#[tauri::command]` wrappers below are
/// pure glue, because `tauri::State` can only be built inside the Tauri
/// runtime. Tests run the full command logic against a running foreground
/// server through these methods.
impl AppState {
    fn list_projects(&self) -> Result<Vec<ProjectDto>, String> {
        api_call!(self.server, "project_list", json!({}), Vec<ProjectDto>)
    }

    fn add_project(&self, name: String) -> Result<ProjectDto, String> {
        api_call!(self.server, "project_add", json!({ "name": name }), ProjectDto)
    }

    fn update_project(
        &self,
        id: i64,
        name: String,
        color_index: i64,
        icon_image: Option<String>,
        workdir: Option<String>,
    ) -> Result<ProjectDto, String> {
        api_call!(
            self.server,
            "project_update",
            json!({
                "id": id,
                "name": name,
                "color_index": color_index,
                "icon_image": icon_image,
                "workdir": workdir,
            }),
            ProjectDto
        )
    }

    fn delete_project(&self, id: i64) -> Result<(), String> {
        // The client owns the OpenCode registration: interrupt the project's
        // active runs first (the mappings read through the server API), then
        // let the server cascade the delete and the mappings (design D12).
        // No registration means nothing to interrupt.
        let registration = crate::opencode::service::registration_path().ok();
        if let Some(path) = registration.as_deref() {
            agent_dispatch::before_project_delete(&self.server, path, id, &self.attention);
        }
        api_call!(self.server, "project_delete", json!({ "id": id }), ())?;
        self.attention.drop_project(id);
        Ok(())
    }

    fn move_project(&self, project_id: i64, target_index: i64) -> Result<ProjectDto, String> {
        api_call!(
            self.server,
            "project_move",
            json!({ "project_id": project_id, "target_index": target_index }),
            ProjectDto
        )
    }

    fn add_task(
        &self,
        project_id: i64,
        status: String,
        title: String,
        description: String,
        images: Option<Vec<String>>,
    ) -> Result<TaskDto, String> {
        api_call!(
            self.server,
            "task_add",
            json!({
                "project_id": project_id,
                "status": status,
                "title": title,
                "description": description,
                "images": images.unwrap_or_default(),
            }),
            TaskDto
        )
    }

    /// The task's image metadata, in stored order — never the bytes.
    fn task_attachment_list(&self, task_id: i64) -> Result<Vec<AttachmentDto>, String> {
        api_call!(
            self.server,
            "task_attachment_list",
            json!({ "task_id": task_id }),
            Vec<AttachmentDto>
        )
    }

    /// One image's content as its stored data URL; the read names both the
    /// task and the image.
    fn task_attachment_get(&self, task_id: i64, attachment_id: i64) -> Result<String, String> {
        api_call!(
            self.server,
            "task_attachment_get",
            json!({ "task_id": task_id, "attachment_id": attachment_id }),
            String
        )
    }

    /// Adds a batch of prepared image data URLs; the server validates every
    /// element and the call is all-or-nothing.
    fn task_attachment_add(
        &self,
        task_id: i64,
        images: Vec<String>,
    ) -> Result<Vec<AttachmentDto>, String> {
        api_call!(
            self.server,
            "task_attachment_add",
            json!({ "task_id": task_id, "images": images }),
            Vec<AttachmentDto>
        )
    }

    fn task_attachment_delete(&self, task_id: i64, attachment_id: i64) -> Result<(), String> {
        api_call!(
            self.server,
            "task_attachment_delete",
            json!({ "task_id": task_id, "attachment_id": attachment_id }),
            ()
        )
    }

    /// The task's agent-chat thread in order: role, kind, text and time per
    /// message. The frontend refreshes it on agent events; chat rows never
    /// move the planner revision (server API), so this is a plain read.
    fn task_message_list(&self, task_id: i64) -> Result<Vec<TaskMessageDto>, String> {
        api_call!(
            self.server,
            "task_message_list",
            json!({ "task_id": task_id }),
            Vec<TaskMessageDto>
        )
    }

    fn update_task(
        &self,
        id: i64,
        title: String,
        description: String,
    ) -> Result<TaskDto, String> {
        api_call!(
            self.server,
            "task_update",
            json!({ "id": id, "title": title, "description": description }),
            TaskDto
        )
    }

    fn delete_task(&self, id: i64) -> Result<(), String> {
        // Interrupt the task's active run first — same split as the project
        // delete: local interruption, then the server cascade (design D12).
        let registration = crate::opencode::service::registration_path().ok();
        if let Some(path) = registration.as_deref() {
            agent_dispatch::before_task_delete(&self.server, path, id, &self.attention);
        }
        api_call!(self.server, "task_delete", json!({ "id": id }), ())
    }

    fn get_board(&self, project_id: i64) -> Result<BoardDto, String> {
        api_call!(
            self.server,
            "board_get",
            json!({ "project_id": project_id }),
            BoardDto
        )
    }

    fn move_task(
        &self,
        task_id: i64,
        target_status: String,
        target_index: i64,
    ) -> Result<TaskDto, String> {
        api_call!(
            self.server,
            "task_move",
            json!({
                "task_id": task_id,
                "target_status": target_status,
                "target_index": target_index,
            }),
            TaskDto
        )
    }

    // Status creation has no screen yet; the command exists so a future one
    // receives the database rejection unchanged. No caller in the app today.
    fn status_create(
        &self,
        key: String,
        position: i64,
        label_key: String,
    ) -> Result<StatusDto, String> {
        api_call!(
            self.server,
            "status_create",
            json!({ "key": key, "position": position, "label_key": label_key }),
            StatusDto
        )
    }

    fn get_setting(&self, key: String) -> Result<Option<String>, String> {
        api_call!(self.server, "setting_get", json!({ "key": key }), Option<String>)
    }

    fn set_setting(&self, key: String, value: String) -> Result<(), String> {
        api_call!(self.server, "setting_set", json!({ "key": key, "value": value }), ())
    }

    /// The database the planner runs on: the server's own file (design D14).
    /// The client owns no database connection any more, so this is purely the
    /// server's view.
    fn get_database_info(&self) -> Result<DatabaseInfoDto, String> {
        api_call!(self.server, "database_info", json!({}), DatabaseInfoDto)
    }

    /// The MCP status the settings screen renders, composed on the client
    /// (design D14): the endpoint is the server's static `/mcp` from the
    /// resolved config, the running flag is the liveness probe, and there is
    /// no `mcp.enabled` preference any more — the endpoint is simply the
    /// server.
    fn mcp_status(&self) -> Result<McpStatusDto, String> {
        let config = self.server.config()?;
        let (running, error) = match self.server.state() {
            ConnectionState::Connected { .. } => (true, None),
            ConnectionState::Unavailable { reason } => (false, Some(reason)),
        };
        Ok(McpStatusDto {
            port: config.port,
            running,
            endpoint: format!("http://127.0.0.1:{}/mcp", config.port),
            error,
        })
    }

    /// The server connection snapshot the frontend renders (design D7):
    /// never fails — an unreachable server is a state, not an error.
    fn server_status(&self) -> ServerStatusDto {
        status_dto(self.server.mode(), &self.server.state())
    }
}

#[tauri::command]
fn list_projects(state: State<AppState>) -> Result<Vec<ProjectDto>, String> {
    state.list_projects()
}

#[tauri::command]
fn add_project(state: State<AppState>, name: String) -> Result<ProjectDto, String> {
    state.add_project(name)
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
    state.update_project(id, name, color_index, icon_image, workdir)
}

/// Reads an image file for the project-icon picker. The picker runs on the
/// client, so this stays a local read; the result travels to the server as a
/// data URL inside `update_project`.
#[tauri::command]
fn read_project_image(path: String) -> Result<String, String> {
    projects::read_project_image(std::path::Path::new(&path))
}

#[tauri::command]
fn delete_project(state: State<AppState>, id: i64) -> Result<(), String> {
    state.delete_project(id)
}

#[tauri::command]
fn move_project(
    state: State<AppState>,
    project_id: i64,
    target_index: i64,
) -> Result<ProjectDto, String> {
    state.move_project(project_id, target_index)
}

#[tauri::command]
fn add_task(
    state: State<AppState>,
    project_id: i64,
    status: String,
    title: String,
    description: String,
    images: Option<Vec<String>>,
) -> Result<TaskDto, String> {
    state.add_task(project_id, status, title, description, images)
}

/// The task's image metadata, in stored order; no image content travels.
#[tauri::command]
fn task_attachment_list(state: State<AppState>, task_id: i64) -> Result<Vec<AttachmentDto>, String> {
    state.task_attachment_list(task_id)
}

/// One image's content as its stored data URL.
#[tauri::command]
fn task_attachment_get(
    state: State<AppState>,
    task_id: i64,
    attachment_id: i64,
) -> Result<String, String> {
    state.task_attachment_get(task_id, attachment_id)
}

/// Adds a batch of prepared image data URLs to an existing task.
#[tauri::command]
fn task_attachment_add(
    state: State<AppState>,
    task_id: i64,
    images: Vec<String>,
) -> Result<Vec<AttachmentDto>, String> {
    state.task_attachment_add(task_id, images)
}

#[tauri::command]
fn task_attachment_delete(
    state: State<AppState>,
    task_id: i64,
    attachment_id: i64,
) -> Result<(), String> {
    state.task_attachment_delete(task_id, attachment_id)
}

/// The task's agent-chat thread: role, kind, text and time per message, in
/// order. Empty for a task that was never dispatched.
#[tauri::command]
fn task_message_list(state: State<AppState>, task_id: i64) -> Result<Vec<TaskMessageDto>, String> {
    state.task_message_list(task_id)
}

#[tauri::command]
fn update_task(
    state: State<AppState>,
    id: i64,
    title: String,
    description: String,
) -> Result<TaskDto, String> {
    state.update_task(id, title, description)
}

#[tauri::command]
fn delete_task(state: State<AppState>, id: i64) -> Result<(), String> {
    state.delete_task(id)
}

#[tauri::command]
fn get_board(state: State<AppState>, project_id: i64) -> Result<BoardDto, String> {
    state.get_board(project_id)
}

#[tauri::command]
fn move_task(
    state: State<AppState>,
    task_id: i64,
    target_status: String,
    target_index: i64,
) -> Result<TaskDto, String> {
    state.move_task(task_id, target_status, target_index)
}

#[tauri::command]
fn status_create(
    state: State<AppState>,
    key: String,
    position: i64,
    label_key: String,
) -> Result<StatusDto, String> {
    state.status_create(key, position, label_key)
}

#[tauri::command]
fn get_setting(state: State<AppState>, key: String) -> Result<Option<String>, String> {
    state.get_setting(key)
}

#[tauri::command]
fn set_setting(state: State<AppState>, key: String, value: String) -> Result<(), String> {
    state.set_setting(key, value)
}

#[tauri::command]
fn get_database_info(state: State<AppState>) -> Result<DatabaseInfoDto, String> {
    state.get_database_info()
}

#[tauri::command]
fn mcp_status(state: State<AppState>) -> Result<McpStatusDto, String> {
    state.mcp_status()
}

/// The server connection snapshot behind the server-unavailable state
/// (design D7): the deployment mode, whether the liveness probe answers,
/// and the reason when it does not. The frontend renders from it and
/// follows changes through the `server:state` event.
#[tauri::command]
fn server_status(state: State<AppState>) -> ServerStatusDto {
    state.server_status()
}

/// Starts the installed JustPlan service — the stopped-service action of
/// the server-unavailable state (design D7). The service's security
/// descriptor reserves the start right for elevated callers, so the bundled
/// server binary runs the start one-shot behind a single UAC prompt (the
/// design D10 pattern); a declined prompt changes nothing and the banner
/// stays. No portable server is ever started while the service exists, and
/// the connection state follows through the `server:state` event once the
/// probe answers again.
#[tauri::command]
fn start_service() -> Result<(), String> {
    crate::service_install::start()
}

/// The Server group's service actions (design D10): the bundled server
/// binary runs elevated behind a single UAC prompt — the client itself
/// never runs elevated. The launch only answers the prompt; the wait after
/// it carries the one-shot's outcome, so a refused install says why instead
/// of leaving the unavailable banner as the only word. A declined prompt
/// changes nothing and the portable server keeps running. The
/// version-match upgrade flow comes with 7.1–7.2.
#[tauri::command]
fn install_service(state: State<AppState>) -> Result<(), String> {
    crate::service_install::install()?;
    if let Err(error) = crate::service_install::wait_until_installed(&state.server) {
        // A one-shot that stopped the portable server before failing leaves
        // the client without a server: bring it back so the app keeps
        // working. Best effort — the install's own error is the fact that
        // matters, and it passes through unchanged.
        let _ = state.server.ensure_server();
        return Err(error);
    }
    Ok(())
}

/// `return_data` is the uninstall data question's answer (design D10): the
/// database returns to the application folder or stays in ProgramData. The
/// question is asked before the elevation prompt; the elevated uninstaller
/// honors the answer. The client waits for the registration to come down
/// and brings the portable server back up, so the deployment lands back in
/// portable mode without an app restart; a declined prompt answers before
/// anything else happens.
#[tauri::command]
fn uninstall_service(state: State<AppState>, return_data: bool) -> Result<(), String> {
    crate::service_install::uninstall(return_data)?;
    crate::service_install::wait_until_uninstalled()?;
    state.server.ensure_server()
}

/// The update-required resolving action for the current mode (design D11).
/// In service mode the bundled sidecar runs elevated: the service stops,
/// the registered binary is replaced by this build, the service starts. In
/// portable mode the upgrade runs in-process: the mismatched server is shut
/// down through its authenticated operation, this build's embedded server
/// binary replaces the old one, and the new server starts from the same
/// folder — no elevation, no restart of the client.
#[tauri::command]
fn update_server(state: State<AppState>) -> Result<(), String> {
    if crate::service_mode::installed() {
        crate::service_install::update()
    } else {
        crate::server_update::run(&state.server)
    }
}

/// The agent integration state: the stored preference pair the settings
/// screen renders, read through the server API (design D15).
#[tauri::command]
fn agent_integration_status(state: State<AppState>) -> Result<AgentIntegrationDto, String> {
    let (enabled, provider) = agent_dispatch::read_integration(&state.server)?;
    Ok(AgentIntegrationDto { enabled, provider })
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
    state.persist_integration_enabled(enabled)?;
    let mut slot = pipeline.lock().map_err(|e| e.to_string())?;
    agent_dispatch::sync_pipeline_slot(&mut slot, enabled, || {
        agent_dispatch::spawn_event_pipeline(app.clone())
    });
    state.finish_integration_toggle(enabled)
}

/// Persists the selected provider. The selector offers the implemented
/// providers only; the value is stored as chosen and used for dispatch,
/// connection test and status.
#[tauri::command]
fn agent_set_provider(
    state: State<AppState>,
    provider: String,
) -> Result<AgentIntegrationDto, String> {
    agent_dispatch::set_provider(&state.server, &provider)?;
    let (enabled, provider) = agent_dispatch::read_integration(&state.server)?;
    Ok(AgentIntegrationDto { enabled, provider })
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
    agent_dispatch::require_supported_provider(&state.server)?;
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
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        // The dispatch reads nothing locally (design D15): the working
        // directory resolves through `agent_dispatch_target`, the gate
        // through `setting_get`.
        |registration| {
            agent_dispatch::dispatch(
                &state.server,
                registration,
                task_id,
                &prompt_text,
                &state.attention,
                &state.agent_in_flight,
            )
        },
    )
}

/// Sends a follow-up into the task's latest session and persists it in the
/// thread: send first, persist second, with a fresh idempotency id — an
/// undeliverable send enters nothing. A 404 (the session is gone) creates a
/// fresh unseeded session in the project's working directory and sends there
/// (spec). Same integration gate as the dispatch (design D3).
#[tauri::command]
fn agent_send_follow_up(
    state: State<AppState>,
    task_id: i64,
    text: String,
) -> Result<(), String> {
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        |registration| {
            agent_dispatch::send_follow_up(
                &state.server,
                registration,
                task_id,
                &text,
                &state.attention,
            )
        },
    )
}

/// Answers one pending ask question of a task: the answer goes out through
/// the follow-up route and the question is marked answered only once the
/// delivery succeeded — an undeliverable answer leaves it pending. Same
/// integration gate as the dispatch (design D3).
#[tauri::command]
fn agent_answer_question(
    state: State<AppState>,
    question_id: String,
    text: String,
) -> Result<(), String> {
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        |registration| {
            agent_dispatch::answer_question(
                &state.server,
                registration,
                &question_id,
                &text,
                &state.attention,
            )
        },
    )
}

/// Interrupts the running session of a task; the task stays in its column.
/// Refused while the integration is off or the provider is unimplemented
/// (design D3).
#[tauri::command]
fn agent_interrupt(state: State<AppState>, task_id: i64) -> Result<(), String> {
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        |registration| {
            agent_dispatch::interrupt(&state.server, registration, task_id, &state.attention)
        },
    )
}

/// The runtime attention snapshot the frontend reads after subscribing.
#[tauri::command]
fn agent_attention_state(state: State<AppState>) -> AgentAttentionSnapshotDto {
    state.agent_attention_state()
}

/// Reports the frontend's active project and whether its board is visible;
/// the backend owns the focus/clearing decision.
#[tauri::command]
fn agent_attention_set_view(
    state: State<AppState>,
    active_project_id: Option<i64>,
    board_visible: bool,
) {
    state.agent_attention_set_view(active_project_id, board_visible);
}

/// Clears all runtime attention state (database switch).
#[tauri::command]
fn agent_attention_reset(state: State<AppState>) {
    state.agent_attention_reset();
}

/// Hands the taskbar total and its localized accessible description to the
/// Windows overlay worker.
#[tauri::command]
fn agent_attention_set_taskbar_badge(
    state: State<AppState>,
    count: u32,
    description: String,
) {
    state.agent_attention_set_taskbar_badge(count, description);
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
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        |registration| {
            agent_dispatch::reply_permission(
                &state.server,
                registration,
                task_id,
                &request_id,
                allow,
            )
        },
    )
}

/// Resolves every mapped task's current agent state from the service — the
/// resync source after a restart or a connection gap. Refused while the
/// integration is off or the provider is unimplemented (design D3).
#[tauri::command]
fn agent_statuses(state: State<AppState>) -> Result<Vec<AgentStatusDto>, String> {
    agent_dispatch::gated_call(
        &state.server,
        || crate::opencode::service::registration_path().map_err(|error| error.to_string()),
        |registration| agent_dispatch::agent_statuses(&state.server, registration),
    )
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            // The client owns no database file any more (design D14): the
            // server opens and migrates it. The app-data directory stays as
            // the fallback log location for the server-start failure below.
            let fallback = app.path().app_data_dir()?;
            let server = Arc::new(ServerClient::start());
            // The runtime attention tracker: emits `agent-attention` on the
            // Tauri event bus; counts are never persisted.
            let attention = Arc::new(AttentionTracker::new(Arc::new(
                crate::agent_attention::AppAttentionSink(app.handle().clone()),
            )));
            // The Windows taskbar overlay worker: captures the main window's
            // HWND as an opaque isize; other platforms get a no-op stub.
            let taskbar: Arc<dyn TaskbarBadge> = {
                let window = app.get_webview_window("main");
                #[cfg(windows)]
                {
                    match window.as_ref().and_then(|window| window.hwnd().ok()) {
                        Some(hwnd) => {
                            Arc::new(taskbar_overlay::TaskbarWorker::spawn(hwnd.0 as isize))
                        }
                        None => {
                            eprintln!(
                                "taskbar_overlay: the main window handle is unavailable"
                            );
                            Arc::new(taskbar_overlay::NoopTaskbarBadge)
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = window;
                    Arc::new(taskbar_overlay::NoopTaskbarBadge)
                }
            };
            // The agent event pipeline slot (design D4): managed before the
            // transition hook, because the hook's spawn decision touches it.
            app.manage(Mutex::new(None::<EventHandle>));
            // The connection state is a live UI surface (design D7): every
            // change is pushed as the `server:state` event, so the
            // server-unavailable state appears and disappears without the
            // frontend polling. The mode can move under the client — an
            // install or an uninstall — so the event carries the mode the
            // connection service holds right now. The same transition drives
            // the pipeline spawn decision (design D15): the stored pair
            // reads through the API, so the decision can only run while the
            // server answers — the slot stays empty while it is down.
            let event_app = app.handle().clone();
            let hook_server = Arc::clone(&server);
            server.set_transition_hook(move |state| {
                let status = status_dto(hook_server.mode(), &state);
                if let Err(error) = event_app.emit("server:state", status) {
                    eprintln!("could not emit server:state: {error}");
                }
                // The decision takes the slot lock itself, after the
                // preference read: the hook runs on the state-changing
                // thread, and a read under a held lock would have this
                // thread meet the hook's own lock on the same mutex.
                let pipeline = event_app.state::<Mutex<Option<EventHandle>>>();
                agent_dispatch::sync_pipeline_on_connect(&hook_server, &pipeline, || {
                    agent_dispatch::spawn_event_pipeline(event_app.clone())
                });
            });
            app.manage(AppState {
                agent_in_flight: Mutex::new(HashSet::new()),
                server: Arc::clone(&server),
                attention: Arc::clone(&attention),
                taskbar,
            });
            // Main-window focus drives the attention clearing rule: focus
            // gained clears only the active project, focus lost accumulates.
            if let Some(window) = app.get_webview_window("main") {
                let focus_attention = Arc::clone(&attention);
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::Focused(focused) = event {
                        focus_attention.set_focused(*focused);
                    }
                });
            }
            // Change notification (design D6): an agent mutating data
            // through MCP, or a second client, must reach this one without
            // a restart — the poll emits the existing frontend event when
            // the revision moves. Each successful round also feeds the
            // attention sync for pending ask questions and project pruning.
            let sync_server = Arc::clone(&server);
            let sync_attention = Arc::clone(&attention);
            revision_poll::spawn(app.handle().clone(), Arc::clone(&server), move |mode| {
                agent_dispatch::sync_attention(&sync_server, &sync_attention, mode);
            });
            // Bring the server up in the background (design D8): a running
            // server is reused, an absent portable one is started detached
            // from the client folder. A failure stays in the connection
            // state, which the UI reports; data commands fail fast until
            // the server answers.
            let catchup_server = Arc::clone(&server);
            std::thread::Builder::new()
                .name("justplan-server-start".to_string())
                .spawn(move || {
                    if let Err(error) = server.ensure_server() {
                        db::log_message(&fallback, &format!("could not start the server: {error}"));
                    }
                })?;
            // The agent event pipeline startup catch-up (design D15): the
            // transition hook covers every later change, but the first probe
            // may have connected before the hook was attached — the same
            // decision runs once here and stays idle while the server is
            // down. The switch keeps spawning and stopping the pipeline
            // while the app runs (design D4); with no registration the
            // pipeline stays idle and the commands keep working.
            // The decision takes the slot lock itself, after the preference
            // read: this runs on the setup thread, and a failed read records
            // a state change that fires the transition hook on this very
            // thread — reading under a held lock would deadlock it on the
            // slot mutex. This is the startup catch-up that hit the deadlock
            // while the server was still coming up.
            let pipeline_state = app.state::<Mutex<Option<EventHandle>>>();
            agent_dispatch::sync_pipeline_on_connect(&catchup_server, &pipeline_state, || {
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
            move_project,
            add_task,
            task_attachment_list,
            task_attachment_get,
            task_attachment_add,
            task_attachment_delete,
            task_message_list,
            update_task,
            delete_task,
            get_board,
            move_task,
            status_create,
            get_setting,
            set_setting,
            get_database_info,
            mcp_status,
            server_status,
            start_service,
            install_service,
            uninstall_service,
            update_server,
            agent_dispatch,
            agent_send_follow_up,
            agent_answer_question,
            agent_interrupt,
            agent_reply_permission,
            agent_statuses,
            agent_attention_state,
            agent_attention_set_view,
            agent_attention_reset,
            agent_attention_set_taskbar_badge,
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
    use justplan_core::db::{open_database, temp_dir};
    use justplan_core::tasks;
    use std::time::{Duration, Instant};

    use crate::revision_poll::{poll_once, Round};
    use crate::server_client::{mode_cell, Mode, Resolve};
    use crate::server_test_harness::{client_folder, resolver_for, shutdown, TestServer};
    use crate::server_test_stub::{Behavior, Stub, response};
    use justplan_core::server_config::ServerConfig;
    use std::path::PathBuf;

    #[test]
    fn status_create_surfaces_the_database_rejection_through_the_api() {
        // The capacity trigger is the only authority: the seeded set sits at
        // the cap, so free an unreferenced row first; the next insert past
        // the cap is then rejected, and the rejection is the database
        // message, unchanged through the API (design D4).
        let server = TestServer::start("status-create");
        let app_state = app_state_with(Arc::clone(&server.client));

        let db_path = server.dir.join("data").join(justplan_core::db::DB_FILE_NAME);
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
                .unwrap();
        }

        let created = app_state
            .status_create("review".to_string(), 7, "column.review".to_string())
            .unwrap();
        assert_eq!(created.key, "review");
        assert_eq!(created.position, 7);
        assert_eq!(created.label_key, "column.review");

        // The table is at the cap again: the next insert is rejected.
        let error = app_state
            .status_create("extra".to_string(), 100, "column.extra".to_string())
            .unwrap_err();
        assert!(
            error.contains("status limit reached"),
            "unexpected error: {error}"
        );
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

    // ---- data commands against a running server (task 3.3) ----

    /// An `AppState` wired to the given server client. The client owns no
    /// database file any more (design D14): every data command goes through
    /// the server API, so there is no local connection to open.
    /// The recording taskbar fake: the command tests assert the total and
    /// the localized description reach the seam unchanged.
    struct RecordingTaskbar {
        updates: Mutex<Vec<(u32, String)>>,
    }

    impl RecordingTaskbar {
        fn new() -> Self {
            Self {
                updates: Mutex::new(Vec::new()),
            }
        }

        fn updates(&self) -> Vec<(u32, String)> {
            self.updates.lock().unwrap().clone()
        }
    }

    impl TaskbarBadge for RecordingTaskbar {
        fn set_badge(&self, count: u32, description: &str) {
            self.updates
                .lock()
                .unwrap()
                .push((count, description.to_string()));
        }
    }

    fn app_state_with_attention(
        server: Arc<ServerClient>,
        attention: Arc<AttentionTracker>,
        taskbar: Arc<RecordingTaskbar>,
    ) -> AppState {
        AppState {
            agent_in_flight: Mutex::new(HashSet::new()),
            server,
            attention,
            taskbar,
        }
    }

    fn app_state_with(server: Arc<ServerClient>) -> AppState {
        let sink = Arc::new(crate::agent_attention::RecordingSink::new());
        let attention = Arc::new(AttentionTracker::new(sink));
        let taskbar = Arc::new(RecordingTaskbar::new());
        app_state_with_attention(server, attention, taskbar)
    }

    #[test]
    fn the_board_task_and_project_flows_run_against_the_server() {
        let server = TestServer::start("command-flows");
        let app_state = app_state_with(Arc::clone(&server.client));

        let project = app_state.add_project("Garden".to_string()).unwrap();
        assert_eq!(project.name, "Garden");
        assert_eq!(app_state.list_projects().unwrap().len(), 1);

        let updated = app_state
            .update_project(project.id, "Yard".to_string(), 2, None, None)
            .unwrap();
        assert_eq!(updated.name, "Yard");
        assert_eq!(updated.color_index, 2);

        // The rail reorder: a second project joins, then moves to the front;
        // the listing answers in the stored order.
        let second = app_state.add_project("Depot".to_string()).unwrap();
        let moved = app_state.move_project(second.id, 0).unwrap();
        assert_eq!(moved.id, second.id);
        let listed = app_state.list_projects().unwrap();
        assert_eq!(
            listed.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![second.id, project.id]
        );

        let task = app_state
            .add_task(
                project.id,
                "propose".to_string(),
                "Water".to_string(),
                "The roses".to_string(),
                None,
            )
            .unwrap();
        let board = app_state.get_board(project.id).unwrap();
        let on_board: usize = board.columns.iter().map(|column| column.tasks.len()).sum();
        assert_eq!(on_board, 1);

        let moved = app_state
            .move_task(task.id, "backlog".to_string(), 0)
            .unwrap();
        assert_eq!(moved.status, "backlog");

        let updated = app_state
            .update_task(
                task.id,
                "Water the roses".to_string(),
                "Deeply".to_string(),
            )
            .unwrap();
        assert_eq!(updated.title, "Water the roses");

        app_state.delete_task(task.id).unwrap();
        app_state.delete_project(project.id).unwrap();
        app_state.delete_project(second.id).unwrap();
        assert!(app_state.list_projects().unwrap().is_empty());
    }

    #[test]
    fn settings_and_database_info_come_from_the_server() {
        let server = TestServer::start("command-settings");
        let app_state = app_state_with(Arc::clone(&server.client));

        assert_eq!(app_state.get_setting("theme".to_string()).unwrap(), None);
        app_state
            .set_setting("theme".to_string(), "dark".to_string())
            .unwrap();
        assert_eq!(
            app_state.get_setting("theme".to_string()).unwrap().as_deref(),
            Some("dark")
        );

        // The database info names the server's file, not the client's
        // transitional local one.
        let info = app_state.get_database_info().unwrap();
        assert_eq!(
            info.path,
            server
                .dir
                .join("data")
                .join(db::DB_FILE_NAME)
                .display()
                .to_string()
        );
    }

    #[test]
    fn a_domain_failure_keeps_the_server_message() {
        let server = TestServer::start("command-errors");
        let app_state = app_state_with(Arc::clone(&server.client));
        let project = app_state.add_project("Garden".to_string()).unwrap();

        // The exact string the domain operation produces, unchanged through
        // the API (design D4): the same core validators the server runs
        // reject identically, before any project lookup.
        let dir = temp_dir("domain-failure-local");
        let conn = open_database(&dir, &dir).unwrap().conn;
        let expected = tasks::add_task(&conn, project.id, "propose", "  ", "D", &[]).unwrap_err();
        let error = app_state
            .add_task(
                project.id,
                "propose".to_string(),
                "  ".to_string(),
                "D".to_string(),
                None,
            )
            .unwrap_err();
        assert_eq!(error, expected);
    }

    // ---- attachment commands against a recording stub (task 4.2) ----

    /// A client wired to a stub, so a test can see the exact JSON every
    /// command posts and answer with the shapes the server produces. The
    /// probe interval is long: only the startup probe fires, and it is a
    /// GET the assertions filter out.
    fn stubbed_app_state(stub: &Stub) -> AppState {
        let port = stub.port();
        let resolve: Resolve = Arc::new(move || -> Result<ServerConfig, String> {
            Ok(ServerConfig {
                token: "test-token".to_string(),
                database_path: PathBuf::from("planner.db"),
                port,
            })
        });
        let client = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolve,
            Duration::from_secs(3600),
            None,
        );
        app_state_with(Arc::new(client))
    }

    /// The POST requests the stub received, in order.
    fn posts(stub: &Stub) -> Vec<String> {
        stub.requests()
            .into_iter()
            .filter(|request| request.starts_with("POST"))
            .collect()
    }

    /// A minimal PNG data URL: the 8-byte PNG signature.
    const PNG_URL: &str = "data:image/png;base64,iVBORw0KGgo=";

    #[test]
    fn every_attachment_command_posts_its_operation_and_arguments() {
        let stub = Stub::start(Behavior::Respond(response(200, "[]")));
        let app_state = stubbed_app_state(&stub);

        app_state.task_attachment_list(3).unwrap();
        app_state
            .task_attachment_add(3, vec![PNG_URL.to_string()])
            .unwrap();
        let requests = posts(&stub);
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].starts_with("POST /api/task_attachment_list HTTP/1.1"),
            "{}",
            requests[0]
        );
        assert!(requests[0].contains(r#""task_id":3"#), "{}", requests[0]);
        assert!(
            requests[1].starts_with("POST /api/task_attachment_add HTTP/1.1"),
            "{}",
            requests[1]
        );
        assert!(requests[1].contains(r#""task_id":3"#), "{}", requests[1]);
        assert!(
            requests[1].contains(&format!(r#""images":["{PNG_URL}"]"#)),
            "{}",
            requests[1]
        );

        // The get answers with the stored data URL, the delete with null.
        stub.set_behavior(Behavior::Respond(response(
            200,
            r#""data:image/png;base64,iVBORw0KGgo=""#,
        )));
        let url = app_state.task_attachment_get(3, 7).unwrap();
        assert_eq!(url, PNG_URL);
        stub.set_behavior(Behavior::Respond(response(200, "null")));
        app_state.task_attachment_delete(3, 7).unwrap();
        let requests = posts(&stub);
        assert_eq!(requests.len(), 4);
        assert!(
            requests[2].starts_with("POST /api/task_attachment_get HTTP/1.1"),
            "{}",
            requests[2]
        );
        assert!(requests[2].contains(r#""attachment_id":7"#), "{}", requests[2]);
        assert!(requests[2].contains(r#""task_id":3"#), "{}", requests[2]);
        assert!(
            requests[3].starts_with("POST /api/task_attachment_delete HTTP/1.1"),
            "{}",
            requests[3]
        );
        assert!(requests[3].contains(r#""attachment_id":7"#), "{}", requests[3]);
        assert!(requests[3].contains(r#""task_id":3"#), "{}", requests[3]);

        drop(app_state);
        stub.stop();
    }

    #[test]
    fn add_task_posts_the_image_batch_with_the_task() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"id":1,"projectId":2,"title":"Water","description":null,"status":"propose","position":0}"#,
        )));
        let app_state = stubbed_app_state(&stub);

        app_state
            .add_task(
                2,
                "propose".to_string(),
                "Water".to_string(),
                "Can".to_string(),
                Some(vec![PNG_URL.to_string()]),
            )
            .unwrap();
        let requests = posts(&stub);
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST /api/task_add HTTP/1.1"));
        assert!(requests[0].contains(r#""project_id":2"#), "{}", requests[0]);
        assert!(
            requests[0].contains(&format!(r#""images":["{PNG_URL}"]"#)),
            "{}",
            requests[0]
        );

        // Without images the batch travels empty: today's callers keep
        // working unchanged.
        app_state
            .add_task(
                2,
                "propose".to_string(),
                "Mow".to_string(),
                "Lawn".to_string(),
                None,
            )
            .unwrap();
        let requests = posts(&stub);
        assert_eq!(requests.len(), 2);
        assert!(requests[1].contains(r#""images":[]"#), "{}", requests[1]);

        drop(app_state);
        stub.stop();
    }

    #[test]
    fn an_attachment_rejection_reaches_the_caller_unchanged() {
        let stub = Stub::start(Behavior::Respond(response(
            400,
            r#"{"error":"image 3 is larger than 1 MiB"}"#,
        )));
        let app_state = stubbed_app_state(&stub);

        let error = app_state
            .task_attachment_add(3, vec![PNG_URL.to_string(); 3])
            .unwrap_err();
        assert_eq!(error, "image 3 is larger than 1 MiB");

        drop(app_state);
        stub.stop();
    }

    #[test]
    fn mcp_status_is_composed_from_the_config_and_the_probe() {
        let server = TestServer::start("command-mcp-status");
        let app_state = app_state_with(Arc::clone(&server.client));

        let status = app_state.mcp_status().unwrap();
        let config = app_state.server.config().unwrap();
        assert!(status.running);
        assert_eq!(status.port, config.port);
        assert_eq!(
            status.endpoint,
            format!("http://127.0.0.1:{}/mcp", config.port)
        );
        assert_eq!(status.error, None);
    }

    #[test]
    fn mcp_status_reports_the_probe_when_no_server_answers() {
        // A config that exists but no server behind it: the probe is the
        // running flag and its reason the error (design D14).
        let dir = client_folder("command-mcp-dead");
        let client = Arc::new(ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolver_for(dir.clone()),
            Duration::from_millis(50),
            Some(dir),
        ));
        client.refresh();
        let app_state = app_state_with(Arc::clone(&client));

        let status = app_state.mcp_status().unwrap();
        assert!(!status.running);
        assert!(status.error.is_some());
        let config = client.config().unwrap();
        assert_eq!(status.port, config.port);
    }

    #[test]
    fn the_server_status_reports_the_connection_snapshot() {
        let server = TestServer::start("server-status");
        let app_state = app_state_with(Arc::clone(&server.client));

        let status = app_state.server_status();
        assert_eq!(status.mode, "portable");
        assert!(status.connected);
        assert!(status.version.is_some(), "the probe carries the version");
        assert_eq!(status.reason, None);
    }

    #[test]
    fn the_server_status_names_the_reason_when_unavailable() {
        // A config that exists but no server behind it: unavailable with
        // the probe's reason, never an error (spec: a state, not a crash).
        let dir = client_folder("server-status-dead");
        let client = Arc::new(ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolver_for(dir.clone()),
            Duration::from_millis(50),
            Some(dir),
        ));
        client.refresh();
        let app_state = app_state_with(Arc::clone(&client));

        let status = app_state.server_status();
        assert_eq!(status.mode, "portable");
        assert!(!status.connected);
        assert!(status.reason.is_some());
        assert_eq!(status.version, None);
    }

    #[test]
    fn stopping_and_restarting_the_server_restores_the_client() {
        let server = TestServer::start("reconnect-flow");
        let app_state = app_state_with(Arc::clone(&server.client));

        // Connected and serving data; the revision poll baselines.
        let project = app_state.add_project("Garden".to_string()).unwrap();
        let (last, round) = poll_once(&server.client, None);
        assert_eq!(round, Round::Baseline);

        // Stop the server the only clean way: the authenticated shutdown.
        shutdown(&server.dir).unwrap();

        // The client notices through its probe, commands fail while it is
        // down, and the revision baseline stays for the reconnect.
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(server.client.refresh(), ConnectionState::Connected { .. }) {
            assert!(Instant::now() < deadline, "the client must notice the stop");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            app_state.list_projects().is_err(),
            "a stopped server refuses commands"
        );
        let (during, round) = poll_once(&server.client, last);
        assert_eq!(round, Round::Unreachable);
        assert_eq!(during, last, "the baseline survives the outage");

        // Start the same folder again: the client reconnects on its own and
        // the data is back, without an application restart (spec: automatic
        // reconnect).
        crate::server_process::spawn(&server.dir).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !matches!(server.client.refresh(), ConnectionState::Connected { .. }) {
            assert!(Instant::now() < deadline, "the client must reconnect");
            std::thread::sleep(Duration::from_millis(50));
        }
        let projects = app_state.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, project.id);

        // The same database answers again at the same revision; the
        // reconnect rule notifies the frontend once to refresh.
        let (again, round) = poll_once(&server.client, last);
        assert_eq!(round, Round::Unchanged);
        assert_eq!(again, last);
    }

    // ---- command wiring (tasks 1.2, 3.1; widened after task-agent-chat) ----

    #[test]
    fn every_command_is_registered_in_the_invoke_handler() {
        // The handler list is the only wiring that makes a command reachable
        // from the frontend: a defined-but-unregistered command is invisible
        // to the app (a runtime "unknown command"). The check stays
        // structural on purpose — the compiler cannot check registration —
        // but both sets derive from the source, so no hardcoded list can
        // drift (design D4). It covers every command, not just the agent
        // ones: an unregistered `task_message_list` once shipped an Agent
        // tab whose thread fetch rejected silently.
        let source = include_str!("lib.rs");
        let lines: Vec<&str> = source.lines().collect();
        // Every `#[tauri::command]` function: the attribute line is
        // immediately followed by the signature in this file.
        let defined: Vec<String> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.trim() == "#[tauri::command]")
            .filter_map(|(index, _)| lines.get(index + 1)?.trim_start().strip_prefix("fn "))
            .map(|rest| {
                rest.chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect();
        assert!(!defined.is_empty(), "no commands found in the source");
        // Every entry of the handler list.
        let start = source
            .find("tauri::generate_handler![")
            .expect("the invoke handler");
        let end = source[start..]
            .find("])")
            .map(|end| start + end)
            .expect("the handler list");
        let registered: Vec<String> = source[start..end]
            .lines()
            .skip(1)
            .map(str::trim)
            .map(|line| line.trim_end_matches(','))
            .filter(|entry| !entry.is_empty())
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
        // stays structural: each of the six service commands routes through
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
            "fn agent_send_follow_up(",
            "fn agent_answer_question(",
            "fn agent_interrupt(",
            "fn agent_reply_permission(",
            "fn agent_statuses(",
        ] {
            check(command, "agent_dispatch::gated_call");
        }
        check("fn agent_test_connection(", "require_supported_provider");
    }

    // ---- attention state, taskbar seam and reset wiring ----

    fn bump_attention(app: &AppState, project_id: i64, task_id: i64, session: &str) {
        let mapping = justplan_protocol::AgentMappingDto {
            task_id,
            project_id,
            session_id: session.to_string(),
            directory: "C:\\work".to_string(),
            dispatch_status: None,
        };
        let frame = crate::opencode::client::EventFrame {
            id: "evt_1".to_string(),
            event_type: "session.execution.succeeded".to_string(),
            data: json!({ "sessionID": session }),
        };
        app.attention().apply_frame(&mapping, &frame);
    }

    #[test]
    fn attention_state_view_focus_delete_and_reset_clearing() {
        let server = TestServer::start("agent-attention-state");
        let sink = Arc::new(crate::agent_attention::RecordingSink::new());
        let attention = Arc::new(AttentionTracker::new(sink.clone()));
        let taskbar = Arc::new(RecordingTaskbar::new());
        let app_state = app_state_with_attention(
            Arc::clone(&server.client),
            Arc::clone(&attention),
            Arc::clone(&taskbar),
        );
        let first = app_state.add_project("Garden".to_string()).unwrap();
        let second = app_state.add_project("Depot".to_string()).unwrap();

        bump_attention(&app_state, first.id, 101, "ses_a");
        bump_attention(&app_state, second.id, 202, "ses_b");
        let snapshot = app_state.agent_attention_state();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.counts.get(&first.id.to_string()), Some(&1));
        assert_eq!(snapshot.counts.get(&second.id.to_string()), Some(&1));

        // Selecting the active board clears only that project.
        app_state.agent_attention_set_view(Some(first.id), true);
        let snapshot = app_state.agent_attention_state();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&second.id.to_string()), Some(&1));
        assert!(!sink.events().last().unwrap().chime);

        // While unfocused events accumulate for the active project too.
        attention.set_focused(false);
        bump_attention(&app_state, first.id, 102, "ses_c");
        assert_eq!(app_state.agent_attention_state().total, 2);

        // Focus gained clears the active project only.
        attention.set_focused(true);
        let snapshot = app_state.agent_attention_state();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&second.id.to_string()), Some(&1));
        assert!(!sink.events().last().unwrap().chime);

        // The taskbar command forwards the total and description unchanged,
        // including the zero clear.
        app_state.agent_attention_set_taskbar_badge(1, "1 agent notification".to_string());
        app_state.agent_attention_set_taskbar_badge(0, String::new());
        assert_eq!(
            taskbar.updates(),
            vec![
                (1, "1 agent notification".to_string()),
                (0, String::new()),
            ]
        );

        // Deleting a project drops its counts while the other keeps its own.
        attention.set_focused(false);
        bump_attention(&app_state, first.id, 103, "ses_d");
        assert_eq!(app_state.agent_attention_state().total, 2);
        app_state.delete_project(first.id).unwrap();
        let snapshot = app_state.agent_attention_state();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&second.id.to_string()), Some(&1));
        assert!(!sink.events().last().unwrap().chime);

        // The database-switch reset clears everything silently.
        app_state.agent_attention_reset();
        assert_eq!(app_state.agent_attention_state().total, 0);
        let last = sink.events().last().unwrap().clone();
        assert_eq!(last.total, 0);
        assert!(!last.chime);
    }

    #[test]
    fn integration_off_clears_attention_counts() {
        let server = TestServer::start("agent-attention-integration-off");
        let sink = Arc::new(crate::agent_attention::RecordingSink::new());
        let attention = Arc::new(AttentionTracker::new(sink.clone()));
        let taskbar = Arc::new(RecordingTaskbar::new());
        let app_state =
            app_state_with_attention(Arc::clone(&server.client), attention, taskbar);
        app_state.persist_integration_enabled(true).unwrap();
        let project = app_state.add_project("Garden".to_string()).unwrap();
        bump_attention(&app_state, project.id, 101, "ses_a");
        assert_eq!(app_state.agent_attention_state().total, 1);

        app_state.persist_integration_enabled(false).unwrap();
        let integration = app_state.finish_integration_toggle(false).unwrap();
        assert!(!integration.enabled);
        assert_eq!(app_state.agent_attention_state().total, 0);
        let last = sink.events().last().unwrap().clone();
        assert_eq!(last.total, 0);
        assert!(!last.chime);
    }
}
