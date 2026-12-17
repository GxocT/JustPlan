//! App-side dispatch orchestration: the only module that knows both the
//! OpenCode client and the planner data.
//!
//! Dispatch, interrupt, status resolution, the event fan-out to the frontend
//! as `agent-event` events and the resync policy live here; `lib.rs` keeps
//! thin delegating commands and state wiring. The agent integration reads
//! nothing locally (design D15): the task-to-session mapping goes through
//! the mapping API operations (design D12), the dispatch working directory
//! through `agent_dispatch_target`, and the integration preference pair
//! through `setting_get`/`setting_set` — the module opens no database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::mpsc;

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};

use justplan_protocol::{
    AgentConnectionDto, AgentFollowContextDto, AgentMappingDto, AgentPermissionDto, AgentStatusDto,
    BoardDto, ProjectDto, TaskMessageDto,
};
use crate::agent_attention::AttentionTracker;
use crate::phase_contracts;
use crate::opencode::client::{self, ClientError, EventFrame};
use crate::opencode::events::{EventHandle, StreamMessage};
use crate::revision_poll::SyncMode;
use crate::server_client::ServerClient;
use crate::AppState;

/// The per-task single-flight registry, as app state: a task with a dispatch
/// in flight rejects a second activation, so a double click cannot send two
/// prompts. Held by `AppState` and injected into [`dispatch`], so tests own
/// their own registry.
pub(crate) type InFlight = Mutex<HashSet<i64>>;

/// Releases the task from the single-flight registry when the dispatch
/// finishes, whatever the outcome — a failed dispatch must not lock the task
/// out of its next attempt.
struct FlightGuard<'a> {
    registry: &'a InFlight,
    task_id: i64,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.registry.lock() {
            registry.remove(&self.task_id);
        }
    }
}

/// Turns a client failure into the message the card shows. The unavailable
/// cases name starting OpenCode as the fix (spec: dispatch reports an
/// unavailable state naming the fix, and the rest keeps working).
fn describe(error: ClientError) -> String {
    match error {
        ClientError::NoRegistration(_) => {
            "OpenCode is not running: start OpenCode and try again".to_string()
        }
        ClientError::BadUrl => {
            "the OpenCode service registration is not usable: restart OpenCode".to_string()
        }
        ClientError::Unreachable => {
            "the OpenCode service is not reachable: start OpenCode and try again".to_string()
        }
        ClientError::Unauthorized => {
            "OpenCode rejected the service credentials: restart OpenCode".to_string()
        }
        ClientError::Http(status) => format!("OpenCode answered with HTTP {status}"),
        ClientError::Malformed => "OpenCode answered with an unexpected payload".to_string(),
    }
}

// ---- integration settings ----

/// Settings keys for the agent integration, stored in the server's
/// `settings` table like every other preference (design D2): the choice
/// belongs to the active database and persists immediately. The client reads
/// and writes them through the `setting_get`/`setting_set` API operations —
/// the agent integration opens no database of its own (design D15, task 4.3).
/// The enabled flag is off by default ("1" turns it on); the provider
/// defaults to OpenCode, the only implemented provider.
pub(crate) const INTEGRATION_ENABLED_KEY: &str = "agent_integration_enabled";
pub(crate) const PROVIDER_KEY: &str = "agent_provider";
pub(crate) const DEFAULT_PROVIDER: &str = "opencode";

/// The status keys that carry a dispatch phase contract: dispatch is
/// available only from these (design D4). Every other status — the seeded
/// `backlog` and `done`, any custom key — refuses without a session. The
/// frontend mirrors the same five-key set; the pin test holds both sides.
pub(crate) const CONTRACT_STATUSES: [&str; 5] =
    ["explore", "propose", "apply", "verify", "archive"];

/// The error every agent command refuses with while the integration is off
/// (design D3); the existing per-card error surfacing shows it like any
/// other dispatch error.
pub(crate) const DISABLED_ERROR: &str = "agent integration is disabled";

/// The single-flight refusal of a second dispatch while one is already in
/// flight. Automatic continuation treats this race as a silent skip, matching
/// PLAY ignoring a busy card.
const IN_FLIGHT_ERROR: &str = "a dispatch for this task is already in progress";

/// The agent providers the application implements: the typed form of the
/// stored [`PROVIDER_KEY`] setting (design D2). The selector offers exactly
/// these, and every agent command resolves the stored value through
/// [`Provider::parse`] — a provider outside the set is refused, never acted
/// on. The enum grows as providers are implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    OpenCode,
}

impl Provider {
    /// Parses a stored provider value. Only the implemented providers parse;
    /// anything else is refused with the message the commands surface.
    pub(crate) fn parse(value: &str) -> Result<Provider, String> {
        match value {
            DEFAULT_PROVIDER => Ok(Provider::OpenCode),
            other => Err(format!("the agent provider {other} is not implemented")),
        }
    }
}

/// Reads one stored setting through the server API. An unset key answers
/// `null`; the server's failure message passes through unchanged.
fn read_setting(server: &ServerClient, key: &str) -> Result<Option<String>, String> {
    let body = server
        .call("setting_get", json!({ "key": key }))
        .map_err(|failure| failure.to_string())?;
    serde_json::from_value(body).map_err(|error| {
        format!("setting_get returned an unexpected payload: {error}")
    })
}

/// Writes one stored setting through the server API; the change persists
/// immediately, there is no save action.
fn write_setting(server: &ServerClient, key: &str, value: &str) -> Result<(), String> {
    server
        .call("setting_set", json!({ "key": key, "value": value }))
        .map_err(|failure| failure.to_string())?;
    Ok(())
}

/// Reads the stored integration preference: the enabled flag and the
/// selected provider, through the server API. A missing flag or an empty
/// provider falls back to the defaults — off / OpenCode — the same
/// absent-means-default rule the MCP settings follow, so existing databases
/// work untouched.
pub(crate) fn read_integration(server: &ServerClient) -> Result<(bool, String), String> {
    let enabled = read_setting(server, INTEGRATION_ENABLED_KEY)?.as_deref() == Some("1");
    let provider = read_setting(server, PROVIDER_KEY)?
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_PROVIDER.to_string());
    Ok((enabled, provider))
}

/// Persists the enabled flag through the server API. The change takes effect
/// immediately, there is no save action; turning it off sends no interrupt —
/// sessions already running on the provider keep running untracked (spec).
pub(crate) fn set_integration_enabled(
    server: &ServerClient,
    enabled: bool,
) -> Result<(), String> {
    write_setting(
        server,
        INTEGRATION_ENABLED_KEY,
        if enabled { "1" } else { "0" },
    )
}

/// Persists the selected provider through the server API. The write path
/// validates through [`Provider::parse`]: an unimplemented value is refused
/// and the stored selection remains (spec). The read side keeps the
/// absent/empty-means-default fallback for hand-edited databases, so existing
/// databases are untouched.
pub(crate) fn set_provider(server: &ServerClient, provider: &str) -> Result<(), String> {
    Provider::parse(provider)?;
    write_setting(server, PROVIDER_KEY, provider)
}

/// The single provider check for all five agent commands (design D2): reads
/// the stored provider through [`read_integration`]'s fallback and parses it.
/// An unimplemented stored selection is refused before any service call.
pub(crate) fn require_supported_provider(server: &ServerClient) -> Result<Provider, String> {
    let (_, provider) = read_integration(server)?;
    Provider::parse(&provider)
}

/// The gate every agent command passes first (design D3): while the
/// integration is off the command refuses with a clear error, before any
/// service call. The rest of the application keeps working.
pub(crate) fn require_integration_enabled(server: &ServerClient) -> Result<(), String> {
    let (enabled, _) = read_integration(server)?;
    if enabled {
        Ok(())
    } else {
        Err(DISABLED_ERROR.to_string())
    }
}

/// The shared refusal for every agent command (design D3): the integration
/// must be on, and the stored provider must be implemented. The four service
/// commands run this first, before any service call; the connection test runs
/// only the provider half — testing is how the integration gets turned on.
pub(crate) fn integration_gate(server: &ServerClient) -> Result<(), String> {
    require_integration_enabled(server)?;
    require_supported_provider(server)?;
    Ok(())
}

/// The four service commands' shared wiring (design D3): gate, then resolve
/// the registration, then act. The resolver and the action are injected so
/// the ordering is unit-testable behaviorally — the refusal happens before
/// either runs, and the action receives the resolved path. The gate reads the
/// stored pair through the server API (design D15, task 4.3): nothing on the
/// dispatch path opens a database.
pub(crate) fn gated_call<T>(
    server: &ServerClient,
    resolve_registration: impl FnOnce() -> Result<PathBuf, String>,
    action: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    integration_gate(server)?;
    let registration = resolve_registration()?;
    action(&registration)
}

// ---- the connection test ----

/// Maps the outcome of the provider's verify call onto the DTO the settings
/// screen renders (design D5): `ok` plus the service version when the test
/// succeeded, the stable machine reason code when it failed. The codes are
/// what the frontend maps to its catalog; nothing localized travels here.
/// An unsupported version carries the answer's version along, so the
/// failure reason can name it (spec).
pub(crate) fn connection_result(
    result: Result<String, crate::opencode::service::HealthError>,
) -> AgentConnectionDto {
    use crate::opencode::service::HealthError;
    match result {
        Ok(version) => AgentConnectionDto {
            ok: true,
            version: Some(version),
            reason: None,
        },
        Err(HealthError::UnsupportedVersion(version)) => AgentConnectionDto {
            ok: false,
            version: Some(version),
            reason: Some("unsupported-version".to_string()),
        },
        Err(error) => AgentConnectionDto {
            ok: false,
            version: None,
            reason: Some(reason_code(&error).to_string()),
        },
    }
}

/// The stable machine code for one verify failure. Every variant lands in
/// one of the six codes the frontend knows (design D5).
fn reason_code(error: &crate::opencode::service::HealthError) -> &'static str {
    use crate::opencode::service::{HealthError, RegistrationError};
    match error {
        // The registration file is absent: the provider is not running.
        HealthError::NoRegistration(RegistrationError::Missing) => "not-running",
        // The file cannot be read or parsed, the home directory is unknown,
        // or the URL is not dialable: the registration is not usable.
        HealthError::NoRegistration(_) | HealthError::BadUrl => "invalid-registration",
        HealthError::Unreachable => "unreachable",
        // 401 and 403 are both credential failures.
        HealthError::Unauthorized | HealthError::Forbidden => "auth-failed",
        // Another status, or an answer without a usable version.
        HealthError::Rejected(_) | HealthError::Malformed => "service-rejected",
        HealthError::UnsupportedVersion(_) => "unsupported-version",
    }
}

/// Reads the task's current run record — its most recent run — from the
/// server's database. The task id travels as the integer the API takes; a
/// task without runs answers `null`.
fn read_mapping(server: &ServerClient, task_id: i64) -> Result<Option<AgentMappingDto>, String> {
    let body = server
        .call("agent_mapping_get", json!({ "task_id": task_id }))
        .map_err(|failure| failure.to_string())?;
    serde_json::from_value(body).map_err(|error| {
        format!("agent_mapping_get returned an unexpected payload: {error}")
    })
}

/// Appends a run record for one task on the server. Written before the
/// prompt goes out, so a failed send leaves a known session on the record.
/// The written DTO is the client's own arguments back; it is ignored.
fn write_mapping(
    server: &ServerClient,
    task_id: i64,
    session_id: &str,
    directory: &str,
    dispatch_status: Option<&str>,
) -> Result<(), String> {
    server
        .call(
            "agent_mapping_set",
            json!({
                "task_id": task_id,
                "session_id": session_id,
                "directory": directory,
                "dispatch_status": dispatch_status,
            }),
        )
        .map_err(|failure| failure.to_string())?;
    Ok(())
}

/// Every task's most recent run — the server's answer for the status
/// resolution, the event filter and the project-delete hook.
fn list_mappings(server: &ServerClient) -> Result<Vec<AgentMappingDto>, String> {
    let body = server
        .call("agent_mapping_list", json!({}))
        .map_err(|failure| failure.to_string())?;
    serde_json::from_value(body).map_err(|error| {
        format!("agent_mapping_list returned an unexpected payload: {error}")
    })
}

/// Reads the narrow automatic-continuation context of a task through the
/// server: current task fields, project name and pending-ask state, with
/// stale asks repaired by the server's read.
fn read_follow_context(
    server: &ServerClient,
    task_id: i64,
) -> Result<AgentFollowContextDto, String> {
    let body = server
        .call("agent_follow_context", json!({ "task_id": task_id }))
        .map_err(|failure| failure.to_string())?;
    serde_json::from_value(body).map_err(|error| {
        format!("agent_follow_context returned an unexpected payload: {error}")
    })
}

/// Resolves the task's stored status key through the server: the dispatch
/// gate needs the stored key, never a localized label.
fn task_status(server: &ServerClient, task_id: i64) -> Result<String, String> {
    let body = server
        .call("task_status_get", json!({ "task_id": task_id }))
        .map_err(|failure| failure.to_string())?;
    serde_json::from_value(body).map_err(|error| {
        format!("task_status_get returned an unexpected payload: {error}")
    })
}

/// The project's working directory for a task, validated for dispatch: the
/// server resolves task→project→workdir (`agent_dispatch_target`, design
/// D15) and answers with the directory, or `null` when the project has none
/// set. The client keeps its own checks — the directory must be set, and it
/// must exist as a directory. A missing or stale path is a clear error, not
/// a service failure (spec), and no session is created.
fn dispatch_workdir(server: &ServerClient, task_id: i64) -> Result<String, String> {
    let body = server
        .call("agent_dispatch_target", json!({ "task_id": task_id }))
        .map_err(|failure| failure.to_string())?;
    let workdir = serde_json::from_value::<Option<String>>(body).map_err(|error| {
        format!("agent_dispatch_target returned an unexpected payload: {error}")
    })?
    .map(|dir| dir.trim().to_string())
    .filter(|dir| !dir.is_empty())
    .ok_or_else(|| {
        "the project has no working directory: set one before dispatching".to_string()
    })?;
    if !Path::new(&workdir).is_dir() {
        return Err(format!(
            "the working directory {workdir} does not exist or is not a directory"
        ));
    }
    Ok(workdir)
}

/// Dispatches a task: gates the status against the phase contracts,
/// validates the working directory, creates a fresh session in it — every
/// execute opens its own session, no session is ever reused — appends the
/// run record on the server, then sends the prompt under the per-task
/// single-flight guard. The prompt carries a fresh idempotency id per
/// attempt, so the send itself is retry-safe; the board column is never
/// touched — task status changes come only from the agent's MCP write-back.
pub(crate) fn dispatch(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    prompt_text: &str,
    attention: &AttentionTracker,
    registry: &InFlight,
) -> Result<(), String> {
    // Single-flight: one dispatch in flight per task; a second activation
    // while the first runs is rejected, never queued into a second prompt.
    {
        let mut registry = registry.lock().map_err(|e| e.to_string())?;
        if !registry.insert(task_id) {
            return Err(IN_FLIGHT_ERROR.to_string());
        }
    }
    let _guard = FlightGuard {
        registry,
        task_id,
    };

    // The status gate: dispatch needs a phase contract. A status without
    // one — backlog, done, any custom key — refuses before any session is
    // created (design D4).
    let status = task_status(server, task_id)?;
    if !CONTRACT_STATUSES.contains(&status.as_str()) {
        return Err(format!(
            "the status {status} has no dispatch contract: dispatch works only from explore, propose, apply, verify and archive"
        ));
    }

    let workdir = dispatch_workdir(server, task_id)?;
    // A fresh session in the current working directory; the run record is
    // appended before the send, and every earlier session is left untouched.
    let session = client::create_session(registration_path, &workdir).map_err(describe)?;
    write_mapping(server, task_id, &session.id, &workdir, Some(&status))?;

    let message_id = client::fresh_message_id();
    client::send_prompt(registration_path, &session.id, prompt_text, &message_id)
        .map_err(describe)?;
    // The dispatch prompt is message zero of the thread: stored under the
    // same id the service stored it under, so the backfill reconciles this
    // row instead of duplicating it. Send first, persist second — a failed
    // persistence surfaces as an error, the prompt already went out.
    append_message(
        server,
        task_id,
        Some(&session.id),
        "user",
        "prompt",
        prompt_text,
        &message_id,
    )?;
    // A new run abandons any question left open by the previous one.
    resolve_pending_asks_after_delivery(server, task_id, attention)
}

/// Interrupts the mapped session's active run. Interrupting never moves the
/// task between board columns (spec); the interrupted status arrives through
/// the event stream, not from this call.
pub(crate) fn interrupt(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    attention: &AttentionTracker,
) -> Result<(), String> {
    let mapping = read_mapping(server, task_id)?
        .ok_or_else(|| "this task has no OpenCode session to interrupt".to_string())?;
    client::interrupt_session(registration_path, &mapping.session_id).map_err(describe)?;
    // The user's own STOP must not raise an attention event when the
    // interrupted frame arrives.
    attention.suppress_session(&mapping.session_id);
    // An abandoned question does not outlive the interrupted session.
    resolve_pending_asks_after_delivery(server, task_id, attention)
}

/// Sends the user's decision for one of a task's pending permission requests.
/// A request already resolved in another OpenCode client is stale: an ordinary
/// outcome the approval view treats as done, never an error (spec). The
/// decision is `once` or `reject`; "always" is deliberately not offered.
pub(crate) fn reply_permission(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    request_id: &str,
    allow: bool,
) -> Result<(), String> {
    let mapping = read_mapping(server, task_id)?
        .ok_or_else(|| "this task has no OpenCode session".to_string())?;
    let decision = if allow {
        client::PermissionDecision::Once
    } else {
        client::PermissionDecision::Reject
    };
    // Stale and Applied both resolve as success: the overlay closes either
    // way and the status resync tells the card what happened.
    client::reply_permission(registration_path, &mapping.session_id, request_id, decision)
        .map_err(describe)?;
    Ok(())
}

/// Appends one message to the task's thread through the server: the
/// thread's write side, shared by the dispatch prompt persistence and the
/// follow-up send. The service stored the message under `message_id`, and
/// that id is the thread's key for it — a repeat stores nothing new.
fn append_message(
    server: &ServerClient,
    task_id: i64,
    session_id: Option<&str>,
    role: &str,
    kind: &str,
    text: &str,
    message_id: &str,
) -> Result<(), String> {
    server
        .call(
            "task_message_append",
            json!({
                "task_id": task_id,
                "session_id": session_id,
                "role": role,
                "kind": kind,
                "text": text,
                "oc_message_id": message_id,
            }),
        )
        .map_err(|failure| failure.to_string())?;
    Ok(())
}

