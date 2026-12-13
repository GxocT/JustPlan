//! The service one-shot modes the server binary answers to:
//! `--install-service` moves the deployment from portable to service
//! (design D10), `--uninstall-service` reverses it, `--start-service`
//! starts an installed, stopped service (design D7's stopped-service
//! action — the service's security descriptor reserves the start right for
//! elevated callers), `--update-service` replaces the registered binary
//! (design D11). All run elevated, all answer a `String` reason ready for
//! the console, and none deletes anything it was not told to.
//!
//! The install order is the safety: the running portable server stops first
//! — the database must not be copied mid-write — then the binary travels to
//! the protected Program Files path and the service registers under its
//! Virtual Service account, because that account only resolves once the SCM
//! knows it. Only then the data directory is created with its locked-down
//! ACLs and the data is copied, the portable originals kept as the backup,
//! and the service starts last, finding its database already in place.
//!
//! The uninstall order mirrors it: the service stops and drains — its
//! checkpoint is what makes the database safe to move — then the data
//! returns to the application folder on the client's request, and only then
//! the registration comes down, so a failure anywhere leaves the pieces in
//! place for a retry.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use justplan_core::db;
use justplan_core::server_config::{
    self, ConfigRead, ServerConfig, ServerFileConfig, ServerPaths,
    INSTALL_ARG, RETURN_DATA_ARG, SERVICE_NAME, START_ARG, UNINSTALL_ARG, UPDATE_ARG,
    CONFIG_FILE_NAME, DATA_DIR_NAME,
};

use crate::instance;

/// The starting size of the SID buffer the account lookup writes into. A SID
/// is bounded — the documented maximum is 68 bytes — so this resolves every
/// account in one call; the lookup grows the buffer if a SID ever outgrew it.
const SID_BUFFER: u32 = 256;

/// The size of the domain buffer the account lookup writes into. Domain names
/// are short; the buffer exists because the call faults on a null one, not
/// because the domain is read.
const DOMAIN_BUFFER: usize = 256;

/// The one-shot mode the arguments name, if any. The decision reads the
/// argument list alone, so it is testable without running any mode.
fn mode_of(args: &[String]) -> Option<OneShot> {
    if args.iter().any(|arg| arg == INSTALL_ARG) {
        return Some(OneShot::Install);
    }
    if args.iter().any(|arg| arg == UNINSTALL_ARG) {
        return Some(OneShot::Uninstall);
    }
    if args.iter().any(|arg| arg == UPDATE_ARG) {
        return Some(OneShot::Update);
    }
    if args.iter().any(|arg| arg == START_ARG) {
        return Some(OneShot::StartService);
    }
    None
}

/// Which one-shot the arguments ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OneShot {
    Install,
    Uninstall,
    Update,
    StartService,
}

/// The one-shot modes the binary answers to on its command line. `None`
/// means no mode argument was given and the regular start decides; a handled
/// mode answers `Some` with its result — success or failure — and the caller
/// exits on either outcome. The result rides inside `Some` on purpose: a
/// successful one-shot once answered the same `None` as "no mode given", and
/// the elevated process fell through to the portable loop — a stray server
/// fighting the freshly installed service for the port. The argument strings
/// are the client's contract, held in the shared layout module.
pub fn dispatch(args: impl Iterator<Item = String>) -> Option<Result<(), String>> {
    let args: Vec<String> = args.collect();
    match mode_of(&args) {
        Some(OneShot::Install) => Some(logged("install", run())),
        Some(OneShot::Uninstall) => Some(logged(
            "uninstall",
            uninstall(args.iter().any(|arg| arg == RETURN_DATA_ARG)),
        )),
        Some(OneShot::Update) => Some(logged("update", update())),
        Some(OneShot::StartService) => Some(logged("start", start_service())),
        None => None,
    }
}

/// Records the run's outcome in the shared one-shot log and hands the result
/// back untouched. The console closes with the process, so the log is the
/// only place a failure survives — the client reads it to report what the
/// elevated run answered. Recording is best-effort: a log that cannot be
/// written never changes the answer it describes.
fn logged(mode: &str, result: Result<(), String>) -> Result<(), String> {
    justplan_core::oneshot_log::append(mode, &result);
    result
}

