//! The server's database handle, shared by every request thread.
//!
//! One connection behind a mutex: SQLite serializes writers anyway, the
//! planner is single-user, and one lock keeps a mutation and its revision bump
//! atomic with respect to every other request. Reads take the same lock, so a
//! statement never observes a half-applied transaction from a sibling thread.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use justplan_core::db::{self, DbHandle};
use rusqlite::Connection;

/// The process's database: the only place the server holds a connection.
pub struct Database {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl Database {
    /// Opens (or creates and migrates) the database file at `path`.
    pub fn open_at(path: &Path) -> Result<Self, String> {
        Ok(Self::from_handle(db::open_at(path)?))
    }

    /// Takes ownership of an already opened handle, e.g. from [`startup`].
    ///
    /// [`startup`]: crate::startup
    pub fn from_handle(handle: DbHandle) -> Self {
        Self {
            path: handle.path,
            conn: Mutex::new(handle.conn),
        }
    }

    /// The file the server serves; the client reports it in the database
    /// info operation.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `work` under the connection lock. The closure returns the same
    /// `Result` the domain operation produced; nothing here inspects it.
    pub fn with<T>(&self, work: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        work(&self.lock())
    }

    /// Folds the write-ahead log back into the database file. Called once on
    /// a clean shutdown, after every request thread has drained.
    pub fn checkpoint(&self) -> Result<(), String> {
        self.with(|conn| {
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .map_err(|error| format!("could not checkpoint the database: {error}"))
        })
    }

    /// A poisoned lock only means a previous request panicked; the connection
    /// itself is still usable, so the next request takes it rather than
    /// failing the whole server.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|error| error.into_inner())
    }
}
