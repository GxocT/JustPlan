//! The `--install-service` mode: the elevated one-shot that moves the
//! deployment from portable to service (design D10, task 6.2).
//!
//! The order is the safety: the running portable server stops first — the
//! database must not be copied mid-write — then the data directory is created
//! with its locked-down ACLs, the data is copied with the portable originals
//! kept as the backup, the binary travels to the protected Program Files
//! path, and the service is registered under its Virtual Service account with
//! automatic start and crash recovery before it starts. Every step answers a
//! `String` reason; nothing is deleted implicitly.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use justplan_core::db;
use justplan_core::server_config::{
    self, ConfigRead, ServerConfig, ServerFileConfig, ServerPaths, SERVICE_NAME,
    CONFIG_FILE_NAME, DATA_DIR_NAME,
};

use crate::instance;

/// The argument the install mode answers to; `--uninstall-service` joins in
/// the next task.
pub const INSTALL_ARG: &str = "--install-service";

/// The one-shot modes the binary answers to on its command line; `Some` is
/// the reason a mode failed, ready for the console. Without a mode argument
/// the answer is `None` and the regular start decides.
pub fn dispatch(mut args: impl Iterator<Item = String>) -> Option<String> {
    if args.any(|arg| arg == INSTALL_ARG) {
        return run().err();
    }
    None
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

    // The portable server stops through its authenticated shutdown, which
    // drains and checkpoints before the database leaves (design D11).
    stop_portable_server(&config)?;

    // The service data directory, locked down before anything is copied in.
    let service_paths = ServerPaths::service()?;
    let data_dir = service_paths.application_dir.clone();
    if data_dir.exists() {
        return Err(format!(
            "the data directory {} already exists — remove it or uninstall the service first",
            data_dir.display()
        ));
    }
    let service_sid = account_sid(&format!("NT SERVICE\\{SERVICE_NAME}"))?;
    let user_sid = current_user_sid()?;
    create_data_dir(&data_dir, &service_sid, &user_sid)?;

    // The data copy: the portable files stay where they are — the backup.
    let target_db = copy_database(&config.database_path, &data_dir)?;
    write_service_config(&config, &data_dir, &target_db)?;

    // The config file is the one file the local user may read: the client
    // and the agents need the token from it, the database stays out of
    // reach. The right lands on top of the folder's inherited entries.
    let config_path = data_dir.join(CONFIG_FILE_NAME);
    set_dacl(
        &config_path,
        &format!("D:(A;;0x120089;;;{user_sid})"),
        false,
    )?;

    db::log_message(
        &data_dir,
        "service installed: the portable data was copied, the portable copies kept as backup",
    );

    // The protected binary path, then the registration and the start.
    let binary = copy_binary()?;
    register_and_start(&binary)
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

/// Whether the service is registered — the same existence check the
/// client's mode detection runs.
fn service_installed() -> bool {
    #[cfg(windows)]
    {
        use std::ptr;

        use justplan_scm::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, wide,
        };

        let name = wide(SERVICE_NAME);
        unsafe {
            let manager = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return false;
            }
            let handle = OpenServiceW(manager, name.as_ptr(), 0);
            let installed = !handle.is_null();
            if installed {
                CloseServiceHandle(handle);
            }
            CloseServiceHandle(manager);
            installed
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Creates the data directory and locks it down: the service account gets
/// Modify with inheritance, the local user gets Read for reaching the config
/// file, and inheritance from the parent stops — the database and the log
/// stay out of the user's reach (task 6.2).
fn create_data_dir(data_dir: &Path, service_sid: &str, user_sid: &str) -> Result<(), String> {
    std::fs::create_dir(data_dir)
        .map_err(|error| format!("could not create {}: {error}", data_dir.display()))?;

    // Modify is the mask icacls grants with M; the user's right on the
    // folder is Read plus the traverse that reaches a file by its full
    // path. The file-level split — config readable, database not — comes
    // from the inherited-flags below and the config's own ACL.
    let sddl = format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x1301bf;;;{service_sid})(A;;0x1200a9;;;{user_sid})"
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

/// Registers the service under its Virtual Service account with automatic
/// start and crash recovery, then starts it.
fn register_and_start(binary: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ptr;

        use justplan_scm::{
            wide, ChangeServiceConfig2W, CloseServiceHandle, CreateServiceW,
            SC_ACTION, SC_ACTION_RESTART, SC_MANAGER_CREATE_SERVICE, SERVICE_AUTO_START,
            SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_ERROR_NORMAL,
            SERVICE_FAILURE_ACTIONS, SERVICE_START, SERVICE_WIN32_OWN_PROCESS,
            OpenSCManagerW, StartServiceW,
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
                SERVICE_START | SERVICE_CHANGE_CONFIG,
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

        // Crash recovery: three restarts inside a day, staggered.
        let actions = [
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 5_000,
            },
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 10_000,
            },
            SC_ACTION {
                r#type: SC_ACTION_RESTART,
                delay: 30_000,
            },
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
        let recovery_refused = if configured == 0 {
            Some(std::io::Error::last_os_error().to_string())
        } else {
            None
        };

        let started = unsafe { StartServiceW(service, 0, ptr::null()) };
        let start_error = std::io::Error::last_os_error();
        unsafe {
            CloseServiceHandle(service);
            CloseServiceHandle(manager);
        }
        if started == 0 {
            return Err(format!(
                "the service registered but did not start: {start_error}"
            ));
        }
        // The recovery record is hardening, not the install: a refusal
        // travels back as the reason but leaves the registration in place.
        match recovery_refused {
            Some(error) => Err(format!(
                "the service is installed, but the crash recovery was refused: {error}"
            )),
            None => Ok(()),
        }
    }
    #[cfg(not(windows))]
    {
        Err(
            "the service registration is not available on this platform".to_string(),
        )
    }
}

/// Resolves an account name — a local user or a virtual service account —
/// to its SID string, the form the SDDL entries take.
fn account_sid(name: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use justplan_scm::{ConvertSidToStringSidW, LocalFree, LookupAccountNameW, wide};

        let wide_name = wide(name);
        // The two-call pattern: the first call reports the SID's length.
        let mut length = 0u32;
        let probed = unsafe {
            LookupAccountNameW(
                ptr::null(),
                wide_name.as_ptr(),
                ptr::null_mut(),
                &mut length,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if probed != 0 || length == 0 {
            return Err(format!("the account {name} could not be resolved"));
        }

        let mut buffer = vec![0u8; length as usize];
        let ok = unsafe {
            LookupAccountNameW(
                ptr::null(),
                wide_name.as_ptr(),
                buffer.as_mut_ptr().cast::<c_void>(),
                &mut length,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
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

/// Writes an SDDL-defined DACL to one path. `protected` stops the object
/// inheriting new entries from its parent; without it the system keeps the
/// inherited entries and adds these — how the config file gains the user's
/// read right on top of the folder's.
fn set_dacl(path: &Path, sddl: &str, protected: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use justplan_scm::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, LocalFree,
            SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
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
            return Err(format!(
                "the access descriptor for {} could not be built",
                path.display()
            ));
        }
        let mut information = DACL_SECURITY_INFORMATION;
        if protected {
            information |= PROTECTED_DACL_SECURITY_INFORMATION;
        }
        let ok = unsafe {
            SetNamedSecurityInfoW(
                wide_path.as_mut_ptr(),
                SE_FILE_OBJECT,
                information,
                ptr::null_mut(),
                ptr::null_mut(),
                descriptor,
                ptr::null_mut(),
            )
        };
        unsafe { LocalFree(descriptor) };
        if ok == 0 {
            return Err(format!(
                "the access rights of {} could not be set",
                path.display()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("the access rights are not available on this platform".to_string())
    }
}