/// Runs the installer. `Ok(())` means the service is registered, started and
/// serving; the error is the reason, ready for the console.
pub fn run() -> Result<(), String> {
    // The portable source: the config carries the token, the port and the
    // database path the stop and the copy need.
    let portable = ServerPaths::portable()?;
    let config = match server_config::read_from(&portable.application_dir) {
        ConfigRead::Loaded(config) => config,
        ConfigRead::Missing => {
            return Err(
                "no portable server config found — start the portable server once first"
                    .to_string(),
            );
        }
        ConfigRead::Corrupt(error) => {
            return Err(format!("the portable server config is unreadable: {error}"));
        }
    };

    // The service registration is the mode; a second one never stacks on
    // top of the first.
    if service_installed() {
        return Err(format!(
            "the {SERVICE_NAME} service is already installed; uninstall it first"
        ));
    }

    // Every guard runs before anything is stopped: a refused install must
    // leave the running portable server alone. The leftover directory is
    // adopted, not refused: uninstall deletes nothing implicitly, so a
    // reinstall meets the previous database — it moves aside under a
    // second-precision timestamp (task 6.6), and the only refusal left is
    // a name collision, which fails here rather than overwriting.
    let service_paths = ServerPaths::service()?;
    let data_dir = service_paths.application_dir.clone();
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    archive_leftover_database(&data_dir, seconds)?;

    // The portable server stops through its authenticated shutdown, which
    // drains and checkpoints before the database leaves (design D11).
    stop_portable_server(&config)?;

    // The binary travels first: the registration points at its protected
    // home.
    let binary = copy_binary()?;

    // The registration precedes the data directory: the service's Virtual
    // Service account only resolves once the SCM knows the service, and the
    // directory's ACL needs that SID. The start waits for the data.
    let registration = register(&binary)?;

    let service_sid = account_sid(&format!("NT SERVICE\\{SERVICE_NAME}"))?;
    let user_sid = current_user_sid()?;
    create_data_dir(&data_dir, &service_sid, &user_sid)?;

    // The data copy: the portable files stay where they are — the backup.
    let target_db = copy_database(&config.database_path, &data_dir)?;
    write_service_config(&config, &data_dir, &target_db)?;

    // The config file is the one file the local user may read: the client
    // and the agents need the token from it, the database stays out of
    // reach. The DACL is written whole — the service keeps its access, the
    // user gains read on top.
    let config_path = data_dir.join(CONFIG_FILE_NAME);
    set_dacl(
        &config_path,
        &format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{service_sid})(A;;0x120089;;;{user_sid})"
        ),
        true,
    )?;

    db::log_message(
        &data_dir,
        "service installed: the portable data was copied, the portable copies kept as backup",
    );

    start(registration)
}

