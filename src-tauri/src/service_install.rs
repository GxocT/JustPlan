//! Launching the service one-shots: the client itself never runs elevated —
//! it asks Windows to run the bundled server binary as an elevated process
//! through the shell's run-as verb, one UAC prompt per action (design D10).
//! The modes the prompts carry — install, uninstall, update and start — are
//! the server binary's own; this module launches them and reports whether
//! the prompt was answered. A declined prompt changes nothing: the portable
//! server keeps running, because nothing here ever stopped it.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use justplan_core::server_config::{
    INSTALL_ARG, RETURN_DATA_ARG, START_ARG, UNINSTALL_ARG, UPDATE_ARG,
};

use crate::server_process::SERVER_BINARY;

/// The shell verb that asks for elevation.
const RUN_AS_VERB: &str = "runas";
/// The elevated process keeps its console: the one-shot modes print their
/// failures there, and hiding it would hide them.
const SW_SHOWNORMAL: i32 = 1;
/// The user clicked No on the UAC prompt.
const ERROR_CANCELLED: i32 = 1223;
/// `ShellExecuteW` answers at or below this value on failure; the value is
/// an `SE_ERR_*` code.
const SE_ERR_LIMIT: isize = 32;

#[link(name = "shell32")]
unsafe extern "system" {
    /// Runs a file with a verb, behind the system's consent prompt when the
    /// verb asks for elevation.
    fn ShellExecuteW(
        window: *mut c_void,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_command: i32,
    ) -> *mut c_void;
}

/// Installs the Windows service: the bundled server binary runs elevated
/// with its install mode. The connection service picks the new mode up on
/// its next probe, so the client reconnects without a restart. The launch
/// only answers the prompt; [`wait_until_installed`] carries the outcome.
pub fn install() -> Result<(), String> {
    launch(&[INSTALL_ARG])
}

/// How long the client waits for the elevated installer to land the service.
/// The one-shot registers, copies and starts in seconds; the bound exists
/// for a failing one-shot or a process that never ran.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The wait's cadence: tighter than the connection loop's two seconds, so
/// the outcome reaches the user while the deployment is still fresh.
const INSTALL_POLL: Duration = Duration::from_millis(250);

/// Waits for the installed service to register and serve: the deployment is
/// done when the registration exists and the server behind it answers the
/// liveness probe. Fire-and-forget launched the prompt and answered before
/// the one-shot ran — a refused install left the user staring at the
/// unavailable banner with no word about the refusal. This wait carries the
/// one-shot's own report (shared log) the moment it lands, and the success
/// fact is the served service, not a registered registration that may still
/// be starting. A wait that runs out with no fresh report means the elevated
/// process never got as far as reporting — that absence is itself the
/// diagnosis. The wait only ever runs after an approved prompt.
pub fn wait_until_installed(server: &crate::server_client::ServerClient) -> Result<(), String> {
    let started = justplan_core::oneshot_log::now_millis();
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    loop {
        if let Some(report) = justplan_core::oneshot_log::last_failure("install", started) {
            return Err(format!("the elevated install failed: {report}"));
        }
        if crate::service_mode::installed()
            && matches!(
                server.refresh(),
                crate::server_client::ConnectionState::Connected { .. }
            )
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(if crate::service_mode::installed() {
                "the service is registered but did not come up — check Windows Services".to_string()
            } else {
                "the service is still not installed — the elevated install did not finish, \
                 and the elevated run reported nothing"
                    .to_string()
            });
        }
        std::thread::sleep(INSTALL_POLL);
    }
}

/// Uninstalls the Windows service, returning the database to the
/// application folder when `return_data` says so — the answer to the
/// question the client asked before this prompt (design D10).
pub fn uninstall(return_data: bool) -> Result<(), String> {
    let mut args = vec![UNINSTALL_ARG];
    if return_data {
        args.push(RETURN_DATA_ARG);
    }
    launch(&args)
}

/// How long the client waits for the elevated uninstaller to bring the
/// registration down. The one-shot stops, copies and removes in seconds;
/// the bound exists for a failing uninstaller or a process that never ran.
const REMOVAL_TIMEOUT: Duration = Duration::from_secs(30);
/// The wait's cadence: tighter than the connection loop's two seconds, so
/// the client comes back to portable mode quickly.
const REMOVAL_POLL: Duration = Duration::from_millis(250);

