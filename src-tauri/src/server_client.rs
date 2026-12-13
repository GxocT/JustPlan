//! The client service that owns the connection to the planner server.
//!
//! One place speaks to the server: it holds the deployment mode (through the
//! SCM seam in [`crate::service_mode`]), re-checked on every resolve so an
//! install or an uninstall moves the deployment under the running client,
//! resolves the server config from the mode's folder, probes the liveness
//! endpoint on a background thread and keeps the connected/unavailable state
//! every surface reads. Data commands go through [`ServerClient::call`];
//! nothing else in the client opens a socket. An unreachable server is
//! always a state, never a crash (design D2, client-connection spec).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use justplan_core::server_config::{self, ConfigRead, ServerConfig};

use crate::server_http;

/// How often the background thread probes the liveness endpoint.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long [`ServerClient::ensure_server`] waits for a freshly started
/// server to answer the liveness probe.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the readiness wait re-resolves the config and probes.
const READY_POLL: Duration = Duration::from_millis(100);

/// The deployment mode the service detection selected. The connection
/// service holds it in an atomic: an install or an uninstall moves the
/// deployment under the running client, and the mode follows (design D10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Portable,
    Service,
}

impl Mode {
    /// The encoding the mode cell stores.
    fn code(self) -> u8 {
        match self {
            Mode::Portable => 0,
            Mode::Service => 1,
        }
    }

    fn from_code(code: u8) -> Mode {
        if code == 1 {
            Mode::Service
        } else {
            Mode::Portable
        }
    }
}

/// The mode cell: a fresh atomic holding the starting mode. Production
/// builds it in [`ServerClient::start`], tests build one per client.
#[cfg(test)]
pub(crate) fn mode_cell(mode: Mode) -> Arc<AtomicU8> {
    Arc::new(AtomicU8::new(mode.code()))
}

/// The connection state every UI surface and command reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connected { version: String },
    Unavailable { reason: String },
}

/// What a failed [`ServerClient::call`] means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallFailure {
    /// The request never reached a healthy server.
    Unavailable(String),
    /// The server answered a failure; the message is the server's own.
    Api(String),
}

/// Where the config comes from: the production resolver reads the mode's
/// folder, tests inject one. The `Err` string is the reason the server is
/// unavailable, ready for the state.
pub(crate) type Resolve = Arc<dyn Fn() -> Result<ServerConfig, String> + Send + Sync>;

/// Invoked whenever the connection state changes. The app wires it to the
/// `server:state` event so the server-unavailable state appears and
/// disappears without the frontend polling (design D7). A repeated state
/// never fires — the probe re-answering every couple of seconds is not a
/// change.
type TransitionHook = Arc<dyn Fn(ConnectionState) + Send + Sync>;

pub struct ServerClient {
    /// The deployment mode, re-checked whenever the config resolves: an
    /// install or an uninstall moves the deployment under the running
    /// client (design D10).
    mode: Arc<AtomicU8>,
    /// The folder the portable server binary is spawned from. A test points
    /// it at a fixture; without one the folder resolves from the current
    /// mode at spawn time.
    spawn_dir: Option<PathBuf>,
    resolve: Resolve,
    state: Arc<Mutex<ConnectionState>>,
    hook: Arc<Mutex<Option<TransitionHook>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ServerClient {
    /// The production client: detects the mode through the service manager
    /// and starts probing in the background. The resolve re-checks the
    /// deployment on every round, so an install or an uninstall moves the
    /// client to the new mode without a restart (design D10).
    pub fn start() -> Self {
        let mode = Arc::new(AtomicU8::new(
            crate::service_mode::mode_for(crate::service_mode::installed()).code(),
        ));
        let resolve: Resolve = {
            let mode = Arc::clone(&mode);
            Arc::new(move || {
                let detected = crate::service_mode::mode_for(crate::service_mode::installed());
                mode.store(detected.code(), Ordering::Release);
                read_mode_config(detected)
            })
        };
        Self::spawn(mode, resolve, POLL_INTERVAL)
    }

    /// Spawns the background probe with an explicit mode, config resolver and
    /// cadence. The production path uses [`ServerClient::start`]; tests pass
    /// stubs and a short interval.
    fn spawn(mode: Arc<AtomicU8>, resolve: Resolve, interval: Duration) -> Self {
        // Without an injected folder the spawn resolves from the current
        // mode, so a client that watched an uninstall still spawns from the
        // portable folder next to its own executable.
        Self::spawn_in(mode, resolve, interval, None)
    }

    /// The full constructor: the spawn folder is injected so a test runs the
    /// whole portable-startup flow against its own fixture folder.
    pub(crate) fn spawn_in(
        mode: Arc<AtomicU8>,
        resolve: Resolve,
        interval: Duration,
        spawn_dir: Option<PathBuf>,
    ) -> Self {
        let state = Arc::new(Mutex::new(ConnectionState::Unavailable {
            reason: "the server has not been reached yet".to_string(),
        }));
        let hook: Arc<Mutex<Option<TransitionHook>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (resolve, state, stop, hook, mode) = (
                Arc::clone(&resolve),
                Arc::clone(&state),
                Arc::clone(&stop),
                Arc::clone(&hook),
                Arc::clone(&mode),
            );
            std::thread::Builder::new()
                .name("justplan-connection".to_string())
                .spawn(move || poll_loop(&resolve, &state, &stop, interval, &hook, &mode))
                .expect("the connection thread must start")
        };
        Self {
            mode,
            spawn_dir,
            resolve,
            state,
            hook,
            stop,
            thread: Some(thread),
        }
    }