/// Stops the running portable server and waits for the port to free. A
/// server that is not running needs no stop; one that answers but refuses
/// the shutdown aborts the install — copying its database would race the
/// writer.
fn stop_portable_server(config: &ServerConfig) -> Result<(), String> {
    if !instance::is_running(config.port) {
        return Ok(());
    }
    shutdown_request(config.port, &config.token)?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while instance::is_running(config.port) {
        if Instant::now() >= deadline {
            return Err(format!(
                "the portable server on port {} did not stop in time",
                config.port
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// The hand-rolled shutdown POST: the installer carries no HTTP client, and
/// this is the one request it needs (design D2's loopback shape).
fn shutdown_request(port: u16, token: &str) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let body = "{}";
    let raw = format!(
        "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Authorization: Bearer {token}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .map_err(|error| format!("the portable server stopped answering: {error}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|error| format!("the shutdown connection failed: {error}"))?;
    stream
        .write_all(raw.as_bytes())
        .map_err(|error| format!("the shutdown request failed to send: {error}"))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|error| format!("the shutdown response could not be read: {error}"))?;
    let status = response.lines().next().unwrap_or_default().to_string();
    if status.contains("200") {
        Ok(())
    } else {
        Err(format!(
            "the portable server refused the shutdown: {status}"
        ))
    }
}

/// Whether the service is registered — the shared existence check the
/// client's mode detection runs.
fn service_installed() -> bool {
    #[cfg(windows)]
    {
        justplan_scm::service_exists(SERVICE_NAME)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Moves a leftover database aside under a second-precision timestamp, with
/// its write-ahead-log and shared-memory files. Uninstall deletes nothing
/// implicitly, so a reinstall meets the previous database: it stays on disk
/// under its own name instead of blocking the install or being overwritten
/// (task 6.6). A name that already exists fails the install rather than
/// inventing a second one — two installs inside the same second is the only
/// collision, and the error is the answer.
fn archive_leftover_database(data_dir: &Path, seconds: u64) -> Result<(), String> {
    let data_sub = data_dir.join(DATA_DIR_NAME);
    let db = data_sub.join(db::DB_FILE_NAME);
    if !db.exists() {
        return Ok(());
    }
    let archived = data_sub.join(format!("{}.{}", db::DB_FILE_NAME, seconds));
    if archived.exists() {
        return Err(format!(
            "the archive name {} already exists — remove it before installing",
            archived.display()
        ));
    }
    std::fs::rename(&db, &archived)
        .map_err(|error| format!("the leftover database could not be moved aside: {error}"))?;
    for side in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{side}", db.display()));
        if from.is_file() {
            let to = PathBuf::from(format!("{}{side}", archived.display()));
            std::fs::rename(&from, &to).map_err(|error| {
                format!("the leftover database log could not be moved aside: {error}")
            })?;
        }
    }
    Ok(())
}

/// Creates the data directory and locks it down: the service account gets
/// full control that inherits into every file and subdirectory it writes,
/// the local user gets traverse only — enough to reach the config file by
/// its full path, nothing to list or read here — and inheritance from the
/// parent stops, so the database and the log stay out of the user's reach
/// (task 6.2).
fn create_data_dir(data_dir: &Path, service_sid: &str, user_sid: &str) -> Result<(), String> {
    // A leftover directory is adopted as it stands: the archive step moved
    // the old database aside, and the descriptor below is written whole
    // either way, so the access rules never depend on the folder's age.
    if data_dir.exists() {
        if !data_dir.is_dir() {
            return Err(format!("{} exists but is not a directory", data_dir.display()));
        }
    } else {
        std::fs::create_dir(data_dir)
            .map_err(|error| format!("could not create {}: {error}", data_dir.display()))?;
    }

    // The traverse right (0x20) lets the user's path walk reach a file by
    // its full name without granting list or read on anything here; the
    // config file carries the user's read right itself. The service's full
    // control inherits down, so the database the service creates lands with
    // the rights it needs. SDDL joins the inheritance flags into the single
    // token OICI: dangling (OI)(CI) groups, or a semicolon between the two
    // flags, are parse errors that fail the whole descriptor.
    let sddl = format!(
        "D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)(A;OICI;GA;;;{service_sid})\
         (A;;0x120020;;;{user_sid})"
    );
    set_dacl(data_dir, &sddl, true)
}

/// Writes the service config: the portable values with the database path
/// repointed at the copied file. The token and the port carry over
/// unchanged, so the client and the agents keep working (design D5).
fn write_service_config(
    config: &ServerConfig,
    data_dir: &Path,
    target_db: &Path,
) -> Result<(), String> {
    let file = ServerFileConfig {
        token: Some(config.token.clone()),
        database_path: Some(target_db.to_string_lossy().into_owned()),
        port: Some(config.port),
    };
    let contents = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("the service config could not be written: {error}"))?;
    let path = data_dir.join(CONFIG_FILE_NAME);
    std::fs::write(&path, contents)
        .map_err(|error| format!("{} could not be written: {error}", path.display()))?;
    Ok(())
}

/// Copies the database — and its write-ahead log and shared-memory file when
/// they exist — into the service data folder under the canonical name. The
/// portable file stays: it is the backup (task 6.2).
fn copy_database(source: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let target_dir = data_dir.join(DATA_DIR_NAME);
    std::fs::create_dir_all(&target_dir)
        .map_err(|error| format!("could not create {}: {error}", target_dir.display()))?;

    if !source.is_file() {
        return Err(format!(
            "the portable database {} is missing",
            source.display()
        ));
    }
    let target = target_dir.join(db::DB_FILE_NAME);
    std::fs::copy(source, &target)
        .map_err(|error| format!("the database could not be copied: {error}"))?;

    // The shutdown checkpoint folds the log, but a copy never trusts one
    // state: the side files travel along when they exist.
    for side in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{side}", source.display()));
        if from.is_file() {
            let to = PathBuf::from(format!("{}{side}", target.display()));
            std::fs::copy(&from, &to)
                .map_err(|error| format!("{} could not be copied: {error}", from.display()))?;
        }
    }
    Ok(target)
}

/// Copies the running binary to the protected Program Files folder the
/// service registers against; the source stays where it is.
fn copy_binary() -> Result<PathBuf, String> {
    let program_files = std::env::var_os("ProgramFiles")
        .ok_or_else(|| "the ProgramFiles folder is not set".to_string())?;
    let target_dir = PathBuf::from(program_files).join(SERVICE_NAME);
    std::fs::create_dir_all(&target_dir)
        .map_err(|error| format!("could not create {}: {error}", target_dir.display()))?;

    let source = std::env::current_exe()
        .map_err(|error| format!("could not locate the server executable: {error}"))?;
    let name = source
        .file_name()
        .ok_or_else(|| "the server executable has no name".to_string())?;
    let target = target_dir.join(name);
    std::fs::copy(&source, &target)
        .map_err(|error| format!("the binary could not be copied: {error}"))?;
    Ok(target)
}

/// The service handle the final start consumes; a unit on platforms without
/// the SCM.
#[cfg(windows)]
struct Registration(*mut std::ffi::c_void);
#[cfg(not(windows))]
struct Registration;

/// Registers the service under its Virtual Service account with automatic
/// start and crash recovery. The handle comes back for [`start`], which runs
/// only once the data directory stands ready.
fn register(binary: &Path) -> Result<Registration, String> {
    #[cfg(windows)]
    {
        use std::ptr;

        use justplan_scm::{
            wide, ChangeServiceConfig2W, CloseServiceHandle, CreateServiceW, OpenSCManagerW,
            SC_ACTION, SC_ACTION_RESTART, SC_MANAGER_CREATE_SERVICE, SERVICE_AUTO_START,
            SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_ERROR_NORMAL,
            SERVICE_FAILURE_ACTIONS, SERVICE_QUERY_STATUS, SERVICE_START,
            SERVICE_WIN32_OWN_PROCESS,
        };

        let manager =
            unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CREATE_SERVICE) };
        if manager.is_null() {
            return Err(
                "the service control manager could not be opened for registration".to_string()
            );
        }

        let name = wide(SERVICE_NAME);
        let display = wide(SERVICE_NAME);
        let binary_path = wide(&binary.display().to_string());
        let start_name = wide(&format!("NT SERVICE\\{SERVICE_NAME}"));
        let service = unsafe {
            CreateServiceW(
                manager,
                name.as_ptr(),
                display.as_ptr(),
                // The query bit belongs in the create mask too: the handle
                // comes back for the start, whose wait polls the service
                // status, and QueryServiceStatus checks the right against
                // the handle's mask — without it the install's final wait
                // was denied even though the registration and the start
                // both succeeded.
                SERVICE_START | SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                binary_path.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                start_name.as_ptr(),
                ptr::null(),
            )
        };
        if service.is_null() {
            unsafe { CloseServiceHandle(manager) };
            let error = std::io::Error::last_os_error();
            return Err(format!("the service could not be registered: {error}"));
        }

        // Crash recovery: three restarts inside a day, staggered. The record
        // is hardening, not the install, yet a refusal stops the install —
        // a service without its recovery record is not the service this
        // mode promises.
        let actions = [
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 5_000,
            },
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 10_000 },
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 30_000 },
        ];
        let recovery = SERVICE_FAILURE_ACTIONS {
            dw_flag: 0,
            dw_reset_period: 86_400,
            lp_reboot_msg: ptr::null_mut(),
            lp_command: ptr::null_mut(),
            c_actions: actions.len() as u32,
            lpsa: actions.as_ptr(),
        };
        let configured = unsafe {
            ChangeServiceConfig2W(
                service,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                std::ptr::addr_of!(recovery).cast::<std::ffi::c_void>(),
            )
        };
        // The reason is read before the handles close: closing them must
        // never stand between the failure and its cause. The service handle
        // stays open for the start — only the manager's closes here.
        let config_error = if configured == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        unsafe { CloseServiceHandle(manager) };
        if let Some(error) = config_error {
            unsafe { CloseServiceHandle(service) };
            return Err(format!(
                "the service is registered but the crash recovery was refused: {error} — \
                 remove it with sc.exe delete {SERVICE_NAME}"
            ));
        }
        Ok(Registration(service))
    }
    #[cfg(not(windows))]
    {
        let _ = binary;
        Err("the service registration is not available on this platform".to_string())
    }
}

