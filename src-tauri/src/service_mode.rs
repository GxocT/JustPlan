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
    fn the_mode_mapping_follows_the_detection() {
        assert_eq!(mode_for(true), crate::server_client::Mode::Service);
        assert_eq!(mode_for(false), crate::server_client::Mode::Portable);
    }
}
