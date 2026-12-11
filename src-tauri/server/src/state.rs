//! Process-wide server state: the shared database, the shutdown latch and
//! the deployment mode the shutdown rule depends on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::database::Database;

/// How this process was started. Service mode is owned by the service
/// manager: it refuses the client-requested shutdown, because only the SCM
/// may stop it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Portable,
    Service,
}

/// The one-way shutdown latch. The authenticated shutdown operation flips it
/// and the process owner waits on it, stops the listener (which drains every
/// in-flight connection) and closes the database cleanly.
#[derive(Clone, Default)]
pub struct Shutdown {
    requested: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
}

impl Shutdown {
    pub fn new() -> Self {
        Self::default()
    }

    /// Latches the request; every later [`wait`] returns immediately.
    ///
    /// [`wait`]: Shutdown::wait
    pub fn request(&self) {
        self.requested.store(true, Ordering::Release);
        let (lock, cvar) = &*self.wake;
        drop(lock.lock().unwrap_or_else(|e| e.into_inner()));
        cvar.notify_all();
    }

    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// Blocks until [`request`] has been called.
    ///
    /// [`request`]: Shutdown::request
    pub fn wait(&self) {
        let (lock, cvar) = &*self.wake;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !self.is_requested() {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// What every route shares: the database and the process lifecycle.
pub struct ServerState {
    pub db: Arc<Database>,
    pub shutdown: Shutdown,
    pub mode: Mode,
}

impl ServerState {
    pub fn new(db: Arc<Database>, mode: Mode) -> Self {
        Self::with_shutdown(db, mode, Shutdown::new())
    }

    /// The state with a caller-owned shutdown latch: the service plumbing
    /// hands its control handler the same latch, so a stop request can
    /// arrive while the server is still starting.
    pub fn with_shutdown(db: Arc<Database>, mode: Mode, shutdown: Shutdown) -> Self {
        Self {
            db,
            shutdown,
            mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shutdown_latch_is_one_way_and_wakes_a_waiter() {
        let shutdown = Shutdown::new();
        assert!(!shutdown.is_requested());

        let waiter = {
            let shutdown = shutdown.clone();
            std::thread::spawn(move || shutdown.wait())
        };
        shutdown.request();

        waiter.join().expect("the waiter must wake on request");
        assert!(shutdown.is_requested());
        // A second request is harmless; the latch stays set.
        shutdown.request();
        assert!(shutdown.is_requested());
    }
}