/// Starts the registered service and waits for the running report. The data
/// directory and its ACLs stand by the time this runs, so the service's
/// first start finds its database already in place. `StartServiceW` answers
/// once the start is under way, not once the service serves — the wait for
/// the running report keeps the install honest: a service that dies in
/// startup fails here instead of leaving a stopped registration behind.
fn start(registration: Registration) -> Result<(), String> {
    #[cfg(windows)]
    {
        use justplan_scm::{
            CloseServiceHandle, QueryServiceStatus, StartServiceW, SERVICE_RUNNING,
            SERVICE_STATUS, SERVICE_STOPPED, ERROR_SERVICE_ALREADY_RUNNING,
        };

        let Registration(service) = registration;
        let started = unsafe { StartServiceW(service, 0, std::ptr::null()) };
        if started == 0 {
            let error = std::io::Error::last_os_error();
            unsafe { CloseServiceHandle(service) };
            // The service already runs: the state the start wanted is in
            // place, so the start counts as done. Reachable only from the
            // start one-shot — install guards against an existing
            // registration, and update stops the service before this.
            if error.raw_os_error() == Some(ERROR_SERVICE_ALREADY_RUNNING) {
                return Ok(());
            }
            return Err(format!(
                "the service is registered but did not start: {error} — \
                 remove it with sc.exe delete {SERVICE_NAME}"
            ));
        }

        let mut status = SERVICE_STATUS {
            dw_service_type: 0,
            dw_current_state: 0,
            dw_controls_accepted: 0,
            dw_win32_exit_code: 0,
            dw_service_specific_exit_code: 0,
            dw_check_point: 0,
            dw_wait_hint: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let queried = unsafe { QueryServiceStatus(service, &mut status) };
            if queried == 0 {
                let error = std::io::Error::last_os_error();
                unsafe { CloseServiceHandle(service) };
                return Err(format!("the service status could not be read: {error}"));
            }
            if status.dw_current_state == SERVICE_RUNNING {
                unsafe { CloseServiceHandle(service) };
                return Ok(());
            }
            if status.dw_current_state == SERVICE_STOPPED {
                let code = status.dw_win32_exit_code;
                unsafe { CloseServiceHandle(service) };
                return Err(format!(
                    "the service stopped during startup (exit code {code}) — \
                     remove it with sc.exe delete {SERVICE_NAME}"
                ));
            }
            if Instant::now() >= deadline {
                unsafe { CloseServiceHandle(service) };
                return Err("the service did not reach the running state in time".to_string());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = registration;
        Err("the service start is not available on this platform".to_string())
    }
}

/// Runs the uninstaller. The service stops and drains, the data returns if
/// the choice says so, and the registration comes down last — a failure
/// anywhere leaves the pieces in place for a retry. `Ok(())` means the
/// service is gone and the data stands where the choice put it.
pub fn uninstall(return_data: bool) -> Result<(), String> {
    if !service_installed() {
        return Err(format!("the {SERVICE_NAME} service is not installed"));
    }

    let registration = open_service(ServiceAccess::Uninstall)?;
    stop_service(&registration)?;

    if return_data {
        return_database()?;
    }

    remove_service(registration)
}

/// Runs the update (design D11): the service stops, the running binary —
/// this process, the new build's — replaces the registered one, and the
/// service starts again. The data never moves: it lives in ProgramData and
/// both builds read the same files.
pub fn update() -> Result<(), String> {
    if !service_installed() {
        return Err(format!("the {SERVICE_NAME} service is not installed"));
    }

    let registration = open_service(ServiceAccess::Update)?;
    stop_service(&registration)?;
    replace_registered_binary()?;
    start(registration)
}

/// Starts the installed, stopped service — the client's stopped-service
/// action (design D7). The service's security descriptor reserves the start
/// right for elevated callers — the default descriptor grants it to nobody
/// below the administrator token, and a plain user-session process matches
/// no ACE — so the action rides the same elevated one-shot as install,
/// uninstall and update. `Ok(())` means the service reports running; the
/// client's probe picks the state up from there.
pub fn start_service() -> Result<(), String> {
    if !service_installed() {
        return Err(format!("the {SERVICE_NAME} service is not installed"));
    }
    let registration = open_service(ServiceAccess::Start)?;
    start(registration)
}

/// The registered binary's path: the install convention the registration
/// was built against — the Program Files folder under the service name,
/// the binary under its own file name.
fn registered_binary() -> Result<PathBuf, String> {
    let program_files = std::env::var_os("ProgramFiles")
        .ok_or_else(|| "the ProgramFiles folder is not set".to_string())?;
    let source = std::env::current_exe()
        .map_err(|error| format!("could not locate the update executable: {error}"))?;
    let name = source
        .file_name()
        .ok_or_else(|| "the update executable has no name".to_string())?;
    Ok(PathBuf::from(program_files)
        .join(SERVICE_NAME)
        .join(name))
}

/// Replaces the registered binary with the running one. The service is
/// stopped by the time this runs, so the Program Files copy is unlocked.
fn replace_registered_binary() -> Result<(), String> {
    let source = std::env::current_exe()
        .map_err(|error| format!("could not locate the update executable: {error}"))?;
    let target = registered_binary()?;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    }
    std::fs::copy(&source, &target)
        .map_err(|error| format!("the registered binary could not be replaced: {error}"))?;
    Ok(())
}

/// What the caller needs the service handle for; the access mask maps the
/// need onto the SCM rights.
enum ServiceAccess {
    Uninstall,
    Update,
    Start,
}

/// Opens the service with the rights the mode needs — one handle for the
/// whole sequence.
fn open_service(access: ServiceAccess) -> Result<Registration, String> {
    #[cfg(windows)]
    {
        use std::ptr;

        use justplan_scm::{
            wide, CloseServiceHandle, OpenSCManagerW, OpenServiceW, DELETE, SC_MANAGER_CONNECT,
            SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STOP,
        };

        // Every mode queries the service status while it works: the stop
        // waits for the stopped report, the start for the running one — and
        // QueryServiceStatus checks the right against the handle's mask, so
        // a handle opened without SERVICE_QUERY_STATUS is denied the query
        // even though the stop or start itself succeeded. That denial
        // aborted the uninstall the moment the service was actually running;
        // an already-stopped service takes the not-active shortcut and never
        // queries, which is how the gap stayed hidden.
        let mask = match access {
            ServiceAccess::Uninstall => DELETE | SERVICE_STOP | SERVICE_QUERY_STATUS,
            ServiceAccess::Update => SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS,
            ServiceAccess::Start => SERVICE_START | SERVICE_QUERY_STATUS,
        };
        let name = wide(SERVICE_NAME);
        unsafe {
            let manager = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return Err("the service control manager could not be opened".to_string());
            }
            let handle = OpenServiceW(manager, name.as_ptr(), mask);
            CloseServiceHandle(manager);
            if handle.is_null() {
                let error = std::io::Error::last_os_error();
                return Err(format!(
                    "the {SERVICE_NAME} service could not be opened: {error}"
                ));
            }
            Ok(Registration(handle))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = access;
        Err("the service access is not available on this platform".to_string())
    }
}

/// Stops the service and waits for the stopped state. A service that is
/// already stopped needs no control; the wait is bounded because the SCM
/// does not kill a draining server for us.
fn stop_service(registration: &Registration) -> Result<(), String> {
    #[cfg(windows)]
    {
        use justplan_scm::{
            ControlService, QueryServiceStatus, ERROR_SERVICE_NOT_ACTIVE, SERVICE_CONTROL_STOP,
            SERVICE_STATUS, SERVICE_STOPPED,
        };

        let Registration(handle) = *registration;
        let mut status = SERVICE_STATUS {
            dw_service_type: 0,
            dw_current_state: 0,
            dw_controls_accepted: 0,
            dw_win32_exit_code: 0,
            dw_service_specific_exit_code: 0,
            dw_check_point: 0,
            dw_wait_hint: 0,
        };
        let sent = unsafe { ControlService(handle, SERVICE_CONTROL_STOP, &mut status) };
        if sent == 0 {
            let error = std::io::Error::last_os_error();
            // A stop at an already-stopped service is the state the wait
            // would have found anyway.
            if error.raw_os_error() == Some(ERROR_SERVICE_NOT_ACTIVE) {
                return Ok(());
            }
            return Err(format!("the service could not be stopped: {error}"));
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let queried = unsafe { QueryServiceStatus(handle, &mut status) };
            if queried == 0 {
                let error = std::io::Error::last_os_error();
                return Err(format!("the service status could not be read: {error}"));
            }
            if status.dw_current_state == SERVICE_STOPPED {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("the service did not stop in time".to_string());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = registration;
        Err("the service stop is not available on this platform".to_string())
    }
}

/// Removes the service registration. The service is stopped by the time
/// this runs; the SCM refuses to delete a running one.
fn remove_service(registration: Registration) -> Result<(), String> {
    #[cfg(windows)]
    {
        use justplan_scm::{CloseServiceHandle, DeleteService};

        let Registration(handle) = registration;
        let removed = unsafe { DeleteService(handle) };
        unsafe { CloseServiceHandle(handle) };
        if removed == 0 {
            let error = std::io::Error::last_os_error();
            return Err(format!("the service could not be removed: {error}"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = registration;
        Err("the service removal is not available on this platform".to_string())
    }
}

/// Copies the service database back into the application folder — the
/// folder the client launched this binary from, and the layout the
/// portable config from the install still points at, so the client
/// reconnects without a rewrite.
fn return_database() -> Result<(), String> {
    let service_paths = ServerPaths::service()?;
    // The service config is the authority on where its database lives; the
    // canonical path stands in for a deployment whose config went missing.
    let source = match server_config::read_from(&service_paths.application_dir) {
        ConfigRead::Loaded(config) => config.database_path,
        ConfigRead::Missing | ConfigRead::Corrupt(_) => service_paths
            .application_dir
            .join(DATA_DIR_NAME)
            .join(db::DB_FILE_NAME),
    };
    if !source.is_file() {
        return Err(format!(
            "the service database {} is missing — there is nothing to return",
            source.display()
        ));
    }

    let portable = ServerPaths::portable()?;
    let target_dir = portable.application_dir.join(DATA_DIR_NAME);
    std::fs::create_dir_all(&target_dir)
        .map_err(|error| format!("could not create {}: {error}", target_dir.display()))?;
    copy_back(&source, &target_dir)
}

/// Copies the database — with its side files when they exist — into the
/// target folder under the canonical name. Whatever the target already
/// holds moves aside to backup names first: the old file and its side
/// files travel together, and a previous backup is never overwritten.
fn copy_back(source: &Path, target_dir: &Path) -> Result<(), String> {
    let target = target_dir.join(db::DB_FILE_NAME);

    for suffix in ["", "-wal", "-shm"] {
        let existing = PathBuf::from(format!("{}{suffix}", target.display()));
        if !existing.is_file() {
            continue;
        }
        let backup = free_backup_name(&target, suffix);
        std::fs::rename(&existing, &backup).map_err(|error| {
            format!("{} could not be backed up: {error}", existing.display())
        })?;
    }

    std::fs::copy(source, &target)
        .map_err(|error| format!("the database could not be copied back: {error}"))?;
    for side in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{side}", source.display()));
        if from.is_file() {
            let to = PathBuf::from(format!("{}{side}", target.display()));
            std::fs::copy(&from, &to)
                .map_err(|error| format!("{} could not be copied: {error}", from.display()))?;
        }
    }
    Ok(())
}

/// The backup name for one of the database's files: the database's backup
/// name plus the file's suffix, numbered up until the name is free — a
/// previous uninstall's backup is never touched.
fn free_backup_name(target: &Path, suffix: &str) -> PathBuf {
    let base = PathBuf::from(format!("{}.backup{suffix}", target.display()));
    if !base.exists() {
        return base;
    }
    for index in 1u32.. {
        let candidate = PathBuf::from(format!(
            "{}.backup-{index}{suffix}",
            target.display()
        ));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("the backup name space is unbounded")
}

/// Resolves an account name — a local user or a virtual service account —
/// to its SID string, the form the SDDL entries take.
fn account_sid(name: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use justplan_scm::{
            ConvertSidToStringSidW, LocalFree, LookupAccountNameW, wide, ERROR_INSUFFICIENT_BUFFER,
        };

        let wide_name = wide(name);
        // The lookup writes the SID and the account's domain into caller
        // buffers; null out-parameters fault inside the security DLL on
        // current Windows, so every buffer is allocated even where the result
        // is not read. SIDs are small — the documented maximum is 68 bytes —
        // so the SID buffer resolves every account in one call and grows only
        // if one ever outgrew it.
        let mut length = SID_BUFFER;
        let mut buffer = vec![0u8; length as usize];
        let mut domain = vec![0u16; DOMAIN_BUFFER];
        let mut domain_len = DOMAIN_BUFFER as u32;
        let mut account_use = 0u32;
        let mut ok = unsafe {
            LookupAccountNameW(
                ptr::null(),
                wide_name.as_ptr(),
                buffer.as_mut_ptr().cast::<c_void>(),
                &mut length,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut account_use,
            )
        };
        if ok == 0
            && std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER)
        {
            // The failed call reported the size the SID needs; the retry
            // lands it in a buffer that fits.
            buffer = vec![0u8; length as usize];
            ok = unsafe {
                LookupAccountNameW(
                    ptr::null(),
                    wide_name.as_ptr(),
                    buffer.as_mut_ptr().cast::<c_void>(),
                    &mut length,
                    domain.as_mut_ptr(),
                    &mut domain_len,
                    &mut account_use,
                )
            };
        }
        if ok == 0 {
            return Err(format!("the account {name} could not be resolved"));
        }

        let mut string: *mut u16 = ptr::null_mut();
        let ok = unsafe { ConvertSidToStringSidW(buffer.as_ptr().cast::<c_void>(), &mut string) };
        if ok == 0 || string.is_null() {
            return Err(format!(
                "the SID of {name} could not be written as a string"
            ));
        }
        // The SID string is NUL-terminated wide text.
        let sid = unsafe {
            let mut end = 0;
            while *string.add(end) != 0 {
                end += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(string, end))
        };
        unsafe { LocalFree(string.cast::<c_void>()) };
        Ok(sid)
    }
    #[cfg(not(windows))]
    {
        Err("the account lookup is not available on this platform".to_string())
    }
}

/// The SID of the user running the installer — the local user the config
/// file stays readable for.
fn current_user_sid() -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::ptr;

        use justplan_scm::GetUserNameW;

        // The two-call pattern: the length first, then the name.
        let mut length = 0u32;
        let probed = unsafe { GetUserNameW(ptr::null_mut(), &mut length) };
        if probed != 0 || length == 0 {
            return Err("the current user name could not be read".to_string());
        }
        let mut buffer = vec![0u16; length as usize];
        let ok = unsafe { GetUserNameW(buffer.as_mut_ptr(), &mut length) };
        if ok == 0 {
            return Err("the current user name could not be read".to_string());
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let name = String::from_utf16_lossy(&buffer[..end]);
        account_sid(&name)
    }
    #[cfg(not(windows))]
    {
        Err("the user lookup is not available on this platform".to_string())
    }
}

/// Writes an SDDL-defined DACL to one path, replacing whatever the path
/// carried — the whole descriptor, inherited entries included. `protected`
/// additionally stops the object inheriting new entries from its parent;
/// both calls here write whole descriptors, so inheritance never decides
/// a right.
fn set_dacl(path: &Path, sddl: &str, protected: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use justplan_scm::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityDescriptorDacl,
            LocalFree, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, wide,
        };

        let mut wide_path = wide(&path.to_string_lossy());
        let wide_sddl = wide(sddl);
        let mut descriptor: *mut c_void = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if ok == 0 || descriptor.is_null() {
            let error = std::io::Error::last_os_error();
            return Err(format!(
                "the access descriptor for {} could not be built: {error}",
                path.display()
            ));
        }

        // The write takes an ACL, not the whole descriptor: the DACL comes
        // out of the descriptor and still belongs to it, so the descriptor
        // is freed only after the write.
        let mut dacl_present = 0i32;
        let mut dacl: *mut c_void = ptr::null_mut();
        let mut dacl_defaulted = 0i32;
        let ok = unsafe {
            GetSecurityDescriptorDacl(
                descriptor,
                &mut dacl_present,
                &mut dacl,
                &mut dacl_defaulted,
            )
        };
        if ok == 0 || dacl_present == 0 || dacl.is_null() {
            unsafe { LocalFree(descriptor) };
            return Err(format!(
                "the access descriptor for {} carries no access list",
                path.display()
            ));
        }

        let mut information = DACL_SECURITY_INFORMATION;
        if protected {
            information |= PROTECTED_DACL_SECURITY_INFORMATION;
        }
        let ret = unsafe {
            SetNamedSecurityInfoW(
                wide_path.as_mut_ptr(),
                SE_FILE_OBJECT,
                information,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null_mut(),
            )
        };
        // The write copies the ACL into the object, so the descriptor can go
        // now; the failure reason already came back with the call.
        unsafe { LocalFree(descriptor) };
        // SetNamedSecurityInfoW returns a Win32 error code: zero is success.
        if ret != 0 {
            return Err(format!(
                "the access rights of {} could not be set: {}",
                path.display(),
                std::io::Error::from_raw_os_error(ret as i32)
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("the access rights are not available on this platform".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use justplan_core::db::temp_dir;

    // The account lookup the installer runs before it writes any ACL. A null
    // out-parameter faulted inside the security DLL, so the resolution runs
    // here as a regression guard; the current user always resolves.
    #[test]
    fn the_current_user_sid_resolves() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-5-"), "unexpected SID: {sid}");
    }

    // The DACL writer the data directory and the config file lock down with.
    // It converts an SDDL and writes the descriptor through the security DLL,
    // so it runs here too: the folder takes the descriptor, stops inheriting
    // from its parent, and comes back down cleanly because the test user kept
    // full control.
    #[test]
    fn the_dacl_writer_applies_a_descriptor() {
        let root = temp_dir("dacl-writer");
        let dir = root.join("locked");
        std::fs::create_dir(&dir).unwrap();
        let user_sid = current_user_sid().unwrap();
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})");
        set_dacl(&dir, &sddl, true).unwrap();
        assert!(dir.exists());
        // The whole point of the write is that the folder no longer inherits:
        // a wrong protection flag is silently ignored by the DLL, so read
        // the control bit back rather than trust the call to have done it.
        assert!(dacl_is_protected(&dir), "the folder still inherits access");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Reads the folder's security descriptor back and reports whether its
    // DACL is protected. Used only by the DACL regression test.
    fn dacl_is_protected(path: &std::path::Path) -> bool {
        use std::ffi::c_void;
        use std::ptr;
        use justplan_scm::{
            wide, GetNamedSecurityInfoW, GetSecurityDescriptorControl, LocalFree,
            DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SE_FILE_OBJECT,
        };

        let mut wide_path = wide(&path.to_string_lossy());
        let mut descriptor: *mut c_void = ptr::null_mut();
        let ret = unsafe {
            GetNamedSecurityInfoW(
                wide_path.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if ret != 0 || descriptor.is_null() {
            return false;
        }
        let mut control = 0u16;
        let mut revision = 0u32;
        let ok =
            unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) };
        unsafe { LocalFree(descriptor) };
        ok != 0 && (control & SE_DACL_PROTECTED) != 0
    }

    // The data directory's own write: the exact SDDL the installer builds —
    // the inheritance-flag form that a dangling token or a misplaced
    // semicolon turns into a parse error which aborts the install — applied
    // to a real folder. The service slot carries the test user so the
    // descriptor parses on any machine.
    #[test]
    fn the_data_dir_descriptor_applies() {
        let root = temp_dir("data-dir-acl");
        let dir = root.join("data");
        let user_sid = current_user_sid().unwrap();
        create_data_dir(&dir, &user_sid, &user_sid).unwrap();
        assert!(dacl_is_protected(&dir), "the folder still inherits access");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The return path on real files: the old database and its side files
    // move aside to backup names, the service copy lands under the
    // canonical name, and a second run never touches the first backup.
    #[test]
    fn copy_back_returns_the_database_and_keeps_the_old_one() {
        let root = temp_dir("uninstall-copy-back");
        let source_dir = root.join("service");
        let target_dir = root.join("app");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let source = source_dir.join(db::DB_FILE_NAME);
        std::fs::write(&source, b"service database").unwrap();
        std::fs::write(source.with_extension("db-wal"), b"service wal").unwrap();

        let target = target_dir.join(db::DB_FILE_NAME);
        std::fs::write(&target, b"old database").unwrap();
        std::fs::write(target.with_extension("db-wal"), b"old wal").unwrap();

        copy_back(&source, &target_dir).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"service database");
        assert_eq!(
            std::fs::read(target_dir.join("planner.db.backup")).unwrap(),
            b"old database"
        );
        assert_eq!(
            std::fs::read(target_dir.join("planner.db.backup-wal")).unwrap(),
            b"old wal"
        );
        assert_eq!(
            std::fs::read(target_dir.join("planner.db-wal")).unwrap(),
            b"service wal"
        );

        // The second run backs the returned file up beside the first,
        // never over it.
        copy_back(&source, &target_dir).unwrap();
        assert_eq!(
            std::fs::read(target_dir.join("planner.db.backup-1")).unwrap(),
            b"service database"
        );
        assert_eq!(
            std::fs::read(target_dir.join("planner.db.backup")).unwrap(),
            b"old database"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    // The leftover adoption on real files (task 6.6): a reinstall meets the
    // previous database under the data directory — it moves aside under its
    // timestamp together with the side files, a directory without a
    // database is nothing to archive, and a colliding name fails instead of
    // overwriting anything.
    #[test]
    fn a_leftover_database_is_archived_with_its_side_files() {
        let root = temp_dir("archive-leftover");
        let data_sub = root.join(DATA_DIR_NAME);
        std::fs::create_dir_all(&data_sub).unwrap();
        let db = data_sub.join(db::DB_FILE_NAME);
        std::fs::write(&db, b"leftover database").unwrap();
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        std::fs::write(&wal, b"leftover wal").unwrap();

        archive_leftover_database(&root, 42).unwrap();

        assert!(!db.exists(), "the leftover database must move aside");
        assert!(!wal.exists(), "the write-ahead log must move with it");
        assert_eq!(
            std::fs::read(data_sub.join("planner.db.42")).unwrap(),
            b"leftover database"
        );
        assert_eq!(
            std::fs::read(data_sub.join("planner.db.42-wal")).unwrap(),
            b"leftover wal"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_data_directory_without_a_database_is_nothing_to_archive() {
        let root = temp_dir("archive-leftover-empty");
        std::fs::create_dir_all(&root).unwrap();
        archive_leftover_database(&root, 42).unwrap();
        assert!(!root.join(DATA_DIR_NAME).exists(), "nothing is created");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_colliding_archive_name_fails_instead_of_overwriting() {
        let root = temp_dir("archive-leftover-collision");
        let data_sub = root.join(DATA_DIR_NAME);
        std::fs::create_dir_all(&data_sub).unwrap();
        let db = data_sub.join(db::DB_FILE_NAME);
        std::fs::write(&db, b"leftover database").unwrap();
        std::fs::write(data_sub.join("planner.db.42"), b"existing archive").unwrap();

        let error = archive_leftover_database(&root, 42).unwrap_err();
        assert!(error.contains("planner.db.42"), "{error}");
        // The collision leaves both files untouched.
        assert_eq!(std::fs::read(&db).unwrap(), b"leftover database");
        assert_eq!(
            std::fs::read(data_sub.join("planner.db.42")).unwrap(),
            b"existing archive"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    // The argument contract of the one-shot modes: a mode argument always
    // names its mode, and an argument list without one names none. The
    // regression behind it: a successful one-shot answered the same `None`
    // as "no mode given", and the elevated process fell through to the
    // portable loop — a stray server fighting the service for the port. The
    // decision is pure, so it is pinned here without running any mode.
    #[test]
    fn a_mode_argument_always_names_its_mode() {
        let args = |list: &[&str]| -> Vec<String> {
            list.iter().map(|arg| arg.to_string()).collect()
        };
        assert_eq!(mode_of(&args(&[INSTALL_ARG])), Some(OneShot::Install));
        assert_eq!(
            mode_of(&args(&[UNINSTALL_ARG, RETURN_DATA_ARG])),
            Some(OneShot::Uninstall)
        );
        assert_eq!(mode_of(&args(&[UNINSTALL_ARG])), Some(OneShot::Uninstall));
        assert_eq!(mode_of(&args(&[UPDATE_ARG])), Some(OneShot::Update));
        assert_eq!(mode_of(&args(&[START_ARG])), Some(OneShot::StartService));
        assert_eq!(mode_of(&args(&[])), None);
        assert_eq!(mode_of(&args(&["--unrelated"])), None);
    }
}
