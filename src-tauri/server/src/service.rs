//! The SCM handshake: the same binary serves two ways, and the service
//! manager decides which one this start is.
//!
//! `StartServiceCtrlDispatcherW` is the fork: it connects only when the SCM
//! started the process, so its answer is the service loop below; the
//! "not started by the SCM" refusal is the foreground start. The loop
//! reports the status lifecycle the SCM expects — START_PENDING, RUNNING
//! once the listener answers, STOP_PENDING while the server drains, STOPPED
//! at the end — around the serving half of [`crate::run`], and its control
//! handler turns a stop request into the shutdown latch the server waits
//! on. The declarations come from [`justplan_scm`], shared with the
//! client's mode detection.
//!
//! Off Windows there is no service manager: the handshake always answers
//! [`Handshake::Foreground`], the seam for a future non-Windows port.

use std::sync::OnceLock;

#[cfg(windows)]
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use justplan_core::server_config::{ServerPaths, SERVICE_NAME};

use crate::run::{self, Started};
use crate::state::{Mode, Shutdown};

/// What the SCM handshake decided about how this process was started.
pub enum Handshake {
    /// The SCM did not start this process: run the foreground loop.
    Foreground,
    /// The SCM started this process; the service loop ran to completion and
    /// reported this process exit code.
    Service(i32),
    /// The handshake itself failed; the string is the reason for the console.
    Failed(String),
}

/// The exit code the service loop reported when it stopped.
#[cfg(windows)]
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

/// What the control handler needs: the status handle as bits and the
/// shutdown latch. Published before the handler is registered, because from
/// that point on the SCM can control the service at any time.
#[cfg(windows)]
struct ControlState {
    /// The `SetServiceStatus` handle; zero until the service main publishes
    /// it right after the registration returned.
    status: AtomicUsize,
    shutdown: Shutdown,
}

#[cfg(windows)]
static CONTROL: OnceLock<ControlState> = OnceLock::new();

/// The estimated milliseconds the SCM waits for a pending status; the
/// startup order and the drain both finish well inside it.
#[cfg(windows)]
const WAIT_HINT_MS: u32 = 10_000;

/// Tries the SCM handshake. The dispatcher connects only when the SCM
/// started the process; on success it blocks until the service main
/// returns, so the service loop has already run to completion by the time
/// the answer arrives.
#[cfg(windows)]
pub fn handshake() -> Handshake {
    use std::ptr;

    use justplan_scm::{
        ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, SERVICE_TABLE_ENTRYW,
        StartServiceCtrlDispatcherW, wide,
    };

    // The table ends with a null name; the name buffer outlives the call.
    let name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lp_service_name: name.as_ptr() as *mut u16,
            lp_service_main: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lp_service_name: ptr::null_mut(),
            lp_service_main: None,
        },
    ];
    let connected = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if connected == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) {
            return Handshake::Foreground;
        }
        return Handshake::Failed(format!(
            "the service control dispatcher refused the process: {error}"
        ));
    }
    // The dispatcher returned after the service main ran to completion.
    Handshake::Service(EXIT_CODE.load(Ordering::Acquire))
}

/// Off Windows there is no service manager to handshake with: the
/// foreground start is the only one, and the seam keeps the answer shaped
/// like Windows.
#[cfg(not(windows))]
pub fn handshake() -> Handshake {
    Handshake::Foreground
}