    /// The deployment mode this client holds right now: the production
    /// resolve re-checks the service manager on every round, so an install
    /// or an uninstall moves it without a restart (design D10).
    pub fn mode(&self) -> Mode {
        Mode::from_code(self.mode.load(Ordering::Acquire))
    }

    /// A snapshot of the current connection state.
    pub fn state(&self) -> ConnectionState {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Attaches the state-change hook. The production path wires it to the
    /// `server:state` event right after [`ServerClient::start`]; a change
    /// missed in that window is covered by the frontend's initial
    /// `server_status` read.
    pub fn set_transition_hook(&self, hook: impl Fn(ConnectionState) + Send + Sync + 'static) {
        *self.hook.lock().unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(hook));
    }

    /// Runs one probe round now and stores the outcome, exactly as the
    /// background thread does; callers use it to force a refresh.
    pub fn refresh(&self) -> ConnectionState {
        let outcome = probe(&self.resolve);
        self.set_state(outcome.clone());
        outcome
    }

    /// Brings a server up and connected. A running server — started by this
    /// or another client — is reused untouched. Only in portable mode, when
    /// nobody answers, the server binary is spawned detached from the client
    /// folder (design D8); the service mode never starts a portable server
    /// and reports why it stays unavailable.
    pub fn ensure_server(&self) -> Result<(), String> {
        if matches!(self.refresh(), ConnectionState::Connected { .. }) {
            return Ok(());
        }
        if self.mode() != Mode::Portable {
            return Err(
                "the service is installed but not running; start it from Windows".to_string(),
            );
        }
        let dir = match &self.spawn_dir {
            Some(dir) => dir.clone(),
            None => mode_dir(self.mode())
                .ok_or_else(|| "the server location could not be resolved".to_string())?,
        };
        crate::server_process::spawn(&dir)?;
        self.wait_until_ready()
    }

