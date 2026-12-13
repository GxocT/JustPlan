//! The raw Win32 service API: the declarations, constants and structures
//! both the client's mode detection and the server's service lifecycle are
//! built on.
//!
//! One declaration per call, no behavior: the client decides how a failed
//! query degrades, the server how statuses are reported, and the two share
//! only this vocabulary. The calls are hand-written against `advapi32` —
//! the approach the client's mode detection established — so the tree
//! carries no service dependency. The whole crate is empty off Windows.

#![cfg(windows)]
// The Win32 names stay verbatim: the declarations mirror the API headers
// one-to-one, and renaming them would obscure the mapping.
#![allow(non_camel_case_types)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;

/// Connect rights to the service control manager; every user has them.
pub const SC_MANAGER_CONNECT: u32 = 0x0001;
/// The right to start the service itself.
pub const SERVICE_START: u32 = 0x0010;
/// The right to read the service's status. The most permissive right a
/// service object grants; the existence check runs on it because opening
/// with zero access was denied on current Windows builds.
pub const SERVICE_QUERY_STATUS: u32 = 0x0004;

/// The control code that asks the service to stop.
pub const SERVICE_CONTROL_STOP: u32 = 1;
/// The control code the SCM sends when the system shuts down.
pub const SERVICE_CONTROL_SHUTDOWN: u32 = 5;
/// The control code that asks for the current status; it must leave the
/// reported state alone.
pub const SERVICE_CONTROL_INTERROGATE: u32 = 4;

/// The service accepts stop requests.
pub const SERVICE_ACCEPT_STOP: u32 = 0x0000_0001;
/// The service accepts system-shutdown notifications: the SCM sends the
/// shutdown control code and waits for the stop instead of killing the
/// process outright.
pub const SERVICE_ACCEPT_SHUTDOWN: u32 = 0x0000_0004;
/// The service runs in its own process.
pub const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;

/// The service states, the values `dwCurrentState` takes.
pub const SERVICE_STOPPED: u32 = 0x0000_0001;
pub const SERVICE_START_PENDING: u32 = 0x0000_0002;
pub const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
pub const SERVICE_RUNNING: u32 = 0x0000_0004;

/// The SCM's answer when the process was not started by the service manager
/// — the foreground start's only signal.
pub const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;
/// The SCM's answer when a stop arrives at a service that is already stopped.
pub const ERROR_SERVICE_NOT_ACTIVE: i32 = 1062;
/// The SCM's answer when a start arrives at a service that is already
/// running — the state the start wanted is in place, so the start counts as
/// done.
pub const ERROR_SERVICE_ALREADY_RUNNING: i32 = 1056;
/// The answer when a caller buffer is too small for the result; the required
/// size comes back in the length argument.
pub const ERROR_INSUFFICIENT_BUFFER: i32 = 122;

/// The status the SCM keeps for a service, reported through
/// [`SetServiceStatus`] with the handle [`RegisterServiceCtrlHandlerW`]
/// returns.
#[repr(C)]
pub struct SERVICE_STATUS {
    pub dw_service_type: u32,
    pub dw_current_state: u32,
    pub dw_controls_accepted: u32,
    pub dw_win32_exit_code: u32,
    pub dw_service_specific_exit_code: u32,
    pub dw_check_point: u32,
    /// The estimated milliseconds the pending state takes; the running and
    /// stopped states ignore it.
    pub dw_wait_hint: u32,
}

/// The service main the dispatcher calls; the SCM passes the argument count
/// and vector, which a service without arguments ignores.
pub type SERVICE_MAIN = unsafe extern "system" fn(u32, *mut *mut u16);

/// The control handler the SCM calls on its own thread; the wide
/// registration carries no user data, so the handler reads the state the
/// service main published before registering.
pub type HANDLER_ROUTINE = unsafe extern "system" fn(u32);

/// One row of the table handed to [`StartServiceCtrlDispatcherW`]; the
/// table ends with a null name.
#[repr(C)]
pub struct SERVICE_TABLE_ENTRYW {
    pub lp_service_name: *mut u16,
    pub lp_service_main: Option<SERVICE_MAIN>,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    /// Opens the service control manager database; a null handle on
    /// failure.
    pub fn OpenSCManagerW(
        machine_name: *const u16,
        database_name: *const u16,
        access: u32,
    ) -> *mut c_void;

    /// Opens a service under a manager handle; a null handle on failure.
    pub fn OpenServiceW(
        manager: *mut c_void,
        service_name: *const u16,
        access: u32,
    ) -> *mut c_void;