/// Resolves the task's pending ask questions after a user action was
/// delivered, and clears the attention observation so the next ask is a
/// fresh transition into waiting. Only called once delivery succeeded: a
/// failed action leaves every question pending with its error.
fn resolve_pending_asks_after_delivery(
    server: &ServerClient,
    task_id: i64,
    attention: &AttentionTracker,
) -> Result<(), String> {
    server
        .call("task_message_resolve_asks", json!({ "task_id": task_id }))
        .map_err(|failure| failure.to_string())?;
    attention.question_answered(task_id);
    Ok(())
}

/// Sends a follow-up to the task's latest session and appends it to the
/// thread — send first, persist second: an undeliverable send enters
/// nothing and shows its error, and the fresh idempotency id makes the
/// send itself retry-safe. A 404 — the session is gone — creates a fresh
/// unseeded session in the project's working directory and sends there;
/// the thread keeps its old messages under their old session ids (spec).
/// Once delivered, every pending ask question of the task is resolved.
pub(crate) fn send_follow_up(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    text: &str,
    attention: &AttentionTracker,
) -> Result<(), String> {
    let mapping = read_mapping(server, task_id)?
        .ok_or_else(|| "this task has no OpenCode session".to_string())?;
    let message_id = client::fresh_message_id();
    let session_id =
        match client::send_prompt(registration_path, &mapping.session_id, text, &message_id) {
            Ok(()) => mapping.session_id,
            Err(ClientError::Http(404)) => {
                // The session is gone from the service: a fresh session in
                // the current working directory carries the follow-up —
                // unseeded, without thread history — and the mapping is
                // replaced (spec).
                let workdir = dispatch_workdir(server, task_id)?;
                let session =
                    client::create_session(registration_path, &workdir).map_err(describe)?;
                write_mapping(server, task_id, &session.id, &workdir, None)?;
                client::send_prompt(registration_path, &session.id, text, &message_id)
                    .map_err(describe)?;
                session.id
            }
            Err(error) => return Err(describe(error)),
        };
    append_message(
        server,
        task_id,
        Some(&session_id),
        "user",
        "prompt",
        text,
        &message_id,
    )?;
    // Any delivered reply closes every pending question of the task.
    resolve_pending_asks_after_delivery(server, task_id, attention)
}

/// Answers one pending ask question: resolves the question's task, sends
/// the answer through the follow-up route (latest session, fresh unseeded
/// session on 404, send-first-persist-second) and resolves every pending
/// question only once the delivery succeeded — an undeliverable answer
/// leaves it pending with its error visible, and a question that is not
/// pending anymore is refused before anything is sent (design D4).
pub(crate) fn answer_question(
    server: &ServerClient,
    registration_path: &Path,
    question_id: &str,
    text: &str,
    attention: &AttentionTracker,
) -> Result<(), String> {
    let body = server
        .call("task_message_get", json!({ "id": question_id }))
        .map_err(|failure| failure.to_string())?;
    let question: Option<TaskMessageDto> = serde_json::from_value(body).map_err(|error| {
        format!("task_message_get returned an unexpected payload: {error}")
    })?;
    let question = question.ok_or_else(|| "this question no longer exists".to_string())?;
    if question.kind.as_deref() != Some("ask_question") || question.answered_at.is_some() {
        return Err("this question is not awaiting an answer".to_string());
    }
    // The delegated follow-up resolves every pending ask question of the
    // task and clears the attention observation after delivery.
    send_follow_up(server, registration_path, question.task_id, text, attention)?;
    // The marking does not bump the revision, so the next sync may not run
    // before a new ask arrives: clear the observation here so the next ask is
    // a fresh transition into waiting.
    attention.question_answered(question.task_id);
    Ok(())
}

/// Resolves every mapped task's current state from the service: the session
/// outcome, the pending permission requests and the pending ask questions.
/// The event stream is live-only, so this is the resync source after a gap
/// or a restart. Per-task failures travel as the row's `error` — one
/// unreachable session never loses the others.
pub(crate) fn agent_statuses(
    server: &ServerClient,
    registration_path: &Path,
) -> Result<Vec<AgentStatusDto>, String> {
    // The pending asks are database state: the derivation reads them here so
    // a pending question survives restarts and reconnect resyncs and never
    // depends on the session state (design D5).
    let pending_tasks: Vec<i64> = {
        let body = server
            .call("task_message_pending_ask_tasks", json!({}))
            .map_err(|failure| failure.to_string())?;
        serde_json::from_value(body).map_err(|error| {
            format!("task_message_pending_ask_tasks returned an unexpected payload: {error}")
        })?
    };
    let mut statuses = Vec::new();
    for AgentMappingDto {
        task_id,
        session_id,
        ..
    } in list_mappings(server)?
    {
        let mut outcome = None;
        let mut permissions = Vec::new();
        let mut error = None;
        match client::get_session(registration_path, &session_id) {
            Ok(session) => outcome = session.outcome,
            Err(client_error) => error = Some(describe(client_error)),
        }
        // Pending approvals are fetched only for a session that answered:
        // they are what the card shows while the agent waits.
        if error.is_none() {
            match client::list_permissions(registration_path, &session_id) {
                Ok(requests) => {
                    permissions = requests
                        .into_iter()
                        .map(|request| AgentPermissionDto {
                            id: request.id,
                            action: request.action,
                            resources: request.resources,
                            message: request.message,
                        })
                        .collect();
                }
                Err(client_error) => error = Some(describe(client_error)),
            }
        }
        statuses.push(AgentStatusDto {
            task_id,
            session_id,
            outcome,
            permissions,
            pending_question: pending_tasks.contains(&task_id),
            error,
        });
    }
    Ok(statuses)
}