    /// Waits for the started server: the config appears on its first start,
    /// then the liveness probe answers. The state is refreshed every round,
    /// so the UI sees the transition as soon as the server is up.
    fn wait_until_ready(&self) -> Result<(), String> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if matches!(self.refresh(), ConnectionState::Connected { .. }) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(
                    "the server did not answer the liveness probe in time".to_string(),
                );
            }
            std::thread::sleep(READY_POLL);
        }
    }

    /// The folder the portable server binary is spawned from: the injected
    /// test folder, or the portable application folder next to the client
    /// executable. The portable upgrade replaces the server binary here
    /// (design D11), so the folder resolves through the same rule the
    /// startup uses.
    pub fn portable_dir(&self) -> Result<PathBuf, String> {
        if let Some(dir) = &self.spawn_dir {
            return Ok(dir.clone());
        }
        mode_dir(Mode::Portable)
            .ok_or_else(|| "the server location could not be resolved".to_string())
    }

    /// Calls one server operation: `POST /api/{operation}` with the token
    /// from the resolved config and a JSON argument object, answering with
    /// the server's DTO body. A failure that means the server is down is
    /// also recorded in the connection state; a domain failure (HTTP 400)
    /// leaves the state alone, because the server is plainly alive.
    pub fn call(
        &self,
        operation: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, CallFailure> {
        let config = match (self.resolve)() {
            Ok(config) => config,
            Err(reason) => {
                self.mark_unavailable(&reason);
                return Err(CallFailure::Unavailable(reason));
            }
        };
        let payload = serde_json::to_vec(&arguments)
            .map_err(|error| CallFailure::Api(error.to_string()))?;
        let path = format!("/api/{operation}");
        match server_http::request(config.port, "POST", &path, Some(&config.token), Some(&payload))
        {
            Ok(answer) if answer.status == 200 => serde_json::from_slice(&answer.body)
                .map_err(|error| CallFailure::Api(error.to_string())),
            Ok(answer) => Err(CallFailure::Api(failure_message(
                answer.status,
                &answer.body,
            ))),
            Err(error) => {
                let reason = error.to_string();
                self.mark_unavailable(&reason);
                Err(CallFailure::Unavailable(reason))
            }
        }
    }

    /// The server config the client resolves right now — port and token.
    /// The status command composes the MCP endpoint from it; the error is
    /// the reason the server is unavailable.
    pub fn config(&self) -> Result<ServerConfig, String> {
        (self.resolve)()
    }

    fn mark_unavailable(&self, reason: &str) {
        self.set_state(unavailable(reason));
    }

    /// Stores `next` unless it repeats the current state, firing the hook on
    /// a real change only.
    fn set_state(&self, next: ConnectionState) {
        let hook = self
            .hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        apply_state(&self.state, &hook, next, false);
    }
}

/// Stores `next` unless it repeats the current state, and fires the hook on
/// a real change only — the probe re-answering every couple of seconds is
/// not a change. `force` fires even on a repeated state: the deployment can
/// move under the client (install, uninstall) while the connection state
/// repeats itself — the uninstall regression had both modes answering the
/// same connection-refused once the service was gone, and a state-only
/// comparison left the frontend frozen on the old mode's banner. The hook
/// runs outside the locks: it emits a Tauri event and must never deadlock
/// against the state it reports.
fn apply_state(
    state: &Mutex<ConnectionState>,
    hook: &Option<TransitionHook>,
    next: ConnectionState,
    force: bool,
) {
    let changed = {
        let mut current = state.lock().unwrap_or_else(|error| error.into_inner());
        if *current == next && !force {
            false
        } else {
            *current = next.clone();
            true
        }
    };
    if changed {
        if let Some(hook) = hook {
            hook(next);
        }
    }
}

impl std::fmt::Display for CallFailure {
    /// The failure message itself: the server's own error text for an API
    /// failure, the connection reason for an unreachable server. Commands
    /// pass these through unchanged, so the string is the message (D4).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallFailure::Unavailable(reason) | CallFailure::Api(reason) => f.write_str(reason),
        }
    }
}