    /// Releases a service or manager handle.
    pub fn CloseServiceHandle(handle: *mut c_void) -> i32;

    /// Starts an opened service with no arguments; nonzero on success.
    pub fn StartServiceW(service: *mut c_void, num_args: u32, args: *const *mut u16) -> i32;

    /// Connects the process to the SCM dispatcher and runs the table's
    /// service mains; it blocks until every one of them returns.
    pub fn StartServiceCtrlDispatcherW(table: *const SERVICE_TABLE_ENTRYW) -> i32;

    /// Registers the control handler for a service; the return value is
    /// the status handle [`SetServiceStatus`] needs.
    pub fn RegisterServiceCtrlHandlerW(
        service_name: *const u16,
        handler: HANDLER_ROUTINE,
    ) -> *mut c_void;

    /// Reports the service's current status.
    pub fn SetServiceStatus(status: *mut c_void, status_info: *const SERVICE_STATUS) -> i32;
}

/// A NUL-terminated wide encoding, the shape every `W` call takes.
pub fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text).encode_wide().chain([0]).collect()
}

/// Whether a service is registered under `name` — the existence check the
/// client's mode detection and the installer's stack guard both run. The
/// query opens the service with [`SERVICE_QUERY_STATUS`]: opening it with
/// zero access rights was denied (ERROR_ACCESS_DENIED) on current Windows
/// builds, which made every existence check answer false — the client never
/// saw the installed service and never left portable mode. A null handle —
/// manager unreachable, service absent, anything — answers false; the check
/// never fails the caller.
pub fn service_exists(name: &str) -> bool {
    let name = wide(name);
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return false;
        }
        let handle = OpenServiceW(manager, name.as_ptr(), SERVICE_QUERY_STATUS);
        let exists = !handle.is_null();
        if exists {
            CloseServiceHandle(handle);
        }
        CloseServiceHandle(manager);
        exists
    }
}

// ---------------------------------------------------------------------------
// Service registration: the installer's half of the service API.
// ---------------------------------------------------------------------------

/// Connect right that lets a caller create services in the manager.
pub const SC_MANAGER_CREATE_SERVICE: u32 = 0x0002;
/// The right to change a service's configuration.
pub const SERVICE_CHANGE_CONFIG: u32 = 0x0002;
/// The right to stop the service.
pub const SERVICE_STOP: u32 = 0x0020;
/// The right to delete the service registration.
pub const DELETE: u32 = 0x0001_0000;

/// The service starts automatically with the system.
pub const SERVICE_AUTO_START: u32 = 0x0002;
/// The normal error control: a failed start is logged and the boot continues.
pub const SERVICE_ERROR_NORMAL: u32 = 0x0000_0001;

/// The info level that carries the failure-actions record.
pub const SERVICE_CONFIG_FAILURE_ACTIONS: u32 = 0x0000_0002;
/// The action type that restarts the service after a failure.
pub const SC_ACTION_RESTART: u32 = 0x0000_0001;

/// One recovery action: the SCM performs it after a service failure. The
/// Win32 fields are `Type` and `Delay`.
#[repr(C)]
pub struct SC_ACTION {
    pub r#type: u32,
    /// The delay in milliseconds before the action.
    pub delay: u32,
}

/// The crash-recovery record: the actions and the window they count in.
#[repr(C)]
pub struct SERVICE_FAILURE_ACTIONS {
    pub dw_flag: u32,
    /// The seconds after which the failure counter resets.
    pub dw_reset_period: u32,
    pub lp_reboot_msg: *mut u16,
    pub lp_command: *mut u16,
    pub c_actions: u32,
    pub lpsa: *const SC_ACTION,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    /// Creates a service registration under a manager handle; a null handle
    /// on failure. `lpServiceStartName` carries the account the service
    /// runs as — a virtual service account name resolves on its own.
    #[allow(clippy::too_many_arguments)]
    pub fn CreateServiceW(
        manager: *mut c_void,
        service_name: *const u16,
        display_name: *const u16,
        access: u32,
        service_type: u32,
        start_type: u32,
        error_control: u32,
        binary_path: *const u16,
        load_order_group: *const u16,
        tag_id: *mut u32,
        dependencies: *const u16,
        service_start_name: *const u16,
        password: *const u16,
    ) -> *mut c_void;

    /// Writes a service's extended configuration — the failure-actions
    /// record at [`SERVICE_CONFIG_FAILURE_ACTIONS`].
    pub fn ChangeServiceConfig2W(
        service: *mut c_void,
        info_level: u32,
        buffer: *const c_void,
    ) -> i32;

