//! Portable server startup: the client spawns `justplan-server.exe` from its
//! own folder as a detached process (design D8).
//!
//! No console window, no job object and no console handles: the server keeps
//! serving after the client exits and must not die with the launching
//! terminal. Stopping it is never this module's business — the authenticated
//! shutdown operation is the only clean stop. The readiness wait lives in the
//! connection service, which owns the config and the probe.

use std::path::Path;
use std::process::{Command, Stdio};

/// The server binary that sits next to the client executable.
pub const SERVER_BINARY: &str = "justplan-server.exe";

/// Starts the server from `app_dir` detached. The child handle is dropped on
/// purpose: the server outlives the client, so nothing here ever waits on it
/// or kills it.
pub fn spawn(app_dir: &Path) -> Result<(), String> {
    let exe = app_dir.join(SERVER_BINARY);
    if !exe.is_file() {
        return Err(format!("the server binary {} is missing", exe.display()));
    }

    let mut command = Command::new(&exe);
    command
        .current_dir(app_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        /// A hidden console: the server must not pop a window, and without
        /// an attached console it survives the launching terminal.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let child = command
        .spawn()
        .map_err(|error| format!("could not start {}: {error}", exe.display()))?;
    drop(child);
    Ok(())
}