impl Drop for ServerClient {
    fn drop(&mut self) {
        // The server keeps running when the client exits (design D8); only
        // this client's own probing stops.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The background loop: probe, store, sleep, until stopped. The hook is
/// read per round — it is attached right after the client is built, and a
/// probe round never holds it while locking the state. The mode cell is
/// read after every round: the resolve re-checks the deployment there, so
/// a mode move under the client (install, uninstall) fires the event even
/// when the connection state repeats — the event carries the mode the
/// frontend renders.
fn poll_loop(
    resolve: &Resolve,
    state: &Mutex<ConnectionState>,
    stop: &AtomicBool,
    interval: Duration,
    hook: &Arc<Mutex<Option<TransitionHook>>>,
    mode: &AtomicU8,
) {
    let mut last_mode = mode.load(Ordering::Acquire);
    while !stop.load(Ordering::Acquire) {
        let outcome = probe(resolve);
        let current_mode = mode.load(Ordering::Acquire);
        let mode_moved = current_mode != last_mode;
        last_mode = current_mode;
        let hook = hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        apply_state(state, &hook, outcome, mode_moved);
        sleep_until_next(stop, interval);
    }
}

/// One probe round: resolve the config, then ask the liveness endpoint.
fn probe(resolve: &Resolve) -> ConnectionState {
    match (resolve)() {
        Ok(config) => probe_endpoint(&config),
        Err(reason) => unavailable(&reason),
    }
}

fn probe_endpoint(config: &ServerConfig) -> ConnectionState {
    match server_http::request(config.port, "GET", "/api/health", None, None) {
        Ok(answer) if answer.status == 200 => match health_version(&answer.body) {
            Some(version) => ConnectionState::Connected { version },
            None => unavailable("the server did not report a healthy state"),
        },
        Ok(answer) => unavailable(&format!("the server answered {}", answer.status)),
        Err(error) => unavailable(&error.to_string()),
    }
}

/// The liveness body: `{"alive": true, "version": "..."}`. Anything else —
/// a dead flag, a missing version, garbage — is not a healthy server.
fn health_version(body: &[u8]) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    let alive = body
        .get("alive")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let version = body.get("version")?.as_str()?;
    alive.then(|| version.to_string())
}

/// The failure body the server writes: `{"error": message}`. A body without
/// it falls back to the status code.
fn failure_message(status: u16, body: &[u8]) -> String {
    if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(error) = parsed.get("error").and_then(serde_json::Value::as_str) {
            return error.to_string();
        }
    }
    format!("the server answered {status}")
}

fn unavailable(reason: &str) -> ConnectionState {
    ConnectionState::Unavailable {
        reason: reason.to_string(),
    }
}

/// Reads the config from the detected mode's folder. The error string says
/// why the server is unavailable, naming the folder the client looked in.
fn read_mode_config(mode: Mode) -> Result<ServerConfig, String> {
    let Some(dir) = mode_dir(mode) else {
        return Err("the server location could not be resolved".to_string());
    };
    match server_config::read_from(&dir) {
        ConfigRead::Loaded(config) => Ok(config),
        ConfigRead::Missing => Err(format!("no server config in {}", dir.display())),
        ConfigRead::Corrupt(error) => Err(format!(
            "the server config in {} is unreadable: {error}",
            dir.display()
        )),
    }
}

/// The data folder of the mode: the application folder next to the client
/// executable in portable mode, the `%ProgramData%` folder in service mode —
/// both resolved by the shared layout, so client and server agree on where
/// the data lives.
fn mode_dir(mode: Mode) -> Option<PathBuf> {
    let paths = match mode {
        Mode::Portable => server_config::ServerPaths::portable(),
        Mode::Service => server_config::ServerPaths::service(),
    };
    paths.ok().map(|paths| paths.application_dir)
}