    /// Sends a control code to the service; the buffer receives the status
    /// the service reported before the control.
    pub fn ControlService(
        service: *mut c_void,
        control: u32,
        status: *mut SERVICE_STATUS,
    ) -> i32;

    /// Writes the service's current status into the caller's buffer.
    pub fn QueryServiceStatus(service: *mut c_void, status: *mut SERVICE_STATUS) -> i32;

    /// Removes a stopped service's registration; the handle closes
    /// afterwards.
    pub fn DeleteService(service: *mut c_void) -> i32;
}

// ---------------------------------------------------------------------------
// Security descriptors: the ACL calls the installer locks the data directory
// down with. Hand-written for the same reason as everything above.
// ---------------------------------------------------------------------------

/// The object type every file or folder path uses here.
pub const SE_FILE_OBJECT: u32 = 0x0000_0001;
/// The discretionary ACL is the part being written.
pub const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
/// The object stops inheriting new ACL entries from its parent. This is the
/// high bit; a wrong value here is silently ignored and the object keeps
/// inheriting, so the regression test reads the protection bit back.
pub const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
/// The control bit inside a descriptor that marks its DACL protected.
pub const SE_DACL_PROTECTED: u16 = 0x1000;
/// The SDDL revision the converter takes.
pub const SDDL_REVISION_1: u32 = 0x0000_0001;

#[link(name = "advapi32")]
unsafe extern "system" {
    /// Resolves an account name — a local user or a virtual service account —
    /// to its SID. Every out-parameter must point at real memory: a null
    /// domain or use buffer faults inside the security DLL on current
    /// Windows, even though the docs say those may be null.
    pub fn LookupAccountNameW(
        system_name: *const u16,
        account_name: *const u16,
        sid: *mut c_void,
        cb_sid: *mut u32,
        referenced_domain: *mut u16,
        cb_referenced_domain: *mut u32,
        use_: *mut u32,
    ) -> i32;

    /// Writes the current user's name; the two-call pattern like above.
    pub fn GetUserNameW(buffer: *mut u16, size: *mut u32) -> i32;

    /// Converts a SID to its string form, the shape SDDL entries take; the
    /// caller frees the result with [`LocalFree`].
    pub fn ConvertSidToStringSidW(sid: *const c_void, string: *mut *mut u16) -> i32;

    /// Converts an SDDL string to a security descriptor; the caller frees the
    /// result with [`LocalFree`].
    pub fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        ignored: *mut u32,
    ) -> i32;

    /// Reads the discretionary ACL out of a security descriptor. The ACL
    /// pointer comes back still owned by the descriptor, so the descriptor
    /// must outlive the caller's use of it.
    pub fn GetSecurityDescriptorDacl(
        descriptor: *const c_void,
        dacl_present: *mut i32,
        dacl: *mut *mut c_void,
        dacl_defaulted: *mut i32,
    ) -> i32;

    /// Writes a security descriptor's DACL to a file or folder object.
    /// Returns a Win32 error code: zero is success, anything else is the
    /// failure reason itself — unlike the BOOL calls above there is no
    /// separate GetLastError to read.
    pub fn SetNamedSecurityInfoW(
        object_name: *mut u16,
        object_type: u32,
        security_information: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;

    /// Reads a file or folder's security descriptor back. The caller frees
    /// the returned descriptor with [`LocalFree`].
    pub fn GetNamedSecurityInfoW(
        object_name: *mut u16,
        object_type: u32,
        security_information: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;

    /// Reads a descriptor's control bits; the protection bit among them is
    /// what marks a DACL as no longer inheriting.
    pub fn GetSecurityDescriptorControl(
        descriptor: *const c_void,
        control: *mut u16,
        revision: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    /// Frees memory the system allocated - SID strings, security descriptors.
    pub fn LocalFree(handle: *mut c_void) -> *mut c_void;
}

#[cfg(test)]
mod tests {
    use super::*;

    // The existence check against the real machine. RpcSs is registered on
    // every Windows machine, so the check must see it; an absent name must
    // answer false. The regression behind it: the check opened the service
    // with zero access rights, which current Windows builds deny
    // (ERROR_ACCESS_DENIED), so every check answered false — the client
    // never saw the installed service and never left portable mode.
    #[test]
    fn the_existence_check_sees_a_registered_service_and_misses_an_absent_one() {
        assert!(service_exists("RpcSs"), "RpcSs is registered everywhere");
        assert!(!service_exists("JustPlan-No-Such-Service"));
    }
}
