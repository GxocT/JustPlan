//! Deployment-mode detection: is the JustPlan Windows service installed?
//!
//! The mode decides which server config the client reads and whether it may
//! start a portable server (design D7): an installed service always wins,
//! even while stopped. The query goes straight to the service manager —
//! `OpenSCManagerW`/`OpenServiceW` declared here — so there is no
//! dependency, no subprocess and no elevation. Everything below the
//! [`installed`] function is one seam the tests replace, and the
//! Windows-specific part is one swap point for a future non-Windows port.

/// The service name the installer registers and the client detects.
pub const SERVICE_NAME: &str = "JustPlan";

/// Whether the JustPlan service is installed. A stopped service still
/// counts: installation, not liveness, selects the mode. The query is
/// read-only and never fails the caller — any problem answers `false`.
pub fn installed() -> bool {
    query(SERVICE_NAME)
}

/// Starts the installed JustPlan service through the SCM — the
/// stopped-service action of the server-unavailable state (design D7). No
/// elevation is attempted: the call needs `SERVICE_START` on the service,
/// which the account may or may not hold, and the SCM's answer travels back
/// unchanged. Starting an already-running service counts as done. The
/// elevated flows come with the installer.
pub fn start() -> Result<(), String> {
    run(SERVICE_NAME)
}

/// Maps the service detection onto the deployment mode.
pub fn mode_for(service_installed: bool) -> crate::server_client::Mode {
    if service_installed {
        crate::server_client::Mode::Service
    } else {
        crate::server_client::Mode::Portable
    }
}

/// The SCM query itself. Opening the service with access rights of zero is
/// the existence check: the handle would be useless, but a non-null handle
/// means the service is registered. A null handle — manager unreachable,
/// service absent, anything — means "not installed" for the client's
/// purposes, because portable mode is the safe default.
#[cfg(windows)]
fn query(name: &str) -> bool {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    /// Connect rights to the service control manager; every user has them,
    /// which is why the whole check needs no elevation.
    const SC_MANAGER_CONNECT: u32 = 0x0001;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenSCManagerW(
            machine_name: *const u16,
            database_name: *const u16,
            access: u32,
        ) -> *mut c_void;
        fn OpenServiceW(service_name: *const u16, access: u32) -> *mut c_void;
        fn CloseServiceHandle(handle: *mut c_void) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain([0]).collect()
    }

    let service = wide(name);
    unsafe {
        let manager = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let handle = OpenServiceW(service.as_ptr(), 0);
        let installed = !handle.is_null();
        if installed {
            CloseServiceHandle(handle);
        }
        CloseServiceHandle(manager);
        installed
    }
}

/// The non-Windows branch. The Linux port detects its service through its
/// own unit; until then portable mode is the only one, and the seam stays.
#[cfg(not(windows))]
fn query(_name: &str) -> bool {
    false
}

/// The SCM start itself. `SERVICE_START` on the service object is the right
/// that decides the outcome: without it `OpenServiceW` refuses (access
/// denied), and the refusal travels back as the message. Every failure is a
/// `String`, never a panic — the caller shows it in the UI.
#[cfg(windows)]
fn run(name: &str) -> Result<(), String> {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    /// Connect rights to the service control manager; every user has them.
    const SC_MANAGER_CONNECT: u32 = 0x0001;
    /// The right to start the service itself.
    const SERVICE_START: u32 = 0x0010;
    /// Access denied: the account may not hold the start right.
    const ERROR_ACCESS_DENIED: i32 = 5;
    /// The SCM's answer when the service already runs — the desired state
    /// is in place, so the start counts as done.
    const ERROR_SERVICE_ALREADY_RUNNING: i32 = 1056;
    /// No service is registered under this name.
    const ERROR_SERVICE_DOES_NOT_EXIST: i32 = 1060;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenSCManagerW(
            machine_name: *const u16,
            database_name: *const u16,
            access: u32,
        ) -> *mut c_void;
        fn OpenServiceW(service_name: *const u16, access: u32) -> *mut c_void;
        fn StartServiceW(
            service_name: *mut c_void,
            num_args: u32,
            args: *const *mut c_void,
        ) -> i32;
        fn CloseServiceHandle(handle: *mut c_void) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain([0]).collect()
    }

    let service = wide(name);
    unsafe {
        let manager = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            let error = std::io::Error::last_os_error();
            return Err(format!(
                "the service control manager could not be reached: {error}"
            ));
        }
        let handle = OpenServiceW(service.as_ptr(), SERVICE_START);
        if handle.is_null() {
            // Captured before any further call can overwrite it.
            let error = std::io::Error::last_os_error();
            CloseServiceHandle(manager);
            return Err(match error.raw_os_error() {
                Some(ERROR_SERVICE_DOES_NOT_EXIST) => {
                    format!("the {name} service is not installed")
                }
                _ => format!("the service could not be opened: {error}"),
            });
        }
        let started = StartServiceW(handle, 0, ptr::null());
        let failure = std::io::Error::last_os_error();
        CloseServiceHandle(handle);
        CloseServiceHandle(manager);
        if started != 0 {
            return Ok(());
        }
        match failure.raw_os_error() {
            Some(ERROR_SERVICE_ALREADY_RUNNING) => Ok(()),
            Some(ERROR_ACCESS_DENIED) => Err(
                "access to the service was denied; starting it may require elevation"
                    .to_string(),
            ),
            _ => Err(format!("the service did not start: {failure}")),
        }
    }
}

/// The non-Windows branch: there is no service manager to start anything
/// through, and the seam keeps the answer a `Result` like Windows.
#[cfg(not(windows))]
fn run(_name: &str) -> Result<(), String> {
    Err("the service manager is not available on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_query_answers_without_elevation_or_panic() {
        // A read-only SCM query against the real machine: the result depends
        // on whether the service is installed, the contract is that the call
        // always answers — no panic, no elevation, no subprocess.
        let _ = installed();
    }

    #[test]
    fn the_service_start_answers_gracefully_whatever_the_machine_holds() {
        // The real machine decides the outcome: with no service installed
        // the call refuses with a message, with one it starts it or reports
        // the SCM's reason. The contract is the graceful answer itself — no
        // panic, no elevation prompt, no subprocess.
        if let Err(reason) = start() {
            assert!(!reason.is_empty());
        }
    }

    #[test]
    fn the_mode_mapping_follows_the_detection() {
        assert_eq!(mode_for(true), crate::server_client::Mode::Service);
        assert_eq!(mode_for(false), crate::server_client::Mode::Portable);
    }
}