/// The service loop: the status lifecycle around the serving half. It runs
/// on the thread the dispatcher created and returns once the service has
/// fully stopped.
#[cfg(windows)]
unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    // The service takes no arguments; the SCM's argument vector is ignored.
    use justplan_scm::{
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STOPPED, RegisterServiceCtrlHandlerW,
        wide,
    };

    let shutdown = Shutdown::new();
    let _ = CONTROL.set(ControlState {
        status: AtomicUsize::new(0),
        shutdown: shutdown.clone(),
    });

    let name = wide(SERVICE_NAME);
    let status = unsafe { RegisterServiceCtrlHandlerW(name.as_ptr(), control_handler) };
    if status.is_null() {
        // Without a status handle nothing can be reported; the dispatcher
        // unwinds and the process exits without ever telling the SCM.
        EXIT_CODE.store(1, Ordering::Release);
        return;
    }
    // From here on the SCM can send controls; the handler has everything it
    // needs.
    CONTROL
        .get()
        .expect("the control state is published before the registration")
        .status
        .store(status as usize, Ordering::Release);

    report(status, SERVICE_START_PENDING, 0);

    let paths = match ServerPaths::service() {
        Ok(paths) => paths,
        Err(error) => {
            // A service has no console: the reason reaches the exit code the
            // SCM shows, nothing else.
            eprintln!("the service data folder could not be resolved: {error}");
            report(status, SERVICE_STOPPED, 1);
            EXIT_CODE.store(1, Ordering::Release);
            return;
        }
    };

    match run::start(&paths, Mode::Service, shutdown) {
        Ok(Started::Serving(serving)) => {
            // The listener answers: the service is running.
            report(status, SERVICE_RUNNING, 0);
            match serving.wait() {
                Ok(_) => report(status, SERVICE_STOPPED, 0),
                Err(error) => {
                    eprintln!("{error}");
                    report(status, SERVICE_STOPPED, 1);
                    EXIT_CODE.store(1, Ordering::Release);
                }
            }
        }
        Ok(Started::AlreadyRunning) => {
            // Another server holds the port; the service stops without ever
            // having been up.
            report(status, SERVICE_STOPPED, 0);
        }
        Err(error) => {
            eprintln!("{error}");
            report(status, SERVICE_STOPPED, 1);
            EXIT_CODE.store(1, Ordering::Release);
        }
    }
}

/// The control handler: a stop request becomes the shutdown latch the
/// serving half waits on, acknowledged with STOP_PENDING first. It runs on
/// the SCM's thread, so it only touches published state and stays short —
/// the drain happens on the service main's thread.
#[cfg(windows)]
unsafe extern "system" fn control_handler(control: u32) {
    use justplan_scm::{
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_STOP_PENDING,
    };

    let Some(state) = CONTROL.get() else {
        return;
    };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            let status = state.status.load(Ordering::Acquire);
            if status != 0 {
                // The SCM expects the pending state before the stop lands;
                // before the service main published the handle there is
                // nothing to acknowledge with.
                report(
                    status as *mut std::ffi::c_void,
                    SERVICE_STOP_PENDING,
                    0,
                );
            }
            // The latch wakes the serving half, which drains and reports
            // STOPPED from the service main.
            state.shutdown.request();
        }
        // INTERROGATE must leave the reported state alone; pause and
        // continue are not accepted.
        _ => {}
    }
}

/// Reports one status to the SCM. The exit code only matters in the stopped
/// state; the wait hint only matters in the pending states.
#[cfg(windows)]
fn report(status: *mut std::ffi::c_void, state: u32, exit_code: u32) {
    use justplan_scm::{
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_STATUS, SERVICE_WIN32_OWN_PROCESS,
        SetServiceStatus,
    };

    let status_info = SERVICE_STATUS {
        dw_service_type: SERVICE_WIN32_OWN_PROCESS,
        dw_current_state: state,
        // The handler turns both codes into the shutdown latch, so the
        // service drains and checkpoints instead of being killed on system
        // shutdown.
        dw_controls_accepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        dw_win32_exit_code: exit_code,
        dw_service_specific_exit_code: 0,
        dw_check_point: 0,
        dw_wait_hint: WAIT_HINT_MS,
    };
    unsafe {
        SetServiceStatus(status, &status_info);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn the_handshake_answers_foreground_outside_a_service() {
        // The test process was not started by the SCM, so the dispatcher can
        // only refuse with the "not started by the SCM" error. The call is
        // one-shot per process: this must stay the only one.
        assert!(matches!(handshake(), Handshake::Foreground));
    }
}