/// Waits for the service registration to come down — the elevated
/// uninstaller's observable end state. The one-shot reports its outcome in
/// the shared one-shot log before it exits, so a failure the run already
/// answered ends the wait at once, carrying the run's own words instead of
/// a bound that expired on a process that is already over. A wait that runs
/// out with no fresh report at all means the elevated process never got as
/// far as reporting — that absence is itself the diagnosis. The client
/// watches the registration because that is the fact the deployment turns
/// on: gone means the uninstaller finished, and the client brings the
/// portable server back up so the app keeps working without a restart. The
/// wait only ever runs after an approved prompt — a declined one answers
/// before this.
pub fn wait_until_uninstalled() -> Result<(), String> {
    let started = justplan_core::oneshot_log::now_millis();
    let deadline = Instant::now() + REMOVAL_TIMEOUT;
    loop {
        if !crate::service_mode::installed() {
            return Ok(());
        }
        if let Some(report) = justplan_core::oneshot_log::last_failure("uninstall", started) {
            return Err(format!("the elevated uninstall failed: {report}"));
        }
        if Instant::now() >= deadline {
            return Err(
                "the service is still installed — the elevated uninstall did not finish, \
                 and the elevated run reported nothing"
                    .to_string(),
            );
        }
        std::thread::sleep(REMOVAL_POLL);
    }
}

/// Updates the installed service (design D11): the bundled server binary
/// runs elevated with the update mode — the service stops, the registered
/// binary is replaced by this build, the service starts again. The data
/// never moves; the update-required state resolves without a restart of
/// the client.
pub fn update() -> Result<(), String> {
    launch(&[UPDATE_ARG])
}

/// Starts the installed, stopped service — the stopped-service action of
/// the server-unavailable state (design D7). The service's security
/// descriptor reserves the start right for elevated callers, so the action
/// rides the same one-shot pattern as the modes above. The connection
/// service picks the running state up on its next probe, so the client
/// reconnects without a restart; a declined prompt leaves the service
/// stopped and the banner in place.
pub fn start() -> Result<(), String> {
    launch(&[START_ARG])
}

/// The elevated launch itself: the bundled sidecar next to the client
/// executable, the arguments as one command line, behind a single UAC
/// prompt.
fn launch(args: &[&str]) -> Result<(), String> {
    #[cfg(windows)]
    {
        let sidecar = sidecar_path()?;
        let wide_file = justplan_scm::wide(&sidecar.to_string_lossy());
        let wide_verb = justplan_scm::wide(RUN_AS_VERB);
        let wide_parameters = justplan_scm::wide(&parameters(args));
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide_verb.as_ptr(),
                wide_file.as_ptr(),
                wide_parameters.as_ptr(),
                std::ptr::null_mut(),
                SW_SHOWNORMAL,
            )
        };
        if (result as isize) <= SE_ERR_LIMIT {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_CANCELLED) {
                return Err("the elevation was declined".to_string());
            }
            return Err(format!("the elevated launch failed: {error}"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err("the service modes are not available on this platform".to_string())
    }
}

/// The bundled server binary: the one that sits next to the client
/// executable, the same folder the portable server starts from.
fn sidecar_path() -> Result<PathBuf, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("could not locate the client executable: {error}"))?;
    let dir = executable
        .parent()
        .ok_or_else(|| "the client executable has no folder".to_string())?;
    let sidecar = dir.join(SERVER_BINARY);
    if !sidecar.is_file() {
        return Err(format!("the bundled server {} is missing", sidecar.display()));
    }
    Ok(sidecar)
}

/// The arguments as one command line; the contract's arguments carry no
/// spaces, so the join needs no quoting.
fn parameters(args: &[&str]) -> String {
    args.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_command_is_the_contract_argument() {
        assert_eq!(parameters(&[INSTALL_ARG]), "--install-service");
    }

    #[test]
    fn the_uninstall_command_carries_the_data_choice() {
        assert_eq!(
            parameters(&[UNINSTALL_ARG, RETURN_DATA_ARG]),
            "--uninstall-service --return-data"
        );
        assert_eq!(parameters(&[UNINSTALL_ARG]), "--uninstall-service");
    }

    #[test]
    fn the_update_command_is_the_contract_argument() {
        assert_eq!(parameters(&[UPDATE_ARG]), "--update-service");
    }

    #[test]
    fn the_start_command_is_the_contract_argument() {
        assert_eq!(parameters(&[START_ARG]), "--start-service");
    }
}