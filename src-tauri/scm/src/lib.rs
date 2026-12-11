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

/// The control code that asks the service to stop.
pub const SERVICE_CONTROL_STOP: u32 = 1;
/// The control code the SCM sends when the system shuts down.
pub const SERVICE_CONTROL_SHUTDOWN: u32 = 11;
/// The control code that asks for the current status; it must leave the
/// reported state alone.
pub const SERVICE_CONTROL_INTERROGATE: u32 = 3;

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