/// Best-effort hook before a task delete: interrupts the mapped run while
/// the mapping still exists, so no orphan keeps working on a deleted task.
/// A failure is reported, never returned — a board operation must not be
/// held hostage by an external service; the server's delete cascades the
/// mapping away either way.
pub(crate) fn before_task_delete(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    attention: &AttentionTracker,
) {
    match read_mapping(server, task_id) {
        Ok(Some(mapping)) => {
            match client::interrupt_session(registration_path, &mapping.session_id) {
                Ok(()) => attention.suppress_session(&mapping.session_id),
                Err(error) => {
                    // A session gone from the service has nothing to interrupt;
                    // anything else is worth a line, but never the delete.
                    if !matches!(error, ClientError::Http(404)) {
                        eprintln!(
                            "agent_dispatch: could not interrupt the run of task {task_id}: {}",
                            describe(error)
                        );
                    }
                }
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!(
            "agent_dispatch: could not read the mapping of task {task_id}: {error}"
        ),
    }
}

/// The task ids of one project that carry a mapping: the board gives the
/// project's tasks and the mapping list the runs, and the intersection is
/// what the delete is about to cascade away.
fn mapped_task_ids_of_project(
    server: &ServerClient,
    project_id: i64,
) -> Result<Vec<i64>, String> {
    let body = server
        .call("board_get", json!({ "project_id": project_id }))
        .map_err(|failure| failure.to_string())?;
    let board: BoardDto = serde_json::from_value(body).map_err(|error| {
        format!("board_get returned an unexpected payload: {error}")
    })?;
    let task_ids: HashSet<i64> = board
        .columns
        .iter()
        .flat_map(|column| column.tasks.iter())
        .map(|task| task.id)
        .collect();
    Ok(list_mappings(server)?
        .into_iter()
        .filter(|mapping| task_ids.contains(&mapping.task_id))
        .map(|mapping| mapping.task_id)
        .collect())
}

/// The project variant of [`before_task_delete`]: every mapped run of the
/// project, before the cascade takes the tasks and their mappings away.
pub(crate) fn before_project_delete(
    server: &ServerClient,
    registration_path: &Path,
    project_id: i64,
    attention: &AttentionTracker,
) {
    let task_ids = match mapped_task_ids_of_project(server, project_id) {
        Ok(task_ids) => task_ids,
        Err(error) => {
            eprintln!(
                "agent_dispatch: could not list the runs of project {project_id}: {error}"
            );
            return;
        }
    };
    for task_id in task_ids {
        before_task_delete(server, registration_path, task_id, attention);
    }
}

// ---- the event pipeline ----

/// The event name the frontend listens on for agent state. The payload
/// carries a `kind` discriminator: `"event"` for a stream frame of a mapped
/// session, `"status"` for a resolved status push (startup and resync).
pub(crate) const AGENT_EVENT: &str = "agent-event";

/// Somewhere agent events can be emitted: the Tauri window event in
/// production, a recorder in tests. The fan-out needs the host handle, which
/// stays out of the client module — this is the seam.
pub(crate) trait EventSink {
    fn emit(&self, payload: Value);
}

/// The production sink: emits [`AGENT_EVENT`] on the Tauri event bus. An
/// emit failure is logged, never returned — the stream keeps running.
struct AppSink(AppHandle);

impl EventSink for AppSink {
    fn emit(&self, payload: Value) {
        if let Err(error) = self.0.emit(AGENT_EVENT, payload) {
            eprintln!("agent_dispatch: could not emit {AGENT_EVENT}: {error}");
        }
    }
}

/// The mapping a session belongs to: the reverse side of the run log, read
/// from the server's list of mappings.
fn mapping_of_session(
    server: &ServerClient,
    session_id: &str,
) -> Result<Option<AgentMappingDto>, String> {
    Ok(list_mappings(server)?
        .into_iter()
        .find(|mapping| mapping.session_id == session_id))
}

/// The per-pipeline automatic-continuation state: the session ids whose live
/// successful completion was already observed. A session id is consumed
/// before any gate or dispatch attempt, so duplicate frames can never retry a
/// skipped or failed automatic dispatch.
#[derive(Default)]
pub(crate) struct AutoFollow {
    consumed: Mutex<HashSet<String>>,
}

impl AutoFollow {
    /// Marks a session id consumed; returns true only on the first live
    /// successful frame for it.
    fn consume(&self, session_id: &str) -> bool {
        match self.consumed.lock() {
            Ok(mut consumed) => consumed.insert(session_id.to_string()),
            Err(_) => false,
        }
    }
}

/// Emits one resolved status snapshot with the existing wire shape.
fn emit_status_snapshot(
    sink: &dyn EventSink,
    task_id: i64,
    session_id: &str,
    outcome: Option<&str>,
    error: Option<String>,
) {
    sink.emit(json!({
        "kind": "status",
        "status": {
            "taskId": task_id,
            "sessionId": session_id,
            "outcome": outcome,
            "permissions": [],
            "pendingQuestion": false,
            "error": error,
        },
    }));
}

/// Evaluates automatic continuation for one live successful completion:
/// forward target from the run's recorded dispatch status, current card
/// status equals the target, no pending ask, integration enabled with a
/// supported provider, and no dispatch already in flight for the task. On a
/// successful dispatch one running status snapshot is pushed; a failed
/// attempt is surfaced through a status snapshot carrying the error and is
/// never retried.
fn auto_follow_after_success(
    sink: &dyn EventSink,
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    completed_session_id: &str,
    dispatch_status: Option<&str>,
    attention: &AttentionTracker,
    registry: &InFlight,
) -> Result<(), String> {
    let Some(origin) = dispatch_status else {
        return Ok(());
    };
    let Some(target) = phase_contracts::forward_target(origin) else {
        return Ok(());
    };
    if !CONTRACT_STATUSES.contains(&target) {
        return Ok(());
    }
    let context = read_follow_context(server, task_id)?;
    if context.task.status != target {
        return Ok(());
    }
    if context.pending_question {
        return Ok(());
    }
    let (enabled, provider) = read_integration(server)?;
    if !enabled || Provider::parse(&provider).is_err() {
        return Ok(());
    }
    match registry.lock() {
        Ok(in_flight) if in_flight.contains(&task_id) => return Ok(()),
        Ok(_) => {}
        Err(_) => return Ok(()),
    }
    let Some(prompt) = phase_contracts::render(target, &context.task, &context.project_name)
    else {
        return Ok(());
    };
    match dispatch(
        server,
        registration_path,
        task_id,
        &prompt,
        attention,
        registry,
    ) {
        Ok(()) => {
            let mapping = read_mapping(server, task_id)?.ok_or_else(|| {
                format!("agent_mapping_get returned no run for task {task_id} after automatic dispatch")
            })?;
            emit_status_snapshot(sink, task_id, &mapping.session_id, None, None);
            Ok(())
        }
        Err(error) if error == IN_FLIGHT_ERROR => Ok(()),
        Err(error) => {
            emit_status_snapshot(
                sink,
                task_id,
                completed_session_id,
                Some("succeeded"),
                Some(error),
            );
            Ok(())
        }
    }
}

/// Forwards one stream frame to the frontend when it belongs to a mapped
/// session, and feeds the attention tracker before the fan-out. Events of
/// unmapped sessions are dropped: they belong to the user's other OpenCode
/// clients, not to a JustPlan card. The lookup is a server read: with the
/// server away nothing resolves, and the failure travels to the pipeline's
/// log line — the state recovers with the next resync once the server
/// answers again. A live successful execution completion of a phase run also
/// evaluates automatic continuation after the terminal backfill; startup and
/// reconnect resync snapshots never pass through here.
pub(crate) fn forward_event(
    sink: &dyn EventSink,
    server: &ServerClient,
    registration_path: &Path,
    frame: &EventFrame,
    attention: &AttentionTracker,
    registry: &InFlight,
    follow: &AutoFollow,
) -> Result<(), String> {
    let Some(session_id) = frame.data.get("sessionID").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(mapping) = mapping_of_session(server, session_id)? else {
        return Ok(());
    };
    let task_id = mapping.task_id;
    attention.apply_frame(&mapping, frame);
    sink.emit(json!({
        "kind": "event",
        "taskId": task_id,
        "event": frame.event_type,
        "data": frame.data,
    }));
    // Execution end: the run is over and the service's history now carries
    // everything it produced, so the thread reconciles right away — the
    // trigger the spec names next to startup and the reconnect resync. The
    // registration re-resolves inside every client call, so the pipeline's
    // path stays correct across service restarts; a failure is logged,
    // never returned — the frame already reached the frontend and the next
    // trigger retries.
    if matches!(
        frame.event_type.as_str(),
        "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
    ) {
        if let Err(error) = backfill_thread(server, registration_path, task_id, session_id) {
            eprintln!(
                "agent_dispatch: could not backfill the thread of task {task_id} after the run ended: {error}"
            );
        }
    }
    if frame.event_type == "session.execution.succeeded" && follow.consume(session_id) {
        auto_follow_after_success(
            sink,
            server,
            registration_path,
            task_id,
            session_id,
            mapping.dispatch_status.as_deref(),
            attention,
            registry,
        )?;
    }
    Ok(())
}

/// Resolves every mapped task's state from the service and pushes it to the
/// frontend: the startup push and the resync after any connection gap or
/// reconnect. The stream is live-only with no replay, so this is the only
/// source of state missed during a gap; every mapped session is resynced —
/// which events were missed is unknown, and the resolve is cheap.
pub(crate) fn resync_statuses(
    sink: &dyn EventSink,
    server: &ServerClient,
    registration_path: &Path,
    attention: &AttentionTracker,
) {
    match agent_statuses(server, registration_path) {
        Ok(statuses) => {
            // Startup and reconnect snapshots only baseline the tracker;
            // they never create attention events or chime.
            attention.apply_snapshots(&statuses);
            for status in statuses {
                sink.emit(json!({ "kind": "status", "status": status }));
            }
        }
        Err(error) => {
            eprintln!("agent_dispatch: could not resync agent statuses: {error}");
        }
    }
}

/// Applies one revision-poll sync round: reads pending asks, mappings and the
/// project list outside the tracker lock, then hands them to the tracker.
/// Any read failure leaves counts and observations untouched for the next
/// round. While the integration is off nothing is recorded at all.
pub(crate) fn sync_attention(
    server: &ServerClient,
    attention: &AttentionTracker,
    mode: SyncMode,
) {
    if matches!(mode, SyncMode::None) {
        return;
    }
    match read_integration(server) {
        Ok((true, _)) => {}
        Ok((false, _)) => return,
        Err(error) => {
            eprintln!("agent_dispatch: could not read the integration preference for attention sync: {error}");
            return;
        }
    }
    let pending_tasks: Vec<i64> = match server.call("task_message_pending_ask_tasks", json!({})) {
        Ok(body) => match serde_json::from_value(body) {
            Ok(pending) => pending,
            Err(error) => {
                eprintln!(
                    "agent_dispatch: task_message_pending_ask_tasks returned an unexpected payload: {error}"
                );
                return;
            }
        },
        Err(failure) => {
            eprintln!("agent_dispatch: could not read the pending asks for attention sync: {failure}");
            return;
        }
    };
    let mappings = match list_mappings(server) {
        Ok(mappings) => mappings,
        Err(error) => {
            eprintln!("agent_dispatch: could not list the mappings for attention sync: {error}");
            return;
        }
    };
    let projects: Vec<ProjectDto> = match server.call("project_list", json!({})) {
        Ok(body) => match serde_json::from_value(body) {
            Ok(projects) => projects,
            Err(error) => {
                eprintln!("agent_dispatch: project_list returned an unexpected payload: {error}");
                return;
            }
        },
        Err(failure) => {
            eprintln!("agent_dispatch: could not read the projects for attention sync: {failure}");
            return;
        }
    };
    let project_ids: Vec<i64> = projects.iter().map(|project| project.id).collect();
    attention.apply_sync(mode, &mappings, &pending_tasks, &project_ids);
}

// ---- the thread backfill ----

/// Reconciles one session's message history into the task's thread: the
/// history is fetched through the client (text parts only) and upserted by
/// message id on the server. Repeats are harmless — the partial unique
/// index makes the second write a no-op — so every trigger runs the same
/// reconcile without coordination, and a failure loses nothing: the next
/// trigger retries the whole history.
pub(crate) fn backfill_thread(
    server: &ServerClient,
    registration_path: &Path,
    task_id: i64,
    session_id: &str,
) -> Result<(), String> {
    let messages =
        client::list_session_messages(registration_path, session_id).map_err(describe)?;
    server
        .call(
            "task_message_backfill",
            json!({
                "task_id": task_id,
                "session_id": session_id,
                "messages": messages
                    .iter()
                    .map(|message| json!({
                        "id": message.id,
                        "role": message.role.as_str(),
                        "text": message.text,
                        "createdAt": message.created_at,
                    }))
                    .collect::<Vec<_>>(),
            }),
        )
        .map_err(|failure| failure.to_string())?;
    Ok(())
}

/// Reconciles every mapped session's thread: the startup pass and the pass
/// after every reconnect resync. Per-session failures are logged and
/// skipped — one unreachable session never loses the others.
pub(crate) fn backfill_threads(server: &ServerClient, registration_path: &Path) {
    match list_mappings(server) {
        Ok(mappings) => {
            for AgentMappingDto {
                task_id,
                session_id,
                ..
            } in mappings
            {
                if let Err(error) =
                    backfill_thread(server, registration_path, task_id, &session_id)
                {
                    eprintln!(
                        "agent_dispatch: could not backfill the thread of task {task_id}: {error}"
                    );
                }
            }
        }
        Err(error) => {
            eprintln!(
                "agent_dispatch: could not list the mappings for the thread backfill: {error}"
            );
        }
    }
}

/// Drains the stream messages until the stop flag is set or the sender drops
/// (design D1): every received message is checked against the stop flag
/// first, so a pipeline that was stopped forwards nothing more — even while
/// its stream thread is still alive on a healthy read. Breaking leaves the
/// receiver for the caller to drop, so the stream thread's next send fails
/// and it ends.
fn drain_until_stopped(
    receiver: &mpsc::Receiver<StreamMessage>,
    stopper: &EventHandle,
    mut handle: impl FnMut(StreamMessage),
) {
    while let Ok(message) = receiver.recv() {
        if stopper.is_stopped() {
            break;
        }
        handle(message);
    }
}

/// Starts the event pipeline: the client's stream thread plus a consumer
/// thread that filters frames by mapped session, emits `agent-event` to the
/// frontend, resyncs after every gap and pushes the initial statuses at
/// startup. The mappings are re-read from the server per message; the
/// pipeline never holds a mapping across messages. While the pipeline is
/// stopped the consumer forwards nothing more (design D1): off stops
/// tracking even when the stream thread outlives the stop signal.
///
/// Returns the stream's stop handle for the managed lifecycle state (design
/// D4), or `None` when the registration path cannot be resolved: without it
/// the stream can never connect, so there is nothing to hold. The pipeline
/// runs only while the integration is enabled — [`sync_pipeline_on_connect`]
/// is the startup decision, taken on the server-connection transition.
pub(crate) fn spawn_event_pipeline(app: AppHandle) -> Option<EventHandle> {
    let registration_path = match crate::opencode::service::registration_path() {
        Ok(path) => path,
        Err(error) => {
            // Without a registration path the stream can never connect; the
            // commands keep resolving it per call, so nothing else breaks.
            eprintln!("agent_dispatch: no OpenCode service registration ({error}); the event pipeline stays idle");
            return None;
        }
    };
    let (sender, receiver) = mpsc::channel();
    let stream = EventHandle::spawn(registration_path.clone(), sender);
    // The consumer signals the stream too when its receiver finally drops,
    // so it holds its own clone of the handle.
    let stopper = stream.clone();
    std::thread::spawn(move || {
        let sink = AppSink(app.clone());
        let state = app.state::<AppState>();
        let attention = Arc::clone(state.attention());
        let follow = AutoFollow::default();
        // The initial push: the frontend also fetches statuses on board
        // load; this covers windows and late listeners. A pipeline already
        // stopped before its first message pushes nothing — off stops
        // tracking, even here (design D1). The thread backfill runs with
        // it: the startup pass over every mapped session.
        if !stopper.is_stopped() {
            resync_statuses(&sink, state.server(), &registration_path, &attention);
            backfill_threads(state.server(), &registration_path);
        }
        drain_until_stopped(&receiver, &stopper, |message| {
            let outcome = match message {
                StreamMessage::Event(frame) => forward_event(
                    &sink,
                    state.server(),
                    &registration_path,
                    &frame,
                    &attention,
                    state.agent_in_flight(),
                    &follow,
                ),
                StreamMessage::Gap => {
                    resync_statuses(&sink, state.server(), &registration_path, &attention);
                    backfill_threads(state.server(), &registration_path);
                    Ok(())
                }
            };
            if let Err(error) = outcome {
                eprintln!("agent_dispatch: event handling failed: {error}");
            }
        });
        // The drain ended: the stream thread ended or the stop was signalled;
        // signal it too, so the stream winds down as well.
        stopper.stop();
    });
    Some(stream)
}

/// The flag-driven spawn/stop decision over the pipeline slot (design D4):
/// while enabled the pipeline is spawned when none runs yet; while disabled
/// the running handle is stopped and released. Stopping never interrupts
/// sessions running on the provider — the app just stops tracking them
/// until the switch is back on (spec). Split from the Tauri wiring so the
/// decision is unit-testable; `EventHandle::stop` ends the stream thread
/// (covered by `stop_ends_the_stream_thread`).
pub(crate) fn sync_pipeline_slot(
    slot: &mut Option<EventHandle>,
    enabled: bool,
    spawn: impl FnOnce() -> Option<EventHandle>,
) {
    if enabled {
        if slot.is_none() {
            *slot = spawn();
        }
    } else if let Some(handle) = slot.take() {
        handle.stop();
    }
}

/// The connection-transition spawn decision (design D15, task 4.3): the
/// stored pair reads through the server API, so the pipeline can only be
/// spawned while the server answers — the slot stays empty while the server
/// is unavailable, which is honest because the pipeline reads its mappings
/// through the API anyway. A failed read leaves the slot untouched; an
/// enabled pair spawns when none runs yet, a disabled pair releases a
/// running handle (the state a server restart re-derives).
///
/// The read runs before the slot lock is taken, and that order is load-
/// bearing: a failed read records a connection state change, and the
/// transition hook runs on the calling thread. A caller that held the lock
/// across the read would meet the hook's own lock on the same mutex and the
/// thread would wait on itself — the startup deadlock the app hit when the
/// server was still coming up while the first setup decision ran. Reading
/// first keeps every lock acquisition short and sequential: a re-entered
/// hook finds the mutex free, applies its own decision, and returns.
pub(crate) fn sync_pipeline_on_connect(
    server: &ServerClient,
    slot: &Mutex<Option<EventHandle>>,
    spawn: impl FnOnce() -> Option<EventHandle>,
) {
    let (enabled, _) = match read_integration(server) {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("agent_dispatch: could not read the integration preference: {error}");
            return;
        }
    };
    if let Ok(mut current) = slot.lock() {
        sync_pipeline_slot(&mut current, enabled, spawn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::testutil::{
        RecordedRequest, read_request, registration_json, status_response, Stub,
        TempRegistration,
    };
    use crate::server_client::{mode_cell, Mode};
    use crate::server_test_harness::{TestServer, client_folder, resolver_for, shutdown};
    use justplan_core::db;
    use justplan_protocol::{ProjectDto, TaskDto, TaskMessageDto};
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;

    fn test_attention() -> AttentionTracker {
        AttentionTracker::new(Arc::new(crate::agent_attention::RecordingSink::new()))
    }

    fn attention_with_sink() -> (AttentionTracker, Arc<crate::agent_attention::RecordingSink>) {
        let sink = Arc::new(crate::agent_attention::RecordingSink::new());
        (AttentionTracker::new(sink.clone()), sink)
    }

    /// A real directory to point a project at.
    fn real_dir(tag: &str) -> String {
        db::temp_dir(tag).display().to_string()
    }

    /// A project on the server's database; returns its id.
    fn server_project(server: &TestServer, name: &str) -> i64 {
        let project: ProjectDto = serde_json::from_value(
            server
                .client
                .call("project_add", json!({ "name": name }))
                .unwrap(),
        )
        .unwrap();
        project.id
    }

    /// A task in one of the server's projects; returns its id.
    fn server_task(server: &TestServer, project_id: i64) -> i64 {
        let task: TaskDto = serde_json::from_value(
            server
                .client
                .call(
                    "task_add",
                    json!({
                        "project_id": project_id,
                        "status": "propose",
                        "title": "Water plants",
                        "description": "Morning routine",
                    }),
                )
                .unwrap(),
        )
        .unwrap();
        task.id
    }

    /// A task in one of the server's projects at a given status; returns
    /// its id.
    fn server_task_in(server: &TestServer, project_id: i64, status: &str) -> i64 {
        let task: TaskDto = serde_json::from_value(
            server
                .client
                .call(
                    "task_add",
                    json!({
                        "project_id": project_id,
                        "status": status,
                        "title": "Water plants",
                        "description": "Morning routine",
                    }),
                )
                .unwrap(),
        )
        .unwrap();
        task.id
    }

    /// A project and one task in it, on the server's database: the mappings
    /// are server data now and its foreign key requires the task there.
    fn server_twin(server: &TestServer) -> (i64, i64) {
        let project_id = server_project(server, "Garden");
        let task_id = server_task(server, project_id);
        (project_id, task_id)
    }

    /// The server-side seed a dispatch runs against: a project whose working
    /// directory is `workdir` (empty leaves it unset), plus one task in it;
    /// returns the project and task ids. The dispatch target resolves through
    /// the server now (design D15), so the working directory lives in the
    /// server's database, not a local one.
    fn server_task_with(server: &TestServer, workdir: &str) -> (i64, i64) {
        let project_id = server_project(server, "Garden");
        if !workdir.is_empty() {
            server
                .client
                .call(
                    "project_update",
                    json!({
                        "id": project_id,
                        "name": "Garden",
                        "color_index": 0,
                        "workdir": workdir,
                    }),
                )
                .unwrap();
        }
        let task_id = server_task(server, project_id);
        (project_id, task_id)
    }

    /// A minimal session-create answer: a fresh session, no outcome.
    const CREATED: &str = r#"{"data":{"id":"ses_new"}}"#;
    /// A minimal prompt answer: the stored inbox item.
    const PROMPTED: &str = r#"{"data":{"id":"msg_stored"}}"#;
    /// An empty session-history page: backfill finds nothing to reconcile.
    const EMPTY_HISTORY: &str = r#"{"data":[]}"#;
    /// An interrupt answer.
    const INTERRUPTED: &str = r#"{"interrupted":true}"#;

    /// A stream frame with the envelope's required id and type.
    fn stream_frame(event_type: &str, session_id: &str) -> EventFrame {
        EventFrame::parse(&format!(
            r#"{{"id":"evt_live","type":"{event_type}","data":{{"sessionID":"{session_id}"}}}}"#
        ))
        .unwrap()
    }

    /// A project named `project_name` with an optional working directory and
    /// one task in it at `status`; returns `(project_id, task_id)`.
    fn project_task_at(
        server: &TestServer,
        project_name: &str,
        workdir: Option<&str>,
        status: &str,
    ) -> (i64, i64) {
        let project_id = server_project(server, project_name);
        if let Some(workdir) = workdir {
            server
                .client
                .call(
                    "project_update",
                    json!({
                        "id": project_id,
                        "name": project_name,
                        "color_index": 0,
                        "workdir": workdir,
                    }),
                )
                .unwrap();
        }
        let task_id = server_task_in(server, project_id, status);
        (project_id, task_id)
    }

    /// The task's current status key as stored on the server.
    fn stored_status(server: &TestServer, task_id: i64) -> String {
        task_status(&server.client, task_id).unwrap()
    }

    fn stored_thread(server: &TestServer, task_id: i64) -> Vec<TaskMessageDto> {
        thread_of(server, task_id)
    }

    #[test]
    fn dispatch_creates_a_session_in_the_workdir_and_sends_the_prompt() {
        let workdir = real_dir("dispatch-create-dir");
        let server = TestServer::start("dispatch-create-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        let stub = Stub::start(vec![
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-create", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&server.client, &temp.path, task_id, "Apply task T-42", &test_attention(), &registry)
            .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        // The session is created in the project's working directory.
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": workdir } })
        );
        // The prompt goes to the new session with the rendered text.
        assert_eq!(requests[1].path, "/api/session/ses_new/prompt");
        let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(body["text"], serde_json::json!("Apply task T-42"));
        assert!(body["id"].as_str().unwrap().starts_with("msg_"));
        // The mapping is persisted on the server with its directory.
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_new");
        assert_eq!(mapping.directory, workdir);
        // A phase dispatch records the status it passed the gate with.
        assert_eq!(mapping.dispatch_status.as_deref(), Some("propose"));
        stub.stop();
    }

    #[test]
    fn dispatch_without_a_working_directory_fails_and_creates_no_session() {
        let server = TestServer::start("dispatch-noworkdir-server");
        let (_project_id, task_id) = server_task_with(&server, "");
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("dispatch-noworkdir", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        let error = dispatch(&server.client, &temp.path, task_id, "text", &test_attention(), &registry)
            .unwrap_err();
        assert!(error.contains("working directory"), "unexpected error: {error}");
        // No session was created: the service was never called.
        assert_eq!(stub.request_count(), 0);
        assert!(read_mapping(&server.client, task_id).unwrap().is_none());
        stub.stop();
    }

    #[test]
    fn dispatch_with_a_stale_working_directory_fails_and_creates_no_session() {
        let root = db::temp_dir("dispatch-stale-root");
        // A path that does not exist, and a path that is a file, not a dir.
        let missing = root.join("gone").display().to_string();
        let file = root.join("plain.txt");
        std::fs::write(&file, b"x").unwrap();
        let server = TestServer::start("dispatch-stale-server");
        let (project_id, task_id) = server_task_with(&server, &missing);
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("dispatch-stale", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        let error = dispatch(&server.client, &temp.path, task_id, "text", &test_attention(), &registry)
            .unwrap_err();
        assert!(
            error.contains("does not exist or is not a directory"),
            "unexpected error: {error}"
        );
        assert_eq!(stub.request_count(), 0);

        // Point the project at the file: still not a directory.
        server.client
            .call(
                "project_update",
                json!({
                    "id": project_id,
                    "name": "Garden",
                    "color_index": 0,
                    "workdir": file.display().to_string(),
                }),
            )
            .unwrap();
        let error = dispatch(&server.client, &temp.path, task_id, "text", &test_attention(), &registry)
            .unwrap_err();
        assert!(
            error.contains("does not exist or is not a directory"),
            "unexpected error: {error}"
        );
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    /// Counts the run records of one task in the server's database.
    fn run_count(server: &TestServer, task_id: i64) -> i64 {
        let path = server
            .dir
            .join("data")
            .join(justplan_core::db::DB_FILE_NAME);
        let conn = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM agent_runs WHERE task_id = ?1",
            rusqlite::params![task_id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn a_restart_resync_reattaches_to_the_most_recent_run() {
        let workdir = real_dir("dispatch-reattach-dir");
        let server = TestServer::start("dispatch-reattach-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        // Two executes, two sessions; the queued resync answers the newest.
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_a"}}"#),
            status_response(200, PROMPTED),
            status_response(200, r#"{"data":{"id":"ses_b"}}"#),
            status_response(200, PROMPTED),
            status_response(200, r#"{"data":{"id":"ses_b"}}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp =
            TempRegistration::new("dispatch-reattach", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&server.client, &temp.path, task_id, "first", &test_attention(), &registry).unwrap();
        dispatch(&server.client, &temp.path, task_id, "second", &test_attention(), &registry).unwrap();

        // The restart: the startup push resolves every task's current state.
        let recorder = RecorderSink::default();
        resync_statuses(&recorder, &server.client, &temp.path, &test_attention());

        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["status"]["taskId"], json!(task_id));
        // The current session is the most recent run's — not the first one.
        assert_eq!(payloads[0]["status"]["sessionId"], json!("ses_b"));
        drop(payloads);
        // The resync fetched the newest session alone: the earlier run's
        // session is never touched again.
        let requests = stub.requests();
        assert_eq!(requests.len(), 6);
        assert_eq!(requests[4].path, "/api/session/ses_b");
        assert_eq!(requests[5].path, "/api/session/ses_b/permission");
        stub.stop();
    }

    #[test]
    fn the_contract_status_set_is_the_five_phase_keys() {
        // The gate and the frontend mirror the same five-key set; this pins
        // the Rust side (design D4).
        assert_eq!(
            CONTRACT_STATUSES,
            ["explore", "propose", "apply", "verify", "archive"]
        );
    }

    #[test]
    fn dispatch_is_gated_by_the_status_contract() {
        let workdir = real_dir("dispatch-gate-dir");
        let server = TestServer::start("dispatch-gate-server");
        let project_id = server_project(&server, "Garden");
        server.client
            .call(
                "project_update",
                json!({
                    "id": project_id,
                    "name": "Garden",
                    "color_index": 0,
                    "workdir": workdir,
                }),
            )
            .unwrap();
        let backlog = server_task_in(&server, project_id, "backlog");
        let done = server_task_in(&server, project_id, "done");
        // A custom status: the seeded set sits at the capacity cap, so an
        // unreferenced row is freed first, then the custom status takes its
        // place and a task moves into it.
        {
            let path = server
                .dir
                .join("data")
                .join(justplan_core::db::DB_FILE_NAME);
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute("DELETE FROM statuses WHERE key = 'archive'", [])
                .unwrap();
        }
        server.client
            .call(
                "status_create",
                json!({ "key": "review", "position": 7, "label_key": "column.review" }),
            )
            .unwrap();
        let custom = server_task_in(&server, project_id, "backlog");
        server.client
            .call(
                "task_move",
                json!({ "task_id": custom, "target_status": "review", "target_index": 0 }),
            )
            .unwrap();
        let phase = server_task_in(&server, project_id, "propose");

        // The two queued answers serve the phase dispatch only; the refusals
        // must never reach the service.
        let stub = Stub::start(vec![
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-gate", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        for task_id in [backlog, done, custom] {
            let error =
                dispatch(&server.client, &temp.path, task_id, "go", &test_attention(), &registry).unwrap_err();
            assert!(
                error.contains("no dispatch contract"),
                "unexpected error: {error}"
            );
            // No session created and no run record for the refused task.
            assert_eq!(run_count(&server, task_id), 0);
        }
        assert_eq!(stub.request_count(), 0);

        // A phase status dispatches with its contract prompt.
        dispatch(&server.client, &temp.path, phase, "go", &test_attention(), &registry).unwrap();
        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].path, "/api/session");
        assert_eq!(requests[1].path, "/api/session/ses_new/prompt");
        stub.stop();
    }

    #[test]
    fn every_execute_opens_a_new_session_and_appends_its_run() {
        let workdir = real_dir("dispatch-fresh-dir");
        let server = TestServer::start("dispatch-fresh-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        // An earlier run of the same task: its session must stay untouched.
        write_mapping(&server.client, task_id, "ses_old", &workdir, None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_a"}}"#),
            status_response(200, PROMPTED),
            status_response(200, r#"{"data":{"id":"ses_b"}}"#),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-fresh", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&server.client, &temp.path, task_id, "first", &test_attention(), &registry).unwrap();
        dispatch(&server.client, &temp.path, task_id, "second", &test_attention(), &registry).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 4);
        // Two session creates, both in the current working directory...
        let creates: Vec<_> = requests
            .iter()
            .filter(|request| request.path == "/api/session")
            .collect();
        assert_eq!(creates.len(), 2);
        for create in &creates {
            let body: serde_json::Value = serde_json::from_slice(&create.body).unwrap();
            assert_eq!(
                body,
                serde_json::json!({ "location": { "directory": workdir } })
            );
        }
        // ...and the prompts went to the fresh sessions.
        let prompts: Vec<&str> = requests
            .iter()
            .filter(|request| request.path.ends_with("/prompt"))
            .map(|request| request.path.as_str())
            .collect();
        assert_eq!(prompts, vec!["/api/session/ses_a/prompt", "/api/session/ses_b/prompt"]);
        // The earlier session is untouched: no call ever mentions it.
        assert!(!requests
            .iter()
            .any(|request| request.path.contains("ses_old")));
        // Three run records — the seeded earlier one plus the two appends;
        // the latest resolves as the current session.
        assert_eq!(run_count(&server, task_id), 3);
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_b");
        stub.stop();
    }

    #[test]
    fn a_changed_working_directory_creates_a_fresh_session_there() {
        let old_dir = real_dir("dispatch-changed-old");
        let new_dir = real_dir("dispatch-changed-new");
        let server = TestServer::start("dispatch-changed-server");
        let (project_id, task_id) = server_task_with(&server, &old_dir);
        // The earlier run was created in the old directory.
        write_mapping(&server.client, task_id, "ses_old", &old_dir, None).unwrap();
        // The project moves to a new directory on the server.
        server.client
            .call(
                "project_update",
                json!({
                    "id": project_id,
                    "name": "Garden",
                    "color_index": 0,
                    "workdir": new_dir,
                }),
            )
            .unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_fresh"}}"#),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "dispatch-changed",
            &registration_json(&stub.url, "pw"),
        );
        let registry = Mutex::new(HashSet::new());

        dispatch(&server.client, &temp.path, task_id, "new directory", &test_attention(), &registry)
            .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        // A fresh session in the new directory...
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": new_dir } })
        );
        // ...and the prompt goes to it, not to the old session.
        assert_eq!(requests[1].path, "/api/session/ses_fresh/prompt");
        // The run log resolves to the fresh session; the old session is
        // left untouched (no call ever mentions it).
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_fresh");
        assert_eq!(mapping.directory, new_dir);
        assert!(!requests
            .iter()
            .any(|request| request.path.contains("ses_old")));
        stub.stop();
    }

    #[test]
    fn each_dispatch_carries_a_fresh_message_id() {
        let workdir = real_dir("dispatch-fresh-id-dir");
        let server = TestServer::start("dispatch-fresh-id-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_idle", &workdir, None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, CREATED),
            status_response(200, PROMPTED),
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-fresh-id", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(&server.client, &temp.path, task_id, "first", &test_attention(), &registry).unwrap();
        dispatch(&server.client, &temp.path, task_id, "second", &test_attention(), &registry).unwrap();

        let ids: Vec<String> = stub
            .requests()
            .iter()
            .filter(|request| request.path.ends_with("/prompt"))
            .map(|request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                body["id"].as_str().unwrap().to_string()
            })
            .collect();
        assert_ne!(ids[0], ids[1], "both sends carried the same id: {ids:?}");
        stub.stop();
    }

    #[test]
    fn a_double_activation_sends_one_prompt() {
        let workdir = real_dir("dispatch-double-dir");
        let server = TestServer::start("dispatch-double-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);

        // The stub blocks the first request until the test releases it, so
        // the second activation lands while the first is still in flight.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(Some(release_rx));
        let stub = Stub::start_with_hook(
            vec![status_response(200, CREATED), status_response(200, PROMPTED)],
            Arc::new(move |_count: usize| {
                let mut slot = release_rx.lock().unwrap();
                if let Some(receiver) = slot.as_mut() {
                    let _ = receiver.recv();
                    *slot = None;
                }
            }),
        );
        let temp =
            TempRegistration::new("dispatch-double", &registration_json(&stub.url, "pw"));
        let registry: Arc<InFlight> = Arc::new(Mutex::new(HashSet::new()));

        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let handle = {
            let registration_path = temp.path.clone();
            let registry = Arc::clone(&registry);
            let server_client = Arc::clone(&server.client);
            std::thread::spawn(move || {
                let result = dispatch(
                    &server_client,
                    &registration_path,
                    task_id,
                    "double",
                    &test_attention(),
                    &registry,
                );
                result_tx.send(result).unwrap();
            })
        };
        // Wait until the first dispatch holds the single-flight slot: it is
        // taken before the first HTTP call, so the stub is about to block.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !registry.lock().unwrap().contains(&task_id) {
            assert!(
                std::time::Instant::now() < deadline,
                "the first dispatch never took the slot"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // The second activation is rejected, never queued into a prompt.
        let error =
            dispatch(&server.client, &temp.path, task_id, "double", &test_attention(), &registry).unwrap_err();
        assert!(
            error.contains("already in progress"),
            "unexpected error: {error}"
        );

        // Release the stub; the first dispatch completes and frees the slot.
        release_tx.send(()).unwrap();
        handle.join().unwrap();
        let result = result_rx.recv().unwrap();
        result.unwrap();

        // Exactly one prompt for the dispatch: one create, one prompt.
        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path.ends_with("/prompt"))
                .count(),
            1
        );
        assert!(!registry.lock().unwrap().contains(&task_id));
        stub.stop();
    }

    #[test]
    fn interrupt_sends_the_interrupt_for_the_mapped_session() {
        let server = TestServer::start("dispatch-interrupt-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(200, INTERRUPTED)]);
        let temp =
            TempRegistration::new("dispatch-interrupt", &registration_json(&stub.url, "pw"));

        interrupt(&server.client, &temp.path, task_id, &test_attention()).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session/ses_run/interrupt");
        stub.stop();
    }

    #[test]
    fn interrupt_without_a_session_reports_instead_of_calling() {
        let server = TestServer::start("dispatch-interrupt-missing-server");
        let stub = Stub::start(vec![]);
        let temp = TempRegistration::new(
            "dispatch-interrupt-missing",
            &registration_json(&stub.url, "pw"),
        );

        let error = interrupt(&server.client, &temp.path, 7, &test_attention()).unwrap_err();
        assert!(error.contains("no OpenCode session"), "unexpected error: {error}");
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn reply_once_sends_the_decision_for_the_mapped_request() {
        let server = TestServer::start("dispatch-reply-once-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(204, "")]);
        let temp =
            TempRegistration::new("dispatch-reply-once", &registration_json(&stub.url, "pw"));

        reply_permission(&server.client, &temp.path, task_id, "pr_1", true).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session/ses_run/permission/pr_1/reply");
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body, json!({ "decision": "once" }));
        stub.stop();
    }

    #[test]
    fn reply_reject_sends_the_reject_decision() {
        let server = TestServer::start("dispatch-reply-reject-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(204, "")]);
        let temp =
            TempRegistration::new("dispatch-reply-reject", &registration_json(&stub.url, "pw"));

        reply_permission(&server.client, &temp.path, task_id, "pr_1", false).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body, json!({ "decision": "reject" }));
        stub.stop();
    }

    #[test]
    fn a_reply_to_an_already_resolved_request_is_stale_not_an_error() {
        let server = TestServer::start("dispatch-reply-stale-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(
            404,
            r#"{"_tag":"PermissionNotFoundError"}"#,
        )]);
        let temp =
            TempRegistration::new("dispatch-reply-stale", &registration_json(&stub.url, "pw"));

        // The request was answered in another client: an ordinary outcome,
        // the approval view closes, no error travels.
        reply_permission(&server.client, &temp.path, task_id, "pr_gone", true).unwrap();
        stub.stop();
    }

    #[test]
    fn a_foreign_404_on_a_reply_stays_an_error() {
        let server = TestServer::start("dispatch-reply-foreign-404-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(404, r#"{"_tag":"SessionNotFoundError"}"#)]);
        let temp = TempRegistration::new(
            "dispatch-reply-foreign-404",
            &registration_json(&stub.url, "pw"),
        );

        let error = reply_permission(&server.client, &temp.path, task_id, "pr_1", true)
            .unwrap_err();
        assert!(error.contains("HTTP 404"), "unexpected error: {error}");
        stub.stop();
    }

    #[test]
    fn reply_without_a_session_reports_instead_of_calling() {
        let server = TestServer::start("dispatch-reply-missing-server");
        let stub = Stub::start(vec![]);
        let temp = TempRegistration::new(
            "dispatch-reply-missing",
            &registration_json(&stub.url, "pw"),
        );

        let error = reply_permission(&server.client, &temp.path, 7, "pr_1", true).unwrap_err();
        assert!(error.contains("no OpenCode session"), "unexpected error: {error}");
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn agent_statuses_resolves_outcomes_and_pending_permissions() {
        let server = TestServer::start("dispatch-statuses-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(
                200,
                r#"{"data":{"id":"ses_run","outcome":"succeeded"}}"#,
            ),
            status_response(
                200,
                r#"{"data":[{"id":"perm_x","sessionID":"ses_run","action":"bash","resources":["git push"],"message":"Push?"}]}"#,
            ),
        ]);
        let temp =
            TempRegistration::new("dispatch-statuses", &registration_json(&stub.url, "pw"));

        let statuses = agent_statuses(&server.client, &temp.path).unwrap();

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].task_id, task_id);
        assert_eq!(statuses[0].session_id, "ses_run");
        assert_eq!(statuses[0].outcome.as_deref(), Some("succeeded"));
        assert_eq!(statuses[0].permissions.len(), 1);
        assert_eq!(statuses[0].permissions[0].id, "perm_x");
        assert_eq!(statuses[0].permissions[0].action, "bash");
        assert!(!statuses[0].pending_question);
        assert_eq!(statuses[0].error, None);
        stub.stop();
    }

    #[test]
    fn agent_statuses_reports_service_failures_per_row() {
        let server = TestServer::start("dispatch-statuses-error-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_gone", "C:\\work", None).unwrap();
        // The session is gone from the service: the row keeps its identity
        // and carries the error, no outcome, no permissions.
        let stub = Stub::start(vec![status_response(
            404,
            r#"{"_tag":"SessionNotFoundError","id":"ses_gone","message":"gone"}"#,
        )]);
        let temp = TempRegistration::new(
            "dispatch-statuses-error",
            &registration_json(&stub.url, "pw"),
        );

        let statuses = agent_statuses(&server.client, &temp.path).unwrap();

        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].outcome, None);
        assert!(statuses[0].permissions.is_empty());
        let error = statuses[0].error.as_deref().unwrap();
        assert!(error.contains("HTTP 404"), "unexpected error: {error}");
        stub.stop();
    }

    #[test]
    fn agent_statuses_without_a_registration_names_the_fix() {
        let server = TestServer::start("dispatch-statuses-noreg-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let dir = db::temp_dir("dispatch-statuses-noreg-dir");
        let missing = dir.join("service.json");

        let statuses = agent_statuses(&server.client, &missing).unwrap();

        assert_eq!(statuses.len(), 1);
        let error = statuses[0].error.as_deref().unwrap();
        assert!(
            error.contains("start OpenCode"),
            "the error must name the fix: {error}"
        );
    }

    #[test]
    fn agent_statuses_carry_the_pending_question_until_it_is_answered() {
        let server = TestServer::start("dispatch-statuses-ask-server");
        let (project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let question_id = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_run"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":{"id":"ses_run"}}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp =
            TempRegistration::new("dispatch-statuses-ask", &registration_json(&stub.url, "pw"));

        // The pending question rides along with the session-derived state...
        let statuses = agent_statuses(&server.client, &temp.path).unwrap();
        assert!(statuses[0].pending_question);
        // ...and the derivation reads the database, never the `statuses`
        // table: the task keeps its board column throughout.
        let board: BoardDto = serde_json::from_value(
            server
                .client
                .call("board_get", json!({ "project_id": project_id }))
                .unwrap(),
        )
        .unwrap();
        let task = board
            .columns
            .iter()
            .flat_map(|column| &column.tasks)
            .find(|task| task.id == task_id)
            .unwrap();
        assert_eq!(task.status, "propose");

        // Answering clears the marker; the next resync shows the session
        // state alone.
        server.client
            .call("task_message_mark_answered", json!({ "id": question_id }))
            .unwrap();
        let statuses = agent_statuses(&server.client, &temp.path).unwrap();
        assert!(!statuses[0].pending_question);
        stub.stop();
    }

    #[test]
    fn before_task_delete_interrupts_the_mapped_run() {
        let server = TestServer::start("dispatch-before-task-delete-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(200, INTERRUPTED)]);
        let temp = TempRegistration::new(
            "dispatch-before-task-delete",
            &registration_json(&stub.url, "pw"),
        );

        before_task_delete(&server.client, &temp.path, task_id, &test_attention());

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/api/session/ses_run/interrupt");
        // The delete itself still cascades the mapping away — through the
        // server's database now.
        server.client
            .call("task_delete", json!({ "id": task_id }))
            .unwrap();
        assert!(read_mapping(&server.client, task_id).unwrap().is_none());
        stub.stop();
    }

    #[test]
    fn before_project_delete_interrupts_every_mapped_run_of_the_project() {
        let server = TestServer::start("dispatch-before-project-delete-server");
        let (project_id, first) = server_twin(&server);
        let second = server_task(&server, project_id);
        let other = server_project(&server, "Depot");
        let outsider = server_task(&server, other);
        write_mapping(&server.client, first, "ses_a", "C:\\work", None).unwrap();
        write_mapping(&server.client, second, "ses_b", "C:\\work", None).unwrap();
        write_mapping(&server.client, outsider, "ses_c", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, INTERRUPTED),
            status_response(200, INTERRUPTED),
        ]);
        let temp = TempRegistration::new(
            "dispatch-before-project-delete",
            &registration_json(&stub.url, "pw"),
        );

        before_project_delete(&server.client, &temp.path, project_id, &test_attention());

        // Only the project's two runs are interrupted; the other project's
        // session is untouched.
        let requests = stub.requests();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"/api/session/ses_a/interrupt"));
        assert!(paths.contains(&"/api/session/ses_b/interrupt"));
        assert!(!paths.contains(&"/api/session/ses_c/interrupt"));
        stub.stop();
    }

    #[test]
    fn a_failed_interrupt_never_blocks_the_delete() {
        let server = TestServer::start("dispatch-interrupt-fails-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        // The service is away: the interrupt fails, the hook reports and
        // returns; the delete proceeds.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let temp = TempRegistration::new(
            "dispatch-interrupt-fails",
            &format!(
                r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
            ),
        );

        before_task_delete(&server.client, &temp.path, task_id, &test_attention());

        server.client
            .call("task_delete", json!({ "id": task_id }))
            .unwrap();
        assert!(read_mapping(&server.client, task_id).unwrap().is_none());
    }

    // ---- the event pipeline ----

    /// A stub serving one fake OpenCode service: `/api/event` answers with
    /// the queued SSE batches — one batch per connection, closed after — and
    /// every other path answers from the queued REST script, so one service
    /// drives the stream and the resync together.
    struct MixedStub {
        url: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        stop: Arc<AtomicBool>,
    }

    impl MixedStub {
        fn start(sse_batches: Vec<Vec<String>>, rest: Vec<Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let sse = Arc::new(Mutex::new(sse_batches));
            let rest = Arc::new(Mutex::new(rest));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (sse2, rest2, requests2, stop2) = (
                sse.clone(),
                rest.clone(),
                requests.clone(),
                stop.clone(),
            );
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { break };
                    let request = read_request(&mut stream);
                    requests2.lock().unwrap().push(request.clone());
                    if request.path == "/api/event" {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n",
                        );
                        // One queued batch per connection; when the batches
                        // run out the connection closes at once.
                        let batch = {
                            let mut queue = sse2.lock().unwrap();
                            if queue.is_empty() {
                                None
                            } else {
                                Some(queue.remove(0))
                            }
                        };
                        if let Some(batch) = batch {
                            for payload in batch {
                                let _ =
                                    stream.write_all(format!("data: {payload}\n\n").as_bytes());
                            }
                            let _ = stream.flush();
                        }
                    } else {
                        let response = {
                            let mut queue = rest2.lock().unwrap();
                            if queue.is_empty() {
                                status_response(500, "")
                            } else {
                                queue.remove(0)
                            }
                        };
                        let _ = stream.write_all(&response);
                        let _ = stream.flush();
                    }
                }
            });
            Self {
                url,
                requests,
                stop,
            }
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn stop(self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Ok(addr) = self
                .url
                .strip_prefix("http://")
                .unwrap()
                .parse::<SocketAddr>()
            {
                let _ = TcpStream::connect(addr);
            }
        }
    }

    /// The test sink: records every payload instead of emitting it.
    #[derive(Default)]
    struct RecorderSink(Arc<Mutex<Vec<Value>>>);

    impl EventSink for RecorderSink {
        fn emit(&self, payload: Value) {
            self.0.lock().unwrap().push(payload);
        }
    }

    /// Collects stream messages until `count` arrived or the deadline passed.
    fn collect_stream_messages(
        receiver: &std::sync::mpsc::Receiver<StreamMessage>,
        count: usize,
    ) -> Vec<StreamMessage> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut messages = Vec::new();
        while messages.len() < count && std::time::Instant::now() < deadline {
            match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(message) => messages.push(message),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        messages
    }

    #[test]
    fn a_dropped_connection_is_followed_by_a_resync_that_recovers_the_pending_approval() {
        let server = TestServer::start("events-resync-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        // One stream batch: the mapped session's frame plus a frame of a
        // session no card maps to. The REST script answers the resync with
        // the approval that was raised while the stream was down.
        let started =
            r#"{"id":"evt_1","type":"session.execution.started","data":{"sessionID":"ses_x"}}"#;
        let foreign =
            r#"{"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_other"}}"#;
        let stub = MixedStub::start(
            vec![vec![started.to_string(), foreign.to_string()]],
            vec![
                status_response(200, r#"{"data":{"id":"ses_x"}}"#),
                status_response(
                    200,
                    r#"{"data":[{"id":"perm_1","sessionID":"ses_x","action":"bash","resources":["git push"],"message":"Push branch?"}]}"#,
                ),
            ],
        );
        let temp =
            TempRegistration::new("events-resync", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        // The stream delivers the mapped frame and the foreign frame, then
        // drops: the consumer sees Event, Event, Gap.
        let messages = collect_stream_messages(&receiver, 3);
        assert_eq!(messages.len(), 3, "the stream never delivered");
        let mut events = 0;
        for message in &messages {
            match message {
                StreamMessage::Event(frame) => {
                    events += 1;
                    forward_event(
                        &recorder,
                        &server.client,
                        &temp.path,
                        frame,
                        &test_attention(),
                        &Mutex::new(HashSet::new()),
                        &AutoFollow::default(),
                    )
                    .unwrap();
                }
                StreamMessage::Gap => {
                    resync_statuses(&recorder, &server.client, &temp.path, &test_attention())
                }
            }
        }
        assert_eq!(events, 2);

        // The sink carries the mapped frame — and only it — plus the resync
        // status that recovered the pending approval.
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2, "unexpected payloads: {payloads:?}");
        assert_eq!(
            payloads[0],
            json!({
                "kind": "event",
                "taskId": task_id,
                "event": "session.execution.started",
                "data": { "sessionID": "ses_x" },
            })
        );
        assert_eq!(payloads[1]["kind"], json!("status"));
        assert_eq!(payloads[1]["status"]["taskId"], json!(task_id));
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_x"));
        assert_eq!(payloads[1]["status"]["outcome"], json!(null));
        // The approval raised while the stream was down: recovered by the
        // resync, waiting on the card.
        assert_eq!(payloads[1]["status"]["permissions"], json!([
            {
                "id": "perm_1",
                "action": "bash",
                "resources": ["git push"],
                "message": "Push branch?",
            }
        ]));
        assert_eq!(payloads[1]["status"]["error"], json!(null));
        // The resync went through the REST contract: the session state and
        // its pending approvals.
        let requests = stub.requests();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert!(paths.contains(&"/api/session/ses_x"));
        assert!(paths.contains(&"/api/session/ses_x/permission"));
        handle.stop();
        stub.stop();
    }

    #[test]
    fn the_startup_push_emits_every_mapped_status() {
        let server = TestServer::start("events-startup-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_x","outcome":"succeeded"}}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp =
            TempRegistration::new("events-startup", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();

        resync_statuses(&recorder, &server.client, &temp.path, &test_attention());

        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["kind"], json!("status"));
        assert_eq!(payloads[0]["status"]["taskId"], json!(task_id));
        assert_eq!(payloads[0]["status"]["outcome"], json!("succeeded"));
        assert_eq!(payloads[0]["status"]["permissions"], json!([]));
        stub.stop();
    }

    #[test]
    fn events_of_unmapped_sessions_never_reach_the_frontend() {
        let server = TestServer::start("events-filter-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        let recorder = RecorderSink::default();

        // A frame of a session no card maps to, and a frame without a
        // session at all: both dropped. No frame here reaches the
        // backfill branch, so the registration path stays unused.
        let unused = std::path::Path::new("unused");
        let foreign = EventFrame::parse(
            r#"{"id":"evt_1","type":"session.execution.succeeded","data":{"sessionID":"ses_other"}}"#,
        )
        .unwrap();
        let attention = test_attention();
        forward_event(&recorder, &server.client, unused, &foreign, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        let anonymous =
            EventFrame::parse(r#"{"id":"evt_2","type":"global.disposed"}"#).unwrap();
        forward_event(&recorder, &server.client, unused, &anonymous, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        assert!(recorder.0.lock().unwrap().is_empty());

        // The mapped session's frame gets through, tagged with its task.
        let mapped = EventFrame::parse(
            r#"{"id":"evt_3","type":"permission.asked","data":{"id":"pr_1","sessionID":"ses_x","permission":"bash"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, unused, &mapped, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["kind"], json!("event"));
        assert_eq!(payloads[0]["taskId"], json!(task_id));
        assert_eq!(payloads[0]["event"], json!("permission.asked"));
    }

    #[test]
    fn a_message_delivered_after_the_stop_flag_is_not_handled_and_the_loop_breaks() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let stopper = EventHandle::detached();
        let handled = Arc::new(Mutex::new(0));
        // Two messages are queued and the stop is already signalled: the
        // loop breaks on the first received message instead of handling it,
        // and returns without draining the channel.
        sender.send(StreamMessage::Gap).unwrap();
        stopper.stop();
        sender.send(StreamMessage::Gap).unwrap();
        drop(sender);
        let counter = Arc::clone(&handled);
        drain_until_stopped(&receiver, &stopper, move |_| {
            *counter.lock().unwrap() += 1;
        });
        assert_eq!(*handled.lock().unwrap(), 0);
    }

    #[test]
    fn the_drain_loop_ends_when_the_sender_is_dropped() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let stopper = EventHandle::detached();
        drop(sender);
        // A disconnected channel ends the drain: the loop returns instead of
        // blocking on a receiver that can never deliver again.
        drain_until_stopped(&receiver, &stopper, |_| {});
    }

    // ---- the thread backfill ----

    /// A recorded-shape history answer: a user message, an assistant
    /// message with a reasoning part and a text part, and an idle
    /// bookkeeping item — two of them survive the client's filter.
    const THREAD_HISTORY: &str = r#"{"data":[
        {"id":"msg_u1","time":{"created":100},"text":"go","type":"user"},
        {"id":"msg_a1","time":{"created":200},"type":"assistant","content":[{"type":"reasoning","text":"thinking"},{"type":"text","text":"done"}]},
        {"id":"msg_idle","time":{"created":300},"type":"idle","outcome":"succeeded"}
    ]}"#;

    /// The task's thread as the server stores it.
    fn thread_of(server: &TestServer, task_id: i64) -> Vec<TaskMessageDto> {
        let body = server
            .client
            .call("task_message_list", json!({ "task_id": task_id }))
            .unwrap();
        serde_json::from_value(body).unwrap()
    }

    #[test]
    fn a_backfilled_thread_stores_the_history_once_and_repeats_are_noops() {
        let server = TestServer::start("thread-backfill-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(200, THREAD_HISTORY)]);
        let temp = TempRegistration::new(
            "thread-backfill",
            &registration_json(&stub.url, "pw"),
        );

        backfill_thread(&server.client, &temp.path, task_id, "ses_x").unwrap();
        let thread = thread_of(&server, task_id);
        // The user text and the assistant text part survive; the reasoning
        // part and the idle item do not.
        assert_eq!(
            thread
                .iter()
                .map(|m| (m.id.as_str(), m.role.as_str(), m.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("msg_u1", "user", "go"), ("msg_a1", "agent", "done")]
        );
        assert_eq!(thread[0].kind.as_deref(), Some("prompt"));
        assert_eq!(thread[1].kind.as_deref(), Some("reply"));
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_x"));
        assert_eq!(thread[1].created_at, 200);
        // The wire: the history walk, ascending at the service's cap.
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .path
                .starts_with("/api/session/ses_x/message?limit=200&order=asc"),
            "unexpected path: {}",
            requests[0].path
        );

        // The same history again: still one row per message.
        let stub = Stub::start(vec![status_response(200, THREAD_HISTORY)]);
        let temp = TempRegistration::new(
            "thread-backfill-again",
            &registration_json(&stub.url, "pw"),
        );
        backfill_thread(&server.client, &temp.path, task_id, "ses_x").unwrap();
        assert_eq!(thread_of(&server, task_id).len(), 2);
        stub.stop();
    }

    #[test]
    fn a_dropped_connection_followed_by_the_backfill_loses_no_message_and_creates_no_duplicates() {
        let server = TestServer::start("thread-gap-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        // One stream batch: the run starts and ends on the mapped session,
        // then the connection drops. The REST script answers, in arrival
        // order: the ended frame's backfill history fetch, the resync's
        // session state and permissions, and the Gap pass's history fetch.
        let started =
            r#"{"id":"evt_1","type":"session.execution.started","data":{"sessionID":"ses_x"}}"#;
        let ended =
            r#"{"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#;
        let stub = MixedStub::start(
            vec![vec![started.to_string(), ended.to_string()]],
            vec![
                status_response(200, THREAD_HISTORY),
                status_response(200, r#"{"data":{"id":"ses_x"}}"#),
                status_response(200, r#"{"data":[]}"#),
                status_response(200, THREAD_HISTORY),
            ],
        );
        let temp =
            TempRegistration::new("thread-gap", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect_stream_messages(&receiver, 3);
        assert_eq!(messages.len(), 3, "the stream never delivered");
        for message in &messages {
            match message {
                StreamMessage::Event(frame) => {
                    forward_event(
                        &recorder,
                        &server.client,
                        &temp.path,
                        frame,
                        &test_attention(),
                        &Mutex::new(HashSet::new()),
                        &AutoFollow::default(),
                    )
                    .unwrap();
                }
                StreamMessage::Gap => {
                    resync_statuses(&recorder, &server.client, &temp.path, &test_attention());
                    backfill_threads(&server.client, &temp.path);
                }
            }
        }
        handle.stop();
        stub.stop();

        // The thread carries the session's messages exactly once: the ended
        // frame's backfill and the Gap pass both wrote them, and the upsert
        // kept one row per message id.
        let thread = thread_of(&server, task_id);
        assert_eq!(
            thread.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["msg_u1", "msg_a1"]
        );
    }

    #[test]
    fn an_unreachable_history_fails_the_call_and_the_pass_moves_on() {
        let server = TestServer::start("thread-backfill-fail-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![status_response(500, "")]);
        let temp =
            TempRegistration::new("thread-backfill-fail", &registration_json(&stub.url, "pw"));

        // The single-session call surfaces the failure...
        assert!(backfill_thread(&server.client, &temp.path, task_id, "ses_x").is_err());
        // ...while the all-sessions pass swallows it and leaves the thread
        // empty — one bad session must not stop the others.
        backfill_threads(&server.client, &temp.path);
        assert!(thread_of(&server, task_id).is_empty());
        stub.stop();
    }

    // ---- the follow-up send and the dispatch prompt persistence ----

    #[test]
    fn a_follow_up_sends_first_and_persists_second() {
        let workdir = real_dir("follow-up-dir");
        let server = TestServer::start("follow-up-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_idle", &workdir, None).unwrap();
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp =
            TempRegistration::new("follow-up", &registration_json(&stub.url, "pw"));

        send_follow_up(&server.client, &temp.path, task_id, "next step", &test_attention()).unwrap();

        // The send went to the latest mapped session with a fresh id...
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/api/session/ses_idle/prompt");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["text"], serde_json::json!("next step"));
        let message_id = body["id"].as_str().unwrap().to_string();
        assert!(message_id.starts_with("msg_"));
        // ...and the thread carries it under that id, in the session.
        let thread = thread_of(&server, task_id);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].id, message_id);
        assert_eq!(thread[0].role, "user");
        assert_eq!(thread[0].kind.as_deref(), Some("prompt"));
        assert_eq!(thread[0].text, "next step");
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_idle"));
        stub.stop();
    }

    #[test]
    fn an_undeliverable_follow_up_leaves_the_thread_unchanged() {
        let workdir = real_dir("follow-up-undeliverable-dir");
        let server = TestServer::start("follow-up-undeliverable-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_idle", &workdir, None).unwrap();
        let stub = Stub::start(vec![status_response(500, "")]);
        let temp = TempRegistration::new(
            "follow-up-undeliverable",
            &registration_json(&stub.url, "pw"),
        );

        // The send fails: the error surfaces and nothing enters the thread —
        // send first, persist second.
        let error = send_follow_up(&server.client, &temp.path, task_id, "next step", &test_attention()).unwrap_err();
        assert!(!error.is_empty());
        assert!(thread_of(&server, task_id).is_empty());
        assert_eq!(stub.request_count(), 1);
        stub.stop();
    }

    #[test]
    fn a_lost_session_recreates_unseeded_on_the_next_follow_up() {
        let workdir = real_dir("follow-up-lost-dir");
        let server = TestServer::start("follow-up-lost-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        // The mapped session is gone from the service: the first answer is
        // the 404, then the fresh session's create and the re-send.
        write_mapping(&server.client, task_id, "ses_gone", &workdir, None).unwrap();
        let stub = Stub::start(vec![
            status_response(404, ""),
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("follow-up-lost", &registration_json(&stub.url, "pw"));

        send_follow_up(&server.client, &temp.path, task_id, "next step", &test_attention()).unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].path, "/api/session/ses_gone/prompt");
        // The fresh session is created in the project's working directory —
        // unseeded: no history fetch, no seeding call, ever.
        assert_eq!(requests[1].path, "/api/session");
        let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": workdir } })
        );
        assert_eq!(requests[2].path, "/api/session/ses_new/prompt");
        // The mapping moved to the fresh session...
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_new");
        assert_eq!(mapping.directory, workdir);
        // A follow-up-created session was not dispatched from a phase status.
        assert_eq!(mapping.dispatch_status, None);
        // ...and the follow-up is stored under the fresh session's id.
        let thread = thread_of(&server, task_id);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_new"));
        stub.stop();
    }

    #[test]
    fn a_follow_up_without_a_session_is_refused() {
        let server = TestServer::start("follow-up-nosession-server");
        let (_project_id, task_id) = server_twin(&server);
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("follow-up-nosession", &registration_json(&stub.url, "pw"));

        let error = send_follow_up(&server.client, &temp.path, task_id, "next step", &test_attention()).unwrap_err();
        assert_eq!(error, "this task has no OpenCode session");
        // Nothing was sent: the service was never called.
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    // ---- the ask lifecycle's answer route ----

    /// A pending ask question on the task, appended through the server API;
    /// its id comes back for the answer call.
    fn ask_question_of(server: &TestServer, task_id: i64, text: &str) -> String {
        let created: TaskMessageDto = serde_json::from_value(
            server
                .client
                .call(
                    "task_message_append",
                    json!({
                        "task_id": task_id,
                        "role": "agent",
                        "kind": "ask_question",
                        "text": text,
                    }),
                )
                .unwrap(),
        )
        .unwrap();
        created.id
    }

    fn question_row(server: &TestServer, id: &str) -> TaskMessageDto {
        serde_json::from_value(
            server
                .client
                .call("task_message_get", json!({ "id": id }))
                .unwrap(),
        )
        .unwrap()
    }

    fn append_prompt_of(server: &TestServer, task_id: i64, text: &str) {
        server
            .client
            .call(
                "task_message_append",
                json!({ "task_id": task_id, "role": "user", "kind": "prompt", "text": text }),
            )
            .unwrap();
    }

    #[test]
    fn an_answer_goes_out_through_the_follow_up_route_and_marks_the_question() {
        let workdir = real_dir("answer-dir");
        let server = TestServer::start("answer-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_x", &workdir, None).unwrap();
        let question_id = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp = TempRegistration::new("answer", &registration_json(&stub.url, "pw"));

        answer_question(
            &server.client,
            &temp.path,
            &question_id,
            "the red ones",
            &test_attention(),
        )
        .unwrap();

        // The answer went to the latest mapped session as a follow-up...
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/api/session/ses_x/prompt");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["text"], serde_json::json!("the red ones"));
        // ...the question is no longer pending...
        let thread = thread_of(&server, task_id);
        let question = thread.iter().find(|m| m.id == question_id).unwrap();
        assert!(question.answered_at.is_some());
        // ...and the thread carries the answer under a fresh prompt id.
        assert_eq!(thread.len(), 2);
        let prompt = thread.iter().find(|m| m.id != question_id).unwrap();
        assert_eq!(prompt.role, "user");
        assert_eq!(prompt.kind.as_deref(), Some("prompt"));
        assert_eq!(prompt.text, "the red ones");
        stub.stop();
    }

    #[test]
    fn an_undeliverable_answer_leaves_the_question_pending() {
        let workdir = real_dir("answer-undeliverable-dir");
        let server = TestServer::start("answer-undeliverable-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_x", &workdir, None).unwrap();
        let question_id = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![status_response(500, "")]);
        let temp = TempRegistration::new("answer-undeliverable", &registration_json(&stub.url, "pw"));

        // The send fails: the error surfaces and the marking never ran —
        // the question stays pending for a retry.
        let error = answer_question(
            &server.client,
            &temp.path,
            &question_id,
            "the red ones",
            &test_attention(),
        )
        .unwrap_err();
        assert!(!error.is_empty());
        let thread = thread_of(&server, task_id);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].answered_at, None);
        stub.stop();
    }

    #[test]
    fn an_answer_to_a_question_that_is_not_pending_is_refused_before_sending() {
        let server = TestServer::start("answer-not-pending-server");
        let (_project_id, task_id) = server_twin(&server);
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("answer-not-pending", &registration_json(&stub.url, "pw"));

        // An already-answered question...
        let question_id = ask_question_of(&server, task_id, "Which roses?");
        server.client
            .call("task_message_mark_answered", json!({ "id": question_id }))
            .unwrap();
        let error = answer_question(
            &server.client,
            &temp.path,
            &question_id,
            "late",
            &test_attention(),
        )
        .unwrap_err();
        assert!(error.contains("not awaiting"), "unexpected error: {error}");
        // ...a row that never was a question...
        let prompt: TaskMessageDto = serde_json::from_value(
            server
                .client
                .call(
                    "task_message_append",
                    json!({ "task_id": task_id, "role": "user", "kind": "prompt", "text": "go" }),
                )
                .unwrap(),
        )
        .unwrap();
        let error = answer_question(
            &server.client,
            &temp.path,
            &prompt.id,
            "go",
            &test_attention(),
        )
        .unwrap_err();
        assert!(error.contains("not awaiting"), "unexpected error: {error}");
        // ...and an unknown id.
        let error = answer_question(
            &server.client,
            &temp.path,
            "nope",
            "x",
            &test_attention(),
        )
        .unwrap_err();
        assert!(error.contains("no longer exists"), "unexpected error: {error}");
        // Nothing was sent: the service was never called.
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn a_delivered_composer_follow_up_resolves_all_pending_asks() {
        let workdir = real_dir("follow-up-asks-dir");
        let server = TestServer::start("follow-up-asks-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_idle", &workdir, None).unwrap();
        let first = ask_question_of(&server, task_id, "Which roses?");
        let second = ask_question_of(&server, task_id, "Which pot?");
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp =
            TempRegistration::new("follow-up-asks", &registration_json(&stub.url, "pw"));

        send_follow_up(
            &server.client,
            &temp.path,
            task_id,
            "the red ones",
            &test_attention(),
        )
        .unwrap();

        assert!(question_row(&server, &first).answered_at.is_some());
        assert!(question_row(&server, &second).answered_at.is_some());
        stub.stop();
    }

    #[test]
    fn a_fresh_session_follow_up_resolves_pending_asks() {
        let workdir = real_dir("follow-up-fresh-asks-dir");
        let server = TestServer::start("follow-up-fresh-asks-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_gone", &workdir, None).unwrap();
        let question = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![
            status_response(404, ""),
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "follow-up-fresh-asks",
            &registration_json(&stub.url, "pw"),
        );

        send_follow_up(
            &server.client,
            &temp.path,
            task_id,
            "the red ones",
            &test_attention(),
        )
        .unwrap();

        assert!(question_row(&server, &question).answered_at.is_some());
        stub.stop();
    }

    #[test]
    fn an_undeliverable_composer_follow_up_keeps_pending_asks() {
        let workdir = real_dir("follow-up-fail-asks-dir");
        let server = TestServer::start("follow-up-fail-asks-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_idle", &workdir, None).unwrap();
        let question = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![status_response(500, "")]);
        let temp = TempRegistration::new(
            "follow-up-fail-asks",
            &registration_json(&stub.url, "pw"),
        );

        let error = send_follow_up(
            &server.client,
            &temp.path,
            task_id,
            "the red ones",
            &test_attention(),
        )
        .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(question_row(&server, &question).answered_at, None);
        stub.stop();
    }

    #[test]
    fn an_answer_control_resolves_every_pending_question() {
        let workdir = real_dir("answer-all-dir");
        let server = TestServer::start("answer-all-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        write_mapping(&server.client, task_id, "ses_x", &workdir, None).unwrap();
        let older = ask_question_of(&server, task_id, "Which roses?");
        let newer = ask_question_of(&server, task_id, "Which pot?");
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp = TempRegistration::new("answer-all", &registration_json(&stub.url, "pw"));

        answer_question(
            &server.client,
            &temp.path,
            &newer,
            "the big one",
            &test_attention(),
        )
        .unwrap();

        assert!(question_row(&server, &older).answered_at.is_some());
        assert!(question_row(&server, &newer).answered_at.is_some());
        stub.stop();
    }

    #[test]
    fn a_successful_dispatch_resolves_pending_asks() {
        let workdir = real_dir("dispatch-asks-dir");
        let server = TestServer::start("dispatch-asks-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        let question = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new("dispatch-asks", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        dispatch(
            &server.client,
            &temp.path,
            task_id,
            "Apply task T-7",
            &test_attention(),
            &registry,
        )
        .unwrap();

        assert!(question_row(&server, &question).answered_at.is_some());
        stub.stop();
    }

    #[test]
    fn a_failed_dispatch_keeps_pending_asks() {
        let server = TestServer::start("dispatch-fail-asks-server");
        let (_project_id, task_id) = server_task_with(&server, "");
        let question = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("dispatch-fail-asks", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        let error = dispatch(
            &server.client,
            &temp.path,
            task_id,
            "text",
            &test_attention(),
            &registry,
        )
        .unwrap_err();
        assert!(error.contains("working directory"), "unexpected error: {error}");
        assert_eq!(question_row(&server, &question).answered_at, None);
        assert_eq!(stub.request_count(), 0);
        stub.stop();
    }

    #[test]
    fn interrupt_resolves_pending_asks_and_clears_the_attention_observation() {
        let server = TestServer::start("interrupt-asks-server");
        let (project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        set_integration_enabled(&server.client, true).unwrap();
        let (attention, sink) = attention_with_sink();
        let first = ask_question_of(&server, task_id, "Which roses?");
        sync_attention(&server.client, &attention, SyncMode::Baseline);
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());
        let stub = Stub::start(vec![status_response(200, INTERRUPTED)]);
        let temp =
            TempRegistration::new("interrupt-asks", &registration_json(&stub.url, "pw"));

        interrupt(&server.client, &temp.path, task_id, &attention).unwrap();

        assert!(question_row(&server, &first).answered_at.is_some());
        // The observation was cleared: a new ask qualifies as a fresh
        // transition into waiting instead of looking already pending.
        let _ = ask_question_of(&server, task_id, "Which pot?");
        sync_attention(&server.client, &attention, SyncMode::Live);
        let snapshot = attention.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&project_id.to_string()), Some(&1));
        assert_eq!(sink.events().len(), 1);
        stub.stop();
    }

    #[test]
    fn a_failed_interrupt_keeps_pending_asks() {
        let server = TestServer::start("interrupt-fail-asks-server");
        let (_project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let question = ask_question_of(&server, task_id, "Which roses?");
        let stub = Stub::start(vec![status_response(500, "")]);
        let temp =
            TempRegistration::new("interrupt-fail-asks", &registration_json(&stub.url, "pw"));

        let error = interrupt(&server.client, &temp.path, task_id, &test_attention())
            .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(question_row(&server, &question).answered_at, None);
        stub.stop();
    }

    #[test]
    fn agent_statuses_heals_stale_asks_and_keeps_latest_waiting() {
        let server = TestServer::start("dispatch-statuses-heal-server");
        let (_project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_run", "C:\\work", None).unwrap();
        let stale = ask_question_of(&server, task_id, "Which roses?");
        append_prompt_of(&server, task_id, "follow-up");
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_run"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":{"id":"ses_run"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":{"id":"ses_run"}}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "dispatch-statuses-heal",
            &registration_json(&stub.url, "pw"),
        );

        // A stale ask followed by a delivered prompt no longer keeps the task
        // waiting after a status read.
        let statuses = agent_statuses(&server.client, &temp.path).unwrap();
        assert!(!statuses[0].pending_question);
        assert!(question_row(&server, &stale).answered_at.is_some());

        // A genuinely latest unanswered question still keeps it waiting.
        let latest = ask_question_of(&server, task_id, "Which pot?");
        let statuses = agent_statuses(&server.client, &temp.path).unwrap();
        assert!(statuses[0].pending_question);
        assert_eq!(question_row(&server, &latest).answered_at, None);

        // The task-scoped operation resolves the genuinely latest question.
        let resolved: usize = serde_json::from_value(
            server
                .client
                .call("task_message_resolve_asks", json!({ "task_id": task_id }))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(resolved, 1);
        let statuses = agent_statuses(&server.client, &temp.path).unwrap();
        assert!(!statuses[0].pending_question);
        stub.stop();
    }

    #[test]
    fn a_twice_dispatched_thread_starts_with_the_first_prompt_and_carries_both_ids() {
        let workdir = real_dir("dispatch-thread-dir");
        let server = TestServer::start("dispatch-thread-server");
        let (_project_id, task_id) = server_task_with(&server, &workdir);
        // Every execute opens its own session: two creates, two prompts.
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_a"}}"#),
            status_response(200, PROMPTED),
            status_response(200, r#"{"data":{"id":"ses_b"}}"#),
            status_response(200, PROMPTED),
        ]);
        let temp =
            TempRegistration::new("dispatch-thread", &registration_json(&stub.url, "pw"));
        let registry = Mutex::new(HashSet::new());

        // The two executes land in two different sessions: the thread's
        // message zero is the first execute's prompt, the second appends its
        // own under the second session.
        dispatch(&server.client, &temp.path, task_id, "first", &test_attention(), &registry).unwrap();
        dispatch(&server.client, &temp.path, task_id, "second", &test_attention(), &registry).unwrap();

        let prompt_ids: Vec<String> = stub
            .requests()
            .iter()
            .filter(|request| request.path.ends_with("/prompt"))
            .map(|request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                body["id"].as_str().unwrap().to_string()
            })
            .collect();
        let thread = thread_of(&server, task_id);
        assert_eq!(thread.len(), 2);
        assert_eq!(thread[0].text, "first");
        assert_eq!(thread[0].id, prompt_ids[0]);
        assert_eq!(thread[1].text, "second");
        assert_eq!(thread[1].id, prompt_ids[1]);
        assert_eq!(thread[0].role, "user");
        assert_eq!(thread[1].role, "user");
        assert_eq!(thread[0].kind.as_deref(), Some("prompt"));
        assert_eq!(thread[1].kind.as_deref(), Some("prompt"));
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_a"));
        assert_eq!(thread[1].session_id.as_deref(), Some("ses_b"));
        stub.stop();
    }

    // ---- the integration settings ----

    #[test]
    fn the_integration_defaults_to_off_and_opencode() {
        let server = TestServer::start("integration-defaults-server");
        let (enabled, provider) = read_integration(&server.client).unwrap();
        assert!(!enabled, "the flag is off until stored as on");
        assert_eq!(provider, DEFAULT_PROVIDER);
        assert_eq!(provider, "opencode");
    }

    #[test]
    fn the_integration_settings_round_trip_through_the_api() {
        let server = TestServer::start("integration-round-trip-server");
        set_integration_enabled(&server.client, true).unwrap();
        set_provider(&server.client, "opencode").unwrap();
        assert_eq!(
            read_integration(&server.client).unwrap(),
            (true, "opencode".to_string())
        );
        // Turning the flag off persists; the stored values are read back.
        set_integration_enabled(&server.client, false).unwrap();
        assert!(!read_integration(&server.client).unwrap().0);
        // The write path refuses an unimplemented value (the selector never
        // sends one, but the database can be hand-edited); the read side
        // keeps the empty-means-default fallback, so an empty stored value
        // reads as the default, never empty.
        write_setting(&server.client, PROVIDER_KEY, "").unwrap();
        assert_eq!(read_integration(&server.client).unwrap().1, DEFAULT_PROVIDER);
    }

    #[test]
    fn the_provider_parse_accepts_only_the_implemented_provider() {
        assert_eq!(Provider::parse("opencode").unwrap(), Provider::OpenCode);
        for value in ["claude", "pi", "", "OPENCODE", "opencode2"] {
            let error = Provider::parse(value).unwrap_err();
            assert_eq!(
                error,
                format!("the agent provider {value} is not implemented")
            );
        }
    }

    #[test]
    fn set_provider_refuses_an_unimplemented_value_and_keeps_the_selection() {
        let server = TestServer::start("integration-provider-refused-server");
        set_provider(&server.client, "opencode").unwrap();
        let error = set_provider(&server.client, "claude").unwrap_err();
        assert_eq!(error, "the agent provider claude is not implemented");
        // The refused write left the stored selection untouched.
        assert_eq!(read_integration(&server.client).unwrap().1, DEFAULT_PROVIDER);
    }

    #[test]
    fn the_provider_check_reads_the_stored_selection_through_its_fallback() {
        let server = TestServer::start("integration-provider-check-server");
        // Absent: the default parses.
        assert_eq!(
            require_supported_provider(&server.client).unwrap(),
            Provider::OpenCode
        );
        // Hand-edited empty: the read-side fallback parses as the default.
        write_setting(&server.client, PROVIDER_KEY, "").unwrap();
        assert_eq!(
            require_supported_provider(&server.client).unwrap(),
            Provider::OpenCode
        );
        // An unimplemented stored value is refused.
        write_setting(&server.client, PROVIDER_KEY, "claude").unwrap();
        assert_eq!(
            require_supported_provider(&server.client).unwrap_err(),
            "the agent provider claude is not implemented"
        );
    }

    #[test]
    fn the_integration_choice_survives_a_server_restart() {
        // The preference pair is server data now (design D15): it lives in
        // the server's database, so a restart keeps it and a different
        // database starts from the defaults (the defaults test).
        let server = TestServer::start("integration-restart-server");
        set_integration_enabled(&server.client, true).unwrap();
        set_provider(&server.client, "opencode").unwrap();

        // The only clean stop is the authenticated shutdown; the respawn
        // reads the same folder, config and database.
        shutdown(&server.dir).unwrap();
        crate::server_process::spawn(&server.dir).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !matches!(
            server.client.refresh(),
            crate::server_client::ConnectionState::Connected { .. }
        ) {
            assert!(
                std::time::Instant::now() < deadline,
                "the client must reconnect to the restarted server"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            read_integration(&server.client).unwrap(),
            (true, "opencode".to_string())
        );
    }

    // ---- the gate ----

    #[test]
    fn the_gate_refuses_while_the_integration_is_off_and_passes_when_on() {
        let server = TestServer::start("integration-gate-server");
        let error = require_integration_enabled(&server.client).unwrap_err();
        assert_eq!(error, DISABLED_ERROR);
        set_integration_enabled(&server.client, true).unwrap();
        require_integration_enabled(&server.client).unwrap();
    }

    #[test]
    fn the_gate_refuses_while_off_and_calls_neither_the_resolver_nor_the_action() {
        let server = TestServer::start("gated-call-off-server");
        let mut resolved = 0;
        let mut acted = 0;
        let error = gated_call(
            &server.client,
            || {
                resolved += 1;
                Ok(PathBuf::from("service.json"))
            },
            |_registration| {
                acted += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error, DISABLED_ERROR);
        assert_eq!(resolved, 0);
        assert_eq!(acted, 0);
    }

    #[test]
    fn the_gate_refuses_an_unimplemented_provider_and_calls_neither_seam() {
        let server = TestServer::start("gated-call-bad-provider-server");
        set_integration_enabled(&server.client, true).unwrap();
        // The stored selection is unimplemented (hand-edited database): the
        // refusal is the provider error, before the registration or the call.
        write_setting(&server.client, PROVIDER_KEY, "claude").unwrap();
        let mut resolved = 0;
        let mut acted = 0;
        let error = gated_call(
            &server.client,
            || {
                resolved += 1;
                Ok(PathBuf::from("service.json"))
            },
            |_registration| {
                acted += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error, "the agent provider claude is not implemented");
        assert_eq!(resolved, 0);
        assert_eq!(acted, 0);
    }

    #[test]
    fn a_resolver_error_propagates_and_the_action_is_not_called() {
        let server = TestServer::start("gated-call-resolver-error-server");
        set_integration_enabled(&server.client, true).unwrap();
        let mut acted = 0;
        let error = gated_call(
            &server.client,
            || Err("the OpenCode service registration is not usable".to_string()),
            |_registration| {
                acted += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error, "the OpenCode service registration is not usable");
        assert_eq!(acted, 0);
    }

    #[test]
    fn a_resolved_path_reaches_the_action_and_its_result_returns() {
        let server = TestServer::start("gated-call-ok-server");
        set_integration_enabled(&server.client, true).unwrap();
        let path = real_dir("gated-call-ok-registration");
        let mut seen: Option<PathBuf> = None;
        let result: String = gated_call(
            &server.client,
            || Ok(PathBuf::from(&path)),
            |registration| {
                seen = Some(registration.to_path_buf());
                Ok("done".to_string())
            },
        )
        .unwrap();
        assert_eq!(result, "done");
        assert_eq!(seen, Some(PathBuf::from(&path)));
    }

    // ---- the connection test ----

    #[test]
    fn a_healthy_service_is_reported_with_its_version() {
        let stub = Stub::start(vec![status_response(200, r#"{"version":"2.5.0"}"#)]);
        let temp = TempRegistration::new("conn-success", &registration_json(&stub.url, "pw"));
        let result = connection_result(crate::opencode::service::verify_from(&temp.path));
        assert!(result.ok);
        assert_eq!(result.version.as_deref(), Some("2.5.0"));
        assert_eq!(result.reason, None);
        stub.stop();
    }

    #[test]
    fn a_missing_registration_is_reported_as_not_running() {
        // The registration file was never written: the provider is not
        // running, and the code says exactly that.
        let dir = db::temp_dir("conn-missing");
        let path = dir.join("service.json");
        let result = connection_result(crate::opencode::service::verify_from(&path));
        assert!(!result.ok);
        assert_eq!(result.reason.as_deref(), Some("not-running"));
        assert_eq!(result.version, None);
    }

    #[test]
    fn a_released_port_is_reported_as_unreachable() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let temp = TempRegistration::new(
            "conn-unreachable",
            &format!(
                r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
            ),
        );
        let result = connection_result(crate::opencode::service::verify_from(&temp.path));
        assert!(!result.ok);
        assert_eq!(result.reason.as_deref(), Some("unreachable"));
        assert_eq!(result.version, None);
    }

    #[test]
    fn two_401_answers_are_reported_as_auth_failed() {
        // The retry re-reads the registration and answers 401 again: the
        // credentials are refused, and both exchanges happened.
        let stub = Stub::start(vec![status_response(401, ""), status_response(401, "")]);
        let temp = TempRegistration::new("conn-auth", &registration_json(&stub.url, "pw"));
        let result = connection_result(crate::opencode::service::verify_from(&temp.path));
        assert!(!result.ok);
        assert_eq!(result.reason.as_deref(), Some("auth-failed"));
        assert_eq!(stub.request_count(), 2);
        stub.stop();
    }

    #[test]
    fn an_unsupported_version_is_reported_with_its_version() {
        for (tag, version) in [("conn-v1", "1.0.0"), ("conn-v3", "3.0.0-beta")] {
            let stub = Stub::start(vec![status_response(
                200,
                &format!(r#"{{"version":"{version}"}}"#),
            )]);
            let temp =
                TempRegistration::new(tag, &registration_json(&stub.url, "pw"));
            let result = connection_result(crate::opencode::service::verify_from(&temp.path));
            assert!(!result.ok);
            assert_eq!(result.reason.as_deref(), Some("unsupported-version"));
            // The answer's version travels so the failure can name it.
            assert_eq!(result.version.as_deref(), Some(version));
            stub.stop();
        }
    }

    #[test]
    fn every_failure_variant_maps_to_one_of_the_six_machine_codes() {
        use crate::opencode::service::{HealthError, RegistrationError};
        let cases = [
            (
                HealthError::NoRegistration(RegistrationError::Missing),
                "not-running",
            ),
            (
                HealthError::NoRegistration(RegistrationError::Io),
                "invalid-registration",
            ),
            (
                HealthError::NoRegistration(RegistrationError::Malformed),
                "invalid-registration",
            ),
            (
                HealthError::NoRegistration(RegistrationError::NoUserProfile),
                "invalid-registration",
            ),
            (HealthError::BadUrl, "invalid-registration"),
            (HealthError::Unreachable, "unreachable"),
            (HealthError::Unauthorized, "auth-failed"),
            (HealthError::Forbidden, "auth-failed"),
            (HealthError::Rejected(500), "service-rejected"),
            (HealthError::Malformed, "service-rejected"),
        ];
        for (error, code) in cases {
            let result = connection_result(Err(error));
            assert!(!result.ok);
            assert_eq!(result.reason.as_deref(), Some(code));
            assert_eq!(result.version, None);
        }
        // The unsupported version is the one failure that carries a version.
        let result = connection_result(Err(HealthError::UnsupportedVersion("1.0.0".to_string())));
        assert!(!result.ok);
        assert_eq!(result.reason.as_deref(), Some("unsupported-version"));
        assert_eq!(result.version.as_deref(), Some("1.0.0"));
    }

    // ---- the pipeline lifecycle ----

    #[test]
    fn enabling_spawns_the_pipeline_once_and_keeps_the_running_one() {
        let mut slot = None;
        let mut spawns = 0;
        sync_pipeline_slot(&mut slot, true, || {
            spawns += 1;
            Some(EventHandle::detached())
        });
        assert_eq!(spawns, 1);
        assert!(slot.is_some());
        // Already running: another enabled sync keeps the handle, the spawn
        // is not called again.
        sync_pipeline_slot(&mut slot, true, || {
            spawns += 1;
            Some(EventHandle::detached())
        });
        assert_eq!(spawns, 1);
        assert!(!slot.as_ref().unwrap().is_stopped());
    }

    #[test]
    fn disabling_stops_the_running_pipeline_and_releases_the_slot() {
        let handle = EventHandle::detached();
        let mut slot = Some(handle.clone());
        sync_pipeline_slot(&mut slot, false, || {
            panic!("a disabled sync must not spawn");
        });
        assert!(slot.is_none());
        // The stop signalled through the slot reached the stream handle:
        // the pipeline's thread ends, the sessions on the provider do not.
        assert!(handle.is_stopped());
    }

    #[test]
    fn disabling_without_a_running_pipeline_is_a_no_op() {
        let mut slot = None;
        sync_pipeline_slot(&mut slot, false, || {
            panic!("a disabled sync must not spawn");
        });
        assert!(slot.is_none());
    }

    #[test]
    fn a_spawn_without_a_registration_leaves_the_slot_empty_and_retries_next_time() {
        let mut slot = None;
        let mut spawns = 0;
        sync_pipeline_slot(&mut slot, true, || {
            spawns += 1;
            // No registration: nothing to hold, the slot stays empty.
            None
        });
        assert_eq!(spawns, 1);
        assert!(slot.is_none());
        // The next enabled sync tries again — the registration may have
        // appeared since.
        sync_pipeline_slot(&mut slot, true, || {
            spawns += 1;
            Some(EventHandle::detached())
        });
        assert_eq!(spawns, 2);
        assert!(slot.is_some());
    }

    #[test]
    fn the_connect_sync_spawns_when_the_stored_pair_is_enabled() {
        let server = TestServer::start("pipeline-on-connect-server");
        set_integration_enabled(&server.client, true).unwrap();
        let slot = Mutex::new(None);
        let mut spawns = 0;
        sync_pipeline_on_connect(&server.client, &slot, || {
            spawns += 1;
            Some(EventHandle::detached())
        });
        assert_eq!(spawns, 1);
        assert!(slot.lock().unwrap().is_some());
        // The decision re-derives the state on every transition: a pair
        // disabled on the server releases a running handle (the state a
        // server restart re-derives).
        set_integration_enabled(&server.client, false).unwrap();
        sync_pipeline_on_connect(&server.client, &slot, || {
            panic!("a disabled pair must not spawn");
        });
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn the_connect_sync_stays_idle_while_the_server_is_unavailable() {
        // A folder with a config but no server behind it: the preference
        // read fails, so the spawn decision cannot run and the slot stays
        // empty (design D15) — honest, because the pipeline reads its
        // mappings through the API anyway.
        let dir = client_folder("pipeline-server-down");
        let client = Arc::new(ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolver_for(dir.clone()),
            std::time::Duration::from_millis(50),
            Some(dir),
        ));
        client.refresh();
        let slot = Mutex::new(None);
        sync_pipeline_on_connect(&client, &slot, || {
            panic!("a failed preference read must not spawn");
        });
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn a_transition_that_re_enters_the_hook_does_not_deadlock_on_the_slot() {
        // The startup deadlock's shape: the preference read fails, the
        // failure records a connection state change, and the transition hook
        // runs on the calling thread — the hook's own sync must find the
        // slot mutex free, because the read runs before any lock is taken.
        // A read under a held lock would have this thread wait on a mutex
        // it already holds, and the test would hang instead of passing.
        let dir = client_folder("pipeline-reentrant-hook");
        let client = Arc::new(ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            resolver_for(dir.clone()),
            std::time::Duration::from_millis(50),
            Some(dir),
        ));
        let slot = Arc::new(Mutex::new(None::<EventHandle>));
        // The hook re-enters the same decision: the transition a failed read
        // records fires the hook again while the outer call is still running.
        let hook_slot = Arc::clone(&slot);
        let hook_client = Arc::clone(&client);
        client.set_transition_hook(move |_| {
            sync_pipeline_on_connect(&hook_client, &hook_slot, || {
                panic!("a failed preference read must not spawn");
            });
        });
        client.refresh();
        // Reaching the assertion at all is the proof: the re-entered hook
        // found the mutex free and the decision ran without a deadlock.
        assert!(slot.lock().unwrap().is_none());
    }

    // ---- attention tracking wiring ----

    #[test]
    fn manual_stop_interruption_is_silent_while_service_interruption_counts() {
        let server = TestServer::start("attention-stop-server");
        let (project_id, task_id) = server_twin(&server);
        let second = server_task(&server, project_id);
        write_mapping(&server.client, task_id, "ses_stop", "C:\\work", None).unwrap();
        write_mapping(&server.client, second, "ses_svc", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, INTERRUPTED),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "attention-stop",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();

        interrupt(&server.client, &temp.path, task_id, &attention).unwrap();
        let stopped = EventFrame::parse(
            r#"{"id":"evt_1","type":"session.execution.interrupted","data":{"sessionID":"ses_stop"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &stopped, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty(), "manual STOP must not chime");

        // A service-initiated interruption of another session counts.
        let service = EventFrame::parse(
            r#"{"id":"evt_2","type":"session.execution.interrupted","data":{"sessionID":"ses_svc"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &service, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        let snapshot = attention.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&project_id.to_string()), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(events[0].chime);
        stub.stop();
    }

    #[test]
    fn delete_cleanup_interruptions_do_not_add_attention() {
        let server = TestServer::start("attention-delete-task-server");
        let (_project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_del", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, INTERRUPTED),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "attention-delete-task",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();
        before_task_delete(&server.client, &temp.path, task_id, &attention);
        let frame = EventFrame::parse(
            r#"{"id":"evt_1","type":"session.execution.interrupted","data":{"sessionID":"ses_del"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &frame, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());
        stub.stop();
    }

    #[test]
    fn delete_cleanup_of_a_project_does_not_add_attention() {
        let server = TestServer::start("attention-delete-project-server");
        let (project_id, first) = server_twin(&server);
        let second = server_task(&server, project_id);
        write_mapping(&server.client, first, "ses_a", "C:\\work", None).unwrap();
        write_mapping(&server.client, second, "ses_b", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, INTERRUPTED),
            status_response(200, INTERRUPTED),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "attention-delete-project",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();
        before_project_delete(&server.client, &temp.path, project_id, &attention);
        for (event_id, session) in [("evt_a", "ses_a"), ("evt_b", "ses_b")] {
            let frame = EventFrame::parse(&format!(
                r#"{{"id":"{event_id}","type":"session.execution.interrupted","data":{{"sessionID":"{session}"}}}}"#
            ))
            .unwrap();
            forward_event(&recorder, &server.client, &temp.path, &frame, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        }
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());
        stub.stop();
    }

    #[test]
    fn live_terminal_frame_chimes_once_and_duplicate_frames_are_silent() {
        let server = TestServer::start("attention-live-server");
        let (project_id, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_x", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "attention-live",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();
        let succeeded = EventFrame::parse(
            r#"{"id":"evt_1","type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &succeeded, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        forward_event(&recorder, &server.client, &temp.path, &succeeded, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        let snapshot = attention.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&project_id.to_string()), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1, "a repeated terminal frame adds nothing");
        assert!(events[0].chime);
        assert_eq!(recorder.0.lock().unwrap().len(), 2, "fan-out is unchanged");

        // A frame of an unmapped session is ignored by the tracker.
        let foreign = EventFrame::parse(
            r#"{"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_other"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &foreign, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        assert_eq!(attention.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);
        stub.stop();
    }

    #[test]
    fn startup_resync_with_succeeded_waiting_and_pending_ask_is_silent() {
        let server = TestServer::start("attention-resync-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_y", "C:\\work", None).unwrap();
        let _: TaskMessageDto = serde_json::from_value(
            server
                .client
                .call(
                    "task_message_append",
                    json!({
                        "task_id": task_id,
                        "role": "agent",
                        "kind": "ask_question",
                        "text": "Which roses?",
                    }),
                )
                .unwrap(),
        )
        .unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_y"}}"#),
            status_response(
                200,
                r#"{"data":[{"id":"perm_1","sessionID":"ses_y","action":"bash","resources":["git push"],"message":null}]}"#,
            ),
            status_response(200, r#"{"data":{"id":"ses_y"}}"#),
            status_response(
                200,
                r#"{"data":[{"id":"perm_1","sessionID":"ses_y","action":"bash","resources":["git push"],"message":null}]}"#,
            ),
        ]);
        let temp = TempRegistration::new(
            "attention-resync",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();

        resync_statuses(&recorder, &server.client, &temp.path, &attention);
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A duplicate waiting frame and a repeat status push add nothing.
        let permission = EventFrame::parse(
            r#"{"id":"evt_p","type":"permission.asked","data":{"id":"perm_1","sessionID":"ses_y"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &permission, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        resync_statuses(&recorder, &server.client, &temp.path, &attention);
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());
        stub.stop();

        // A succeeded snapshot recorded at startup also stays silent when the
        // same terminal frame repeats.
        let server = TestServer::start("attention-resync-succeeded-server");
        let (_, task_id) = server_twin(&server);
        write_mapping(&server.client, task_id, "ses_z", "C:\\work", None).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_z","outcome":"succeeded"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp = TempRegistration::new(
            "attention-resync-succeeded",
            &registration_json(&stub.url, "pw"),
        );
        let (attention, sink) = attention_with_sink();
        let recorder = RecorderSink::default();
        resync_statuses(&recorder, &server.client, &temp.path, &attention);
        assert_eq!(attention.snapshot().total, 0);
        let repeated = EventFrame::parse(
            r#"{"id":"evt_z","type":"session.execution.succeeded","data":{"sessionID":"ses_z"}}"#,
        )
        .unwrap();
        forward_event(&recorder, &server.client, &temp.path, &repeated, &attention, &Mutex::new(HashSet::new()), &AutoFollow::default()).unwrap();
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());
        stub.stop();
    }

    #[test]
    fn attention_sync_handles_ask_lifecycle_and_project_pruning() {
        let server = TestServer::start("attention-sync-server");
        let project_id = server_project(&server, "Garden");
        let task_id = server_task(&server, project_id);
        let unmapped_task = server_task(&server, project_id);
        write_mapping(&server.client, task_id, "ses_1", "C:\\work", None).unwrap();
        set_integration_enabled(&server.client, true).unwrap();
        let (attention, sink) = attention_with_sink();

        // An ask already pending at baseline is silent.
        let first_question = ask_question_of(&server, task_id, "Which roses?");
        sync_attention(&server.client, &attention, SyncMode::Baseline);
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // Steady live round with the same pending ask: silent.
        sync_attention(&server.client, &attention, SyncMode::Live);
        assert!(sink.events().is_empty());

        // Answering clears the observation flag even though marking the
        // question answered leaves the revision alone.
        let stub = Stub::start(vec![status_response(200, PROMPTED)]);
        let temp = TempRegistration::new(
            "attention-sync-answer",
            &registration_json(&stub.url, "pw"),
        );
        answer_question(
            &server.client,
            &temp.path,
            &first_question,
            "The red ones",
            &attention,
        )
        .unwrap();
        stub.stop();

        // An ask on an unmapped task is ignored.
        let _ = ask_question_of(&server, unmapped_task, "Unmapped?");
        sync_attention(&server.client, &attention, SyncMode::Live);
        assert_eq!(attention.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A new ask after the answer counts once.
        let _ = ask_question_of(&server, task_id, "Which pot?");
        sync_attention(&server.client, &attention, SyncMode::Live);
        let snapshot = attention.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get(&project_id.to_string()), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(events[0].chime);

        // A second pending ask while the task is already waiting adds nothing.
        let _ = ask_question_of(&server, task_id, "And the soil?");
        sync_attention(&server.client, &attention, SyncMode::Live);
        assert_eq!(attention.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);

        // While the integration is off the sync records nothing.
        let second_task = server_task(&server, project_id);
        write_mapping(&server.client, second_task, "ses_2", "C:\\work", None).unwrap();
        set_integration_enabled(&server.client, false).unwrap();
        let _ = ask_question_of(&server, second_task, "Off?");
        sync_attention(&server.client, &attention, SyncMode::Live);
        assert_eq!(attention.snapshot(), snapshot);
        assert_eq!(sink.events().len(), 1);

        // A project deleted elsewhere prunes its count silently.
        set_integration_enabled(&server.client, true).unwrap();
        server
            .client
            .call("project_delete", json!({ "id": project_id }))
            .unwrap();
        sync_attention(&server.client, &attention, SyncMode::Live);
        assert_eq!(attention.snapshot().total, 0);
        let events = sink.events();
        assert_eq!(events.len(), 2);
        assert!(!events[1].chime);
        assert_eq!(events[1].total, 0);
    }

    // ---- automatic continuation (auto-follow) ----

    #[test]
    fn auto_follow_dispatches_each_forward_step_with_its_rendered_contract() {
        for (origin, target) in [
            ("explore", "propose"),
            ("propose", "apply"),
            ("apply", "verify"),
            ("verify", "archive"),
        ] {
            let workdir = real_dir(&format!("auto-follow-step-dir-{origin}"));
            let server = TestServer::start(&format!("auto-follow-step-{origin}-server"));
            let (_project_id, task_id) =
                project_task_at(&server, "Garden", Some(&workdir), target);
            server
                .client
                .call(
                    "task_update",
                    json!({
                        "id": task_id,
                        "title": "Water plants",
                        "description": "Updated after the completed phase",
                    }),
                )
                .unwrap();
            set_integration_enabled(&server.client, true).unwrap();
            write_mapping(&server.client, task_id, "ses_old", &workdir, Some(origin)).unwrap();
            let stub = Stub::start(vec![
                status_response(
                    200,
                    r#"{"data":[{"id":"msg_old","time":{"created":100},"type":"assistant","content":[{"type":"text","text":"done"}]}]}"#,
                ),
                status_response(200, CREATED),
                status_response(200, PROMPTED),
            ]);
            let temp = TempRegistration::new(
                &format!("auto-follow-step-{origin}"),
                &registration_json(&stub.url, "pw"),
            );
            let recorder = RecorderSink::default();
            let attention = test_attention();
            let registry = Mutex::new(HashSet::new());
            let follow = AutoFollow::default();

            forward_event(
                &recorder,
                &server.client,
                &temp.path,
                &stream_frame("session.execution.succeeded", "ses_old"),
                &attention,
                &registry,
                &follow,
            )
            .unwrap();

            let context = read_follow_context(&server.client, task_id).unwrap();
            let expected =
                phase_contracts::render(target, &context.task, &context.project_name).unwrap();
            assert!(
                expected.contains("Updated after the completed phase"),
                "the updated description must enter the next contract"
            );
            let requests = stub.requests();
            assert_eq!(requests.len(), 3, "{origin} -> {target}: {requests:?}");
            assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
            assert_eq!(requests[1].path, "/api/session");
            assert_eq!(requests[2].path, "/api/session/ses_new/prompt");
            let sent: Value = serde_json::from_slice(&requests[2].body).unwrap();
            assert_eq!(sent["text"], json!(expected));
            let message_id = sent["id"].as_str().unwrap().to_string();

            // The previous run's backfilled history comes first, then the
            // prompt enters the thread under the sent message id ordered
            // after it; a later backfill of the same prompt does not duplicate.
            let thread = stored_thread(&server, task_id);
            assert_eq!(thread.len(), 2, "{origin} -> {target}: {thread:?}");
            assert_eq!(thread[0].id, "msg_old");
            assert_eq!(thread[0].role, "agent");
            assert_eq!(thread[0].kind.as_deref(), Some("reply"));
            assert_eq!(thread[0].text, "done");
            assert_eq!(thread[0].session_id.as_deref(), Some("ses_old"));
            assert_eq!(thread[1].id, message_id);
            assert_eq!(thread[1].role, "user");
            assert_eq!(thread[1].kind.as_deref(), Some("prompt"));
            assert_eq!(thread[1].text, expected);
            assert_eq!(thread[1].session_id.as_deref(), Some("ses_new"));
            server
                .client
                .call(
                    "task_message_backfill",
                    json!({
                        "task_id": task_id,
                        "session_id": "ses_new",
                        "messages": [{
                            "id": message_id,
                            "role": "user",
                            "text": expected,
                            "createdAt": 1,
                        }],
                    }),
                )
                .unwrap();
            assert_eq!(stored_thread(&server, task_id).len(), 2);

            // A fresh session and run record are appended; the old run stays.
            let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
            assert_eq!(mapping.session_id, "ses_new");
            assert_eq!(mapping.directory, workdir);
            assert_eq!(mapping.dispatch_status.as_deref(), Some(target));
            assert_eq!(run_count(&server, task_id), 2);
            // The application never moves the card: it stays in the target.
            assert_eq!(stored_status(&server, task_id), target);

            let payloads = recorder.0.lock().unwrap();
            assert_eq!(payloads.len(), 2, "{origin} -> {target}: {payloads:?}");
            assert_eq!(payloads[0]["kind"], json!("event"));
            assert_eq!(payloads[0]["event"], json!("session.execution.succeeded"));
            assert_eq!(
                payloads[1],
                json!({
                    "kind": "status",
                    "status": {
                        "taskId": task_id,
                        "sessionId": "ses_new",
                        "outcome": null,
                        "permissions": [],
                        "pendingQuestion": false,
                        "error": null,
                    },
                })
            );
            drop(payloads);
            stub.stop();
        }
    }

    #[test]
    fn archive_success_ends_the_flow_without_a_dispatch() {
        let workdir = real_dir("auto-follow-archive-dir");
        let server = TestServer::start("auto-follow-archive-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "done");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("archive")).unwrap();
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp = TempRegistration::new(
            "auto-follow-archive",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(run_count(&server, task_id), 1);
        assert!(stored_thread(&server, task_id).is_empty());
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        assert_eq!(mapping.dispatch_status.as_deref(), Some("archive"));
        assert_eq!(stored_status(&server, task_id), "done");
        assert_eq!(recorder.0.lock().unwrap().len(), 1);
        stub.stop();
    }

    #[test]
    fn unchanged_status_bounce_and_arbitrary_jump_do_not_continue() {
        for (origin, current) in [
            ("explore", "explore"),
            ("verify", "apply"),
            ("propose", "verify"),
        ] {
            let workdir = real_dir(&format!("auto-follow-skip-dir-{origin}"));
            let server = TestServer::start(&format!("auto-follow-skip-{origin}-server"));
            let (_project_id, task_id) =
                project_task_at(&server, "Garden", Some(&workdir), current);
            set_integration_enabled(&server.client, true).unwrap();
            write_mapping(&server.client, task_id, "ses_old", &workdir, Some(origin)).unwrap();
            let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
            let temp = TempRegistration::new(
                &format!("auto-follow-skip-{origin}"),
                &registration_json(&stub.url, "pw"),
            );
            let recorder = RecorderSink::default();
            let attention = test_attention();
            let registry = Mutex::new(HashSet::new());
            let follow = AutoFollow::default();

            forward_event(
                &recorder,
                &server.client,
                &temp.path,
                &stream_frame("session.execution.succeeded", "ses_old"),
                &attention,
                &registry,
                &follow,
            )
            .unwrap();

            let requests = stub.requests();
            assert_eq!(requests.len(), 1, "{origin} in {current}");
            assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
            assert_eq!(run_count(&server, task_id), 1);
            let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
            assert_eq!(mapping.session_id, "ses_old");
            assert_eq!(stored_status(&server, task_id), current);
            let payloads = recorder.0.lock().unwrap();
            assert_eq!(payloads.len(), 1);
            assert_eq!(payloads[0]["kind"], json!("event"));
            drop(payloads);
            stub.stop();
        }
    }

    #[test]
    fn a_manual_move_after_completion_never_starts_a_run() {
        let workdir = real_dir("auto-follow-manual-dir");
        let server = TestServer::start("auto-follow-manual-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("propose")).unwrap();
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp = TempRegistration::new(
            "auto-follow-manual",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        // The run succeeds while the card is still in its dispatched status.
        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();
        assert_eq!(run_count(&server, task_id), 1);

        // The user moves the card afterwards: no frame arrives, no dispatch.
        server
            .client
            .call(
                "task_move",
                json!({ "task_id": task_id, "target_status": "apply", "target_index": 0 }),
            )
            .unwrap();
        assert_eq!(stored_status(&server, task_id), "apply");
        assert_eq!(stub.request_count(), 1);
        assert_eq!(run_count(&server, task_id), 1);
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        stub.stop();
    }

    #[test]
    fn failed_and_interrupted_frames_never_continue() {
        for event_type in ["session.execution.failed", "session.execution.interrupted"] {
            let workdir = real_dir(&format!("auto-follow-terminal-dir-{event_type}"));
            let server = TestServer::start(&format!("auto-follow-terminal-{event_type}-server"));
            let (_project_id, task_id) =
                project_task_at(&server, "Garden", Some(&workdir), "propose");
            set_integration_enabled(&server.client, true).unwrap();
            write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
            let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
            let temp = TempRegistration::new(
                &format!("auto-follow-terminal-{event_type}"),
                &registration_json(&stub.url, "pw"),
            );
            let recorder = RecorderSink::default();
            let attention = test_attention();
            let registry = Mutex::new(HashSet::new());
            let follow = AutoFollow::default();

            forward_event(
                &recorder,
                &server.client,
                &temp.path,
                &stream_frame(event_type, "ses_old"),
                &attention,
                &registry,
                &follow,
            )
            .unwrap();

            let requests = stub.requests();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
            assert_eq!(run_count(&server, task_id), 1);
            let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
            assert_eq!(mapping.session_id, "ses_old");
            let payloads = recorder.0.lock().unwrap();
            assert_eq!(payloads.len(), 1);
            assert_eq!(payloads[0]["event"], json!(event_type));
            drop(payloads);
            stub.stop();
        }
    }

    #[test]
    fn pending_ask_blocks_automatic_continuation() {
        let workdir = real_dir("auto-follow-ask-dir");
        let server = TestServer::start("auto-follow-ask-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let question_id = ask_question_of(&server, task_id, "Which roses?");
        let context = read_follow_context(&server.client, task_id).unwrap();
        assert_eq!(context.task.id, task_id);
        assert_eq!(context.project_name, "Garden");
        assert!(context.pending_question);
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp =
            TempRegistration::new("auto-follow-ask", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(run_count(&server, task_id), 1);
        let thread = stored_thread(&server, task_id);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].id, question_id);
        assert_eq!(thread[0].answered_at, None);
        assert_eq!(recorder.0.lock().unwrap().len(), 1);
        stub.stop();
    }

    #[test]
    fn integration_off_skips_and_reenabling_does_not_replay_completed_runs() {
        let workdir = real_dir("auto-follow-off-dir");
        let server = TestServer::start("auto-follow-off-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![
            status_response(200, EMPTY_HISTORY),
            status_response(200, r#"{"data":{"id":"ses_old","outcome":"succeeded"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, EMPTY_HISTORY),
        ]);
        let temp =
            TempRegistration::new("auto-follow-off", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();
        let frame = stream_frame("session.execution.succeeded", "ses_old");

        // The completion arrives while the integration is off: no dispatch.
        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &frame,
            &attention,
            &registry,
            &follow,
        )
        .unwrap();
        assert_eq!(stub.request_count(), 1);
        assert_eq!(run_count(&server, task_id), 1);

        // Turning it on resynchronizes status only and never replays the
        // already completed run; the duplicate frame is consumed too.
        set_integration_enabled(&server.client, true).unwrap();
        resync_statuses(&recorder, &server.client, &temp.path, &attention);
        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &frame,
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(requests[1].path, "/api/session/ses_old");
        assert_eq!(requests[2].path, "/api/session/ses_old/permission");
        assert!(requests[3].path.starts_with("/api/session/ses_old/message?"));
        assert!(requests
            .iter()
            .all(|request| request.path != "/api/session"));
        assert!(requests
            .iter()
            .all(|request| !request.path.ends_with("/prompt")));
        assert_eq!(run_count(&server, task_id), 1);
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 3, "unexpected payloads: {payloads:?}");
        assert_eq!(payloads[0]["kind"], json!("event"));
        assert_eq!(payloads[1]["kind"], json!("status"));
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_old"));
        assert_eq!(payloads[1]["status"]["outcome"], json!("succeeded"));
        assert_eq!(payloads[2]["kind"], json!("event"));
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn an_unimplemented_provider_blocks_automatic_continuation() {
        let workdir = real_dir("auto-follow-provider-dir");
        let server = TestServer::start("auto-follow-provider-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_setting(&server.client, PROVIDER_KEY, "mystery").unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp = TempRegistration::new(
            "auto-follow-provider",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(run_count(&server, task_id), 1);
        assert_eq!(recorder.0.lock().unwrap().len(), 1);
        stub.stop();
    }

    #[test]
    fn an_in_flight_dispatch_skips_automatic_continuation_silently() {
        let workdir = real_dir("auto-follow-busy-dir");
        let server = TestServer::start("auto-follow-busy-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp =
            TempRegistration::new("auto-follow-busy", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::from([task_id]));
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(run_count(&server, task_id), 1);
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 1, "busy skip is silent: {payloads:?}");
        assert_eq!(payloads[0]["kind"], json!("event"));
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn a_missing_or_stale_workdir_surfaces_the_error_once_without_retry() {
        for (tag, error_needle) in [
            ("missing", "working directory"),
            ("stale", "does not exist or is not a directory"),
        ] {
            let root = real_dir(&format!("auto-follow-fail-root-{tag}"));
            let workdir = if tag == "missing" {
                None
            } else {
                Some(format!("{root}-gone"))
            };
            let server = TestServer::start(&format!("auto-follow-fail-{tag}-server"));
            let (_project_id, task_id) =
                project_task_at(&server, "Garden", workdir.as_deref(), "propose");
            set_integration_enabled(&server.client, true).unwrap();
            write_mapping(&server.client, task_id, "ses_old", &root, Some("explore")).unwrap();
            let stub = Stub::start(vec![
                status_response(200, EMPTY_HISTORY),
                status_response(200, EMPTY_HISTORY),
            ]);
            let temp = TempRegistration::new(
                &format!("auto-follow-fail-{tag}"),
                &registration_json(&stub.url, "pw"),
            );
            let recorder = RecorderSink::default();
            let attention = test_attention();
            let registry = Mutex::new(HashSet::new());
            let follow = AutoFollow::default();
            let frame = stream_frame("session.execution.succeeded", "ses_old");

            forward_event(
                &recorder,
                &server.client,
                &temp.path,
                &frame,
                &attention,
                &registry,
                &follow,
            )
            .unwrap();

            let requests = stub.requests();
            assert_eq!(requests.len(), 1, "{tag}: {requests:?}");
            assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
            assert_eq!(run_count(&server, task_id), 1);
            assert!(stored_thread(&server, task_id).is_empty());
            let payloads = recorder.0.lock().unwrap();
            assert_eq!(payloads.len(), 2, "{tag}: {payloads:?}");
            assert_eq!(payloads[0]["kind"], json!("event"));
            assert_eq!(payloads[1]["kind"], json!("status"));
            assert_eq!(payloads[1]["status"]["taskId"], json!(task_id));
            assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_old"));
            assert_eq!(payloads[1]["status"]["outcome"], json!("succeeded"));
            assert_eq!(payloads[1]["status"]["permissions"], json!([]));
            assert_eq!(payloads[1]["status"]["pendingQuestion"], json!(false));
            let message = payloads[1]["status"]["error"].as_str().unwrap();
            assert!(message.contains(error_needle), "{tag}: {message}");
            drop(payloads);

            // The duplicate succeeded frame hits the consumed session id: it
            // backfills again but never retries the failed automatic dispatch.
            forward_event(
                &recorder,
                &server.client,
                &temp.path,
                &frame,
                &attention,
                &registry,
                &follow,
            )
            .unwrap();
            let requests = stub.requests();
            assert_eq!(requests.len(), 2, "{tag}: {requests:?}");
            assert!(requests[1].path.starts_with("/api/session/ses_old/message?"));
            assert_eq!(run_count(&server, task_id), 1);
            assert!(stored_thread(&server, task_id).is_empty());
            let payloads = recorder.0.lock().unwrap();
            assert_eq!(payloads.len(), 3, "{tag}: {payloads:?}");
            assert_eq!(
                payloads
                    .iter()
                    .filter(|payload| payload["kind"] == json!("status"))
                    .count(),
                1,
                "{tag}: a failed attempt must not be retried"
            );
            drop(payloads);
            assert_eq!(stored_status(&server, task_id), "propose");
            stub.stop();
        }
    }

    #[test]
    fn a_session_create_failure_is_surfaced_on_the_card_without_a_retry() {
        let workdir = real_dir("auto-follow-service-dir");
        let server = TestServer::start("auto-follow-service-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![
            status_response(200, EMPTY_HISTORY),
            status_response(500, ""),
        ]);
        let temp =
            TempRegistration::new("auto-follow-service", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(requests[1].path, "/api/session");
        assert!(requests.iter().all(|request| !request.path.ends_with("/prompt")));
        assert_eq!(run_count(&server, task_id), 1);
        assert!(stored_thread(&server, task_id).is_empty());
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        let message = payloads[1]["status"]["error"].as_str().unwrap();
        assert!(message.contains("HTTP 500"), "unexpected error: {message}");
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_old"));
        assert_eq!(payloads[1]["status"]["outcome"], json!("succeeded"));
        drop(payloads);
        assert_eq!(stored_status(&server, task_id), "propose");
        stub.stop();
    }

    #[test]
    fn a_prompt_failure_adds_no_thread_prompt_and_keeps_a_late_pending_ask() {
        let workdir = real_dir("auto-follow-prompt-fail-dir");
        let server = TestServer::start("auto-follow-prompt-fail-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        // The pending ask races in after the gate read: it is raised while
        // the automatic dispatch is creating its fresh session.
        let client = Arc::clone(&server.client);
        let stub = Stub::start_with_hook(
            vec![
                status_response(200, EMPTY_HISTORY),
                status_response(200, CREATED),
                status_response(500, ""),
            ],
            Arc::new(move |count: usize| {
                if count == 2 {
                    client
                        .call(
                            "task_message_append",
                            json!({
                                "task_id": task_id,
                                "role": "agent",
                                "kind": "ask_question",
                                "text": "Which pot?",
                            }),
                        )
                        .unwrap();
                }
            }),
        );
        let temp = TempRegistration::new(
            "auto-follow-prompt-fail",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].path, "/api/session/ses_new/prompt");
        // The thread carries only the pending ask: no automatic prompt was
        // appended and the failed delivery left the question pending.
        let thread = stored_thread(&server, task_id);
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].kind.as_deref(), Some("ask_question"));
        assert_eq!(thread[0].answered_at, None);
        assert_eq!(recorder.0.lock().unwrap().len(), 2);
        assert_eq!(stored_status(&server, task_id), "propose");
        stub.stop();
    }

    #[test]
    fn automatic_delivery_resolves_an_ask_raised_after_the_gate_read() {
        let workdir = real_dir("auto-follow-ask-delivery-dir");
        let server = TestServer::start("auto-follow-ask-delivery-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let client = Arc::clone(&server.client);
        let stub = Stub::start_with_hook(
            vec![
                status_response(200, EMPTY_HISTORY),
                status_response(200, CREATED),
                status_response(200, PROMPTED),
            ],
            Arc::new(move |count: usize| {
                if count == 2 {
                    client
                        .call(
                            "task_message_append",
                            json!({
                                "task_id": task_id,
                                "role": "agent",
                                "kind": "ask_question",
                                "text": "Which pot?",
                            }),
                        )
                        .unwrap();
                }
            }),
        );
        let temp = TempRegistration::new(
            "auto-follow-ask-delivery",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let thread = stored_thread(&server, task_id);
        assert_eq!(thread.len(), 2, "unexpected thread: {thread:?}");
        let question = thread
            .iter()
            .find(|message| message.kind.as_deref() == Some("ask_question"))
            .unwrap();
        assert!(
            question.answered_at.is_some(),
            "delivery must resolve the pending ask"
        );
        let prompt = thread
            .iter()
            .find(|message| message.kind.as_deref() == Some("prompt"))
            .unwrap();
        assert_eq!(prompt.role, "user");
        assert_eq!(prompt.session_id.as_deref(), Some("ses_new"));
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_new"));
        assert_eq!(payloads[1]["status"]["error"], json!(null));
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn duplicate_succeeded_frames_dispatch_the_next_phase_once() {
        let workdir = real_dir("auto-follow-duplicate-dir");
        let server = TestServer::start("auto-follow-duplicate-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![
            status_response(200, EMPTY_HISTORY),
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "auto-follow-duplicate",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();
        let frame = stream_frame("session.execution.succeeded", "ses_old");

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &frame,
            &attention,
            &registry,
            &follow,
        )
        .unwrap();
        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &frame,
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path == "/api/session")
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path.ends_with("/prompt"))
                .count(),
            1
        );
        assert_eq!(run_count(&server, task_id), 2);
        assert_eq!(stored_thread(&server, task_id).len(), 1);
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(
            payloads
                .iter()
                .filter(|payload| payload["kind"] == json!("status"))
                .count(),
            1
        );
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn startup_and_reconnect_resync_with_phase_origin_never_trigger_a_dispatch() {
        let workdir = real_dir("auto-follow-resync-dir");
        let server = TestServer::start("auto-follow-resync-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_old","outcome":"succeeded"}}"#),
            status_response(200, r#"{"data":[]}"#),
            status_response(200, r#"{"data":{"id":"ses_old","outcome":"succeeded"}}"#),
            status_response(200, r#"{"data":[]}"#),
        ]);
        let temp =
            TempRegistration::new("auto-follow-resync", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();

        resync_statuses(&recorder, &server.client, &temp.path, &attention);
        resync_statuses(&recorder, &server.client, &temp.path, &attention);

        let requests = stub.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests
            .iter()
            .all(|request| request.path == "/api/session/ses_old"
                || request.path == "/api/session/ses_old/permission"));
        assert!(requests
            .iter()
            .all(|request| !request.path.ends_with("/prompt")));
        assert_eq!(run_count(&server, task_id), 1);
        assert!(stored_thread(&server, task_id).is_empty());
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        for payload in payloads.iter() {
            assert_eq!(payload["kind"], json!("status"));
            assert_eq!(payload["status"]["sessionId"], json!("ses_old"));
            assert_eq!(payload["status"]["outcome"], json!("succeeded"));
        }
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn a_reattached_phase_run_completes_live_and_continues_once() {
        let workdir = real_dir("auto-follow-reattach-dir");
        let server = TestServer::start("auto-follow-reattach-server");
        let (_project_id, task_id) =
            project_task_at(&server, "Garden", Some(&workdir), "explore");
        set_integration_enabled(&server.client, true).unwrap();
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":{"id":"ses_old"}}"#),
            status_response(200, PROMPTED),
            status_response(200, EMPTY_HISTORY),
            status_response(200, r#"{"data":{"id":"ses_next"}}"#),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "auto-follow-reattach",
            &registration_json(&stub.url, "pw"),
        );
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());

        // A real phase dispatch persists its origin before the app restarts.
        dispatch(
            &server.client,
            &temp.path,
            task_id,
            "explore phase prompt",
            &attention,
            &registry,
        )
        .unwrap();
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        assert_eq!(mapping.dispatch_status.as_deref(), Some("explore"));

        // While the session is still running the card moves to the next phase.
        server
            .client
            .call(
                "task_move",
                json!({ "task_id": task_id, "target_status": "propose", "target_index": 0 }),
            )
            .unwrap();

        // A fresh pipeline after the restart sees the live completion.
        let follow = AutoFollow::default();
        let recorder = RecorderSink::default();
        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let latest = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(latest.session_id, "ses_next");
        assert_eq!(latest.dispatch_status.as_deref(), Some("propose"));
        assert_eq!(stored_status(&server, task_id), "propose");
        let context = read_follow_context(&server.client, task_id).unwrap();
        let expected =
            phase_contracts::render("propose", &context.task, &context.project_name).unwrap();
        let thread = stored_thread(&server, task_id);
        assert_eq!(thread.len(), 2, "unexpected thread: {thread:?}");
        assert_eq!(thread[0].text, "explore phase prompt");
        assert_eq!(thread[0].session_id.as_deref(), Some("ses_old"));
        assert_eq!(thread[1].text, expected);
        assert_eq!(thread[1].session_id.as_deref(), Some("ses_next"));
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_next"));
        assert_eq!(payloads[1]["status"]["error"], json!(null));
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn a_run_without_a_recorded_phase_origin_does_not_continue() {
        let workdir = real_dir("auto-follow-legacy-dir");
        let server = TestServer::start("auto-follow-legacy-server");
        let (_project_id, task_id) = project_task_at(&server, "Garden", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        // A legacy or follow-up-created run carries no dispatch status.
        write_mapping(&server.client, task_id, "ses_old", &workdir, None).unwrap();
        let stub = Stub::start(vec![status_response(200, EMPTY_HISTORY)]);
        let temp =
            TempRegistration::new("auto-follow-legacy", &registration_json(&stub.url, "pw"));
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].path.starts_with("/api/session/ses_old/message?"));
        assert_eq!(run_count(&server, task_id), 1);
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_old");
        assert_eq!(mapping.dispatch_status, None);
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["kind"], json!("event"));
        drop(payloads);
        stub.stop();
    }

    #[test]
    fn a_card_in_another_project_continues_with_its_own_project_name() {
        let workdir = real_dir("auto-follow-other-project-dir");
        let server = TestServer::start("auto-follow-other-project-server");
        let (_garden, _other_task) =
            project_task_at(&server, "Garden", None, "backlog");
        let (_depot, task_id) =
            project_task_at(&server, "Depot", Some(&workdir), "propose");
        set_integration_enabled(&server.client, true).unwrap();
        write_mapping(&server.client, task_id, "ses_old", &workdir, Some("explore")).unwrap();
        let stub = Stub::start(vec![
            status_response(200, EMPTY_HISTORY),
            status_response(200, CREATED),
            status_response(200, PROMPTED),
        ]);
        let temp = TempRegistration::new(
            "auto-follow-other-project",
            &registration_json(&stub.url, "pw"),
        );
        let recorder = RecorderSink::default();
        let attention = test_attention();
        let registry = Mutex::new(HashSet::new());
        let follow = AutoFollow::default();

        forward_event(
            &recorder,
            &server.client,
            &temp.path,
            &stream_frame("session.execution.succeeded", "ses_old"),
            &attention,
            &registry,
            &follow,
        )
        .unwrap();

        let context = read_follow_context(&server.client, task_id).unwrap();
        let expected =
            phase_contracts::render("propose", &context.task, &context.project_name).unwrap();
        assert!(expected.contains("in project Depot."));
        let requests = stub.requests();
        assert_eq!(requests.len(), 3);
        let sent: Value = serde_json::from_slice(&requests[2].body).unwrap();
        assert_eq!(sent["text"], json!(expected));
        let mapping = read_mapping(&server.client, task_id).unwrap().unwrap();
        assert_eq!(mapping.session_id, "ses_new");
        assert_eq!(mapping.dispatch_status.as_deref(), Some("propose"));
        let payloads = recorder.0.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[1]["status"]["sessionId"], json!("ses_new"));
        drop(payloads);
        stub.stop();
    }
}