/// Sleeps `total` in small steps so a stop request ends the loop promptly.
fn sleep_until_next(stop: &AtomicBool, total: Duration) {
    let started = Instant::now();
    let step = Duration::from_millis(25);
    loop {
        let elapsed = started.elapsed();
        if elapsed >= total || stop.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(step.min(total - elapsed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_test_stub::{Behavior, Stub, response};
    use serde_json::json;
    use std::fs;

    fn resolve_config(port: u16) -> Resolve {
        Arc::new(move || -> Result<ServerConfig, String> {
            Ok(ServerConfig {
                token: "test-token".to_string(),
                database_path: PathBuf::from("planner.db"),
                port,
            })
        })
    }

    /// The mode cell a test client starts with comes from the module:
    /// `mode_cell` is in scope through `use super::*`.

    fn resolve_missing() -> Resolve {
        Arc::new(|| -> Result<ServerConfig, String> {
            Err("no server config in C:\\nowhere".to_string())
        })
    }

    /// Waits until `condition` holds or the deadline passes; returns the last
    /// state either way.
    fn wait_for_state(
        client: &ServerClient,
        condition: impl Fn(&ConnectionState) -> bool,
    ) -> ConnectionState {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = client.state();
        while !condition(&state) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            state = client.state();
        }
        state
    }

    fn is_connected(state: &ConnectionState) -> bool {
        matches!(state, ConnectionState::Connected { .. })
    }

    #[test]
    fn the_background_thread_reports_connected_with_the_server_version() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"alive":true,"version":"0.3.0"}"#,
        )));
        let client = ServerClient::spawn(
            mode_cell(Mode::Portable),
            resolve_config(stub.port()),
            Duration::from_millis(50),
        );

        let state = wait_for_state(&client, is_connected);
        assert_eq!(
            state,
            ConnectionState::Connected {
                version: "0.3.0".to_string()
            }
        );
        drop(client);
        stub.stop();
    }

    #[test]
    fn the_state_follows_the_server_up_and_down() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"alive":true,"version":"0.3.0"}"#,
        )));
        let client = ServerClient::spawn(
            mode_cell(Mode::Portable),
            resolve_config(stub.port()),
            Duration::from_millis(50),
        );

        let state = wait_for_state(&client, is_connected);
        assert!(is_connected(&state), "{state:?}");

        // The server goes quiet: the next probe marks the client down.
        stub.set_behavior(Behavior::Silence);
        let state = wait_for_state(
            &client,
            |state| matches!(state, ConnectionState::Unavailable { .. }),
        );
        match state {
            ConnectionState::Unavailable { reason } => {
                assert!(reason.contains("not reachable") || reason.contains("malformed"), "{reason}");
            }
            other => panic!("expected unavailable, got {other:?}"),
        }

        // The server comes back: the client recovers on its own.
        stub.set_behavior(Behavior::Respond(response(
            200,
            r#"{"alive":true,"version":"0.3.1"}"#,
        )));
        let state = wait_for_state(&client, is_connected);
        assert_eq!(
            state,
            ConnectionState::Connected {
                version: "0.3.1".to_string()
            }
        );
        drop(client);
        stub.stop();
    }

    #[test]
    fn an_unavailable_server_is_a_state_and_never_a_crash() {
        // No config at all: the reason names the failure.
        let client =
            ServerClient::spawn(mode_cell(Mode::Portable), resolve_missing(), Duration::from_millis(50));
        match client.refresh() {
            ConnectionState::Unavailable { reason } => assert!(reason.contains("no server config"), "{reason}"),
            other => panic!("expected unavailable, got {other:?}"),
        }
        drop(client);

        // A dead port: unreachable, still a state. The exact error text
        // depends on how the OS answers a dead loopback port (an immediate
        // refusal or a timed-out connect); both are unavailable.
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let client =
            ServerClient::spawn(mode_cell(Mode::Portable), resolve_config(port), Duration::from_millis(50));
        match client.refresh() {
            ConnectionState::Unavailable { reason } => assert!(
                reason.contains("not reachable") || reason.contains("did not answer"),
                "{reason}"
            ),
            other => panic!("expected unavailable, got {other:?}"),
        }
        drop(client);

        // A server that answers garbage: malformed, still a state.
        let stub = Stub::start(Behavior::Respond("NOT-HTTP\r\n\r\n".to_string()));
        let client =
            ServerClient::spawn(mode_cell(Mode::Portable), resolve_config(stub.port()), Duration::from_millis(50));
        match client.refresh() {
            ConnectionState::Unavailable { reason } => assert!(reason.contains("malformed"), "{reason}"),
            other => panic!("expected unavailable, got {other:?}"),
        }
        drop(client);
        stub.stop();

        // A server that is up but not healthy: refused by the probe.
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"alive":false,"version":"0.3.0"}"#,
        )));
        let client =
            ServerClient::spawn(mode_cell(Mode::Portable), resolve_config(stub.port()), Duration::from_millis(50));
        match client.refresh() {
            ConnectionState::Unavailable { reason } => {
                assert!(reason.contains("did not report a healthy state"), "{reason}")
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
        drop(client);
        stub.stop();
    }

    #[test]
    fn call_carries_the_token_and_returns_the_server_dto() {
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"id":1,"name":"Garden","label":"GA"}"#,
        )));
        let client = ServerClient::spawn(
            mode_cell(Mode::Portable),
            resolve_config(stub.port()),
            Duration::from_millis(50),
        );

        let result = client.call("project_add", json!({ "name": "Garden" }));
        assert_eq!(
            result.unwrap(),
            json!({ "id": 1, "name": "Garden", "label": "GA" })
        );

        // The background poller probes the same stub; only the call itself
        // is the POST under test.
        let requests = stub.requests();
        let posts: Vec<&String> = requests
            .iter()
            .filter(|request| request.starts_with("POST"))
            .collect();
        assert_eq!(posts.len(), 1);
        let request = posts[0];
        assert!(request.starts_with("POST /api/project_add HTTP/1.1"), "{request}");
        assert!(request.contains("Authorization: Bearer test-token"), "{request}");
        assert!(request.ends_with(r#"{"name":"Garden"}"#), "{request}");
        drop(client);
        stub.stop();
    }

    #[test]
    fn a_domain_failure_keeps_the_servers_own_message() {
        let stub = Stub::start(Behavior::Respond(response(
            400,
            r#"{"error":"task title must not be empty"}"#,
        )));
        let client = ServerClient::spawn(
            mode_cell(Mode::Portable),
            resolve_config(stub.port()),
            Duration::from_millis(50),
        );

        let failure = client.call("task_add", json!({})).unwrap_err();
        assert_eq!(
            failure,
            CallFailure::Api("task title must not be empty".to_string())
        );
        // The server answered, so this is a domain failure, not a lost
        // connection: the state must not pretend otherwise.
        assert!(
            !is_connected(&client.state()),
            "a failing server must not show as connected"
        );
        drop(client);
        stub.stop();
    }

    #[test]
    fn a_call_against_a_dead_server_is_unavailable_and_marks_the_state() {
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let client = ServerClient::spawn(mode_cell(Mode::Portable), resolve_config(port), Duration::from_millis(50));

        let failure = client.call("project_list", json!({})).unwrap_err();
        assert!(matches!(failure, CallFailure::Unavailable(_)), "{failure:?}");
        assert!(matches!(client.state(), ConnectionState::Unavailable { .. }));

        // Without a config the call fails the same way, before any socket.
        let client = ServerClient::spawn(mode_cell(Mode::Portable), resolve_missing(), Duration::from_millis(50));
        let failure = client.call("project_list", json!({})).unwrap_err();
        match failure {
            CallFailure::Unavailable(reason) => assert!(reason.contains("no server config"), "{reason}"),
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    #[test]
    fn the_transition_hook_fires_once_per_change() {
        // The hook is the `server:state` event's source: it must fire on a
        // real change and never on a repeated state. The background thread
        // gets an hour-long interval, so its single startup probe cannot
        // race the assertions — every transition under test is driven by an
        // explicit `refresh`.
        let stub = Stub::start(Behavior::Respond(response(
            200,
            r#"{"alive":true,"version":"0.3.0"}"#,
        )));
        let reachable = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&reachable);
        let port = stub.port();
        let resolve: Resolve = Arc::new(move || {
            if flag.load(Ordering::Acquire) {
                Ok(ServerConfig {
                    token: "test-token".to_string(),
                    database_path: PathBuf::from("planner.db"),
                    port,
                })
            } else {
                Err("no server config".to_string())
            }
        });
        let client = ServerClient::spawn(mode_cell(Mode::Portable), resolve, Duration::from_secs(3600));
        let seen: Arc<Mutex<Vec<ConnectionState>>> = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&seen);
        client.set_transition_hook(move |state| {
            collector
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(state)
        });

        // The server appears: the next round connects and the hook fires.
        reachable.store(true, Ordering::Release);
        assert!(matches!(client.refresh(), ConnectionState::Connected { .. }));
        // The round repeats the same state: nothing fires.
        client.refresh();
        // The server disappears: the hook fires again.
        reachable.store(false, Ordering::Release);
        assert!(matches!(client.refresh(), ConnectionState::Unavailable { .. }));

        let seen = seen.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(matches!(seen[0], ConnectionState::Connected { .. }));
        assert!(matches!(seen[1], ConnectionState::Unavailable { .. }));
        drop(client);
        stub.stop();
    }

    /// Waits until the hook fired `target` times or the deadline passes;
    /// returns the count either way.
    fn wait_for_hook_count(seen: &Mutex<Vec<ConnectionState>>, target: usize) -> usize {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = seen
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len();
            if count >= target || Instant::now() >= deadline {
                return count;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_mode_move_under_the_client_fires_the_event_even_when_the_state_repeats() {
        // The stale-banner regression (6.3): the uninstall takes the
        // service down while the client watches; the mode moves to
        // portable, and the probe keeps answering the same connection-
        // refused the service mode already gave. A state-only comparison
        // never fires the event, and the frontend stays frozen on the old
        // mode's banner and settings buttons — the mode move itself must
        // fire it.
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let mode = mode_cell(Mode::Service);
        let client = ServerClient::spawn(
            Arc::clone(&mode),
            resolve_config(port),
            Duration::from_millis(50),
        );
        let seen: Arc<Mutex<Vec<ConnectionState>>> = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::clone(&seen);
        client.set_transition_hook(move |state| {
            collector
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(state);
        });

        // The first round replaces the startup state and fires once; the
        // repeating probe stays silent.
        let first = wait_for_hook_count(&seen, 1);
        assert_eq!(first, 1, "the first unavailable must fire");

        // The deployment moves under the client while the probe repeats
        // itself: the next round must fire despite the equal state.
        mode.store(Mode::Portable.code(), Ordering::Release);
        let second = wait_for_hook_count(&seen, 2);
        assert_eq!(second, 2, "the mode move must fire even on a repeated state");

        drop(client);
    }

    #[test]
    fn dropping_the_client_stops_the_background_thread() {
        let stub = Stub::start(Behavior::default());
        let client = ServerClient::spawn(
            mode_cell(Mode::Portable),
            resolve_config(stub.port()),
            Duration::from_millis(50),
        );
        wait_for_state(&client, is_connected);
        drop(client);
        // Any probe already in flight finishes; then the stub must stay
        // untouched — a live thread would probe every 50 ms.
        std::thread::sleep(Duration::from_millis(100));
        let before = stub.requests().len();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(stub.requests().len(), before, "the probe thread outlived the client");
        stub.stop();
    }

    /// The workspace server binary and the fixture folder helpers live in the
    /// shared test harness, so the command tests and this integration test
    /// start the real binary the same way.
    use crate::server_test_harness::{client_folder, resolver_for};

    #[test]
    fn the_first_client_starts_the_server_and_the_second_reuses_it() {
        let dir = client_folder("portable-startup");
        let resolve = resolver_for(dir.clone());

        // The first client finds nobody answering and starts the server from
        // its folder.
        let first = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            Arc::clone(&resolve),
            Duration::from_millis(200),
            Some(dir.clone()),
        );
        assert!(matches!(first.state(), ConnectionState::Unavailable { .. }));
        first
            .ensure_server()
            .expect("the first client must start the server");
        assert!(
            matches!(first.state(), ConnectionState::Connected { .. }),
            "{:?}",
            first.state()
        );

        // The second client probes, finds the running server and reuses it —
        // no second process: the log names exactly one start and no
        // "already running" exit.
        let second = ServerClient::spawn_in(
            mode_cell(Mode::Portable),
            Arc::clone(&resolve),
            Duration::from_millis(200),
            Some(dir.clone()),
        );
        second
            .ensure_server()
            .expect("the second client must connect");
        assert!(matches!(second.state(), ConnectionState::Connected { .. }));
        let log = fs::read_to_string(dir.join("planner.log")).unwrap();
        assert_eq!(log.matches("server started").count(), 1, "{log}");
        assert!(
            !log.contains("another server is already running"),
            "{log}"
        );

        // Closing both clients leaves the server running (design D8).
        drop(first);
        drop(second);
        std::thread::sleep(Duration::from_millis(300));
        let config = match server_config::read_from(&dir) {
            ConfigRead::Loaded(config) => config,
            other => panic!("the server config disappeared: {other:?}"),
        };
        let answer = server_http::request(config.port, "GET", "/api/health", None, None).unwrap();
        assert_eq!(answer.status, 200);

        // Stop it the only clean way: the authenticated shutdown.
        let answer = server_http::request(
            config.port,
            "POST",
            "/api/shutdown",
            Some(&config.token),
            Some(b"{}"),
        )
        .unwrap();
        assert_eq!(answer.status, 200);
    }

    #[test]
    fn the_service_mode_never_starts_a_portable_server() {
        let client =
            ServerClient::spawn(mode_cell(Mode::Service), resolve_missing(), Duration::from_millis(50));
        let error = client.ensure_server().unwrap_err();
        assert!(error.contains("service"), "{error}");
        assert!(matches!(client.state(), ConnectionState::Unavailable { .. }));
    }
}
