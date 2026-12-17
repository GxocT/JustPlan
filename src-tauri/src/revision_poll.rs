//! Change notification (design D6): poll the server's revision and re-emit
//! the existing frontend event when data changed elsewhere — an agent via
//! MCP, or a second client instance — and when the server reconnects after
//! an outage, refreshing the visible data (spec: automatic reconnect). The
//! client holds no planner data of its own, so the event is the whole
//! mechanism: the frontend re-reads everything through the commands,
//! exactly as it does for in-process changes today.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tauri::{AppHandle, Emitter};

use crate::server_client::ServerClient;

/// The event name the frontend listens on; the payload invalidates caches,
/// it never mutates frontend state directly.
pub(crate) const CHANGED_EVENT: &str = "mcp:changed";

/// How often the revision is polled.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// What one poll round learned about the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Round {
    /// The revision read failed: the server is unreachable.
    Unreachable,
    /// The first successful read: the baseline is set, nothing to reload.
    Baseline,
    /// The revision is unchanged: nothing to do.
    Unchanged,
    /// The revision advanced, or dropped below the baseline because the
    /// server restarted on a different database: reload everything.
    Reload,
}

/// How one successful poll round feeds the attention sync: the first read
/// baselines, a connected revision advance is live, the first success after
/// an outage resyncs, and steady-state rounds do nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncMode {
    None,
    Baseline,
    Live,
    Resync,
}

/// Classifies the sync mode of a poll round. `was_down` is the outage flag
/// before this round; unreachable rounds are not successful and yield `None`.
pub(crate) fn sync_mode(round: &Round, was_down: bool) -> Option<SyncMode> {
    match round {
        Round::Unreachable => None,
        Round::Baseline => Some(SyncMode::Baseline),
        Round::Reload if was_down => Some(SyncMode::Resync),
        Round::Reload => Some(SyncMode::Live),
        Round::Unchanged if was_down => Some(SyncMode::Resync),
        Round::Unchanged => Some(SyncMode::None),
    }
}

/// One poll round: read the server's revision and classify it against the
/// last seen one. Returns the new baseline and what the round learned. The
/// first observation only baselines — the UI reads fresh data when it opens.
/// A failed read is not a change — the connection state already reports the
/// outage — and the baseline stays so the reconnect is recognised.
pub(crate) fn poll_once(server: &ServerClient, last: Option<i64>) -> (Option<i64>, Round) {
    let current = match server.call("revision", json!({})) {
        Ok(value) => value.as_i64(),
        Err(_) => return (last, Round::Unreachable),
    };
    let Some(current) = current else {
        return (last, Round::Unreachable);
    };
    match last {
        None => (Some(current), Round::Baseline),
        Some(previous) if current != previous => (Some(current), Round::Reload),
        Some(_) => (Some(current), Round::Unchanged),
    }
}

/// The notify decision of the loop, kept separate so the reconnect rule is
/// testable without a Tauri runtime: an advance or a drop reloads; the
/// first successful round after failed ones is the reconnect and refreshes
/// the visible data once (spec: automatic reconnect); nothing else notifies.
pub(crate) fn should_notify(down: &mut bool, round: &Round) -> bool {
    match round {
        Round::Unreachable => {
            *down = true;
            false
        }
        Round::Reload => {
            *down = false;
            true
        }
        Round::Baseline | Round::Unchanged => {
            let reconnected = *down;
            *down = false;
            reconnected
        }
    }
}

/// The payload the event carries. The revision says nothing about *what*
/// changed, and the frontend only uses the event to invalidate its caches,
/// so the payload keeps the contract's shape without pretending to know the
/// change: `projectId: 0` never matches a real project.
fn changed_payload() -> serde_json::Value {
    json!({ "kind": "project", "projectId": 0 })
}

/// Starts the background poll. The thread runs for the process lifetime —
/// like the connection poll it keeps trying after outages, which is how a
/// restarted server is noticed. An emit failure is logged, not fatal: a
/// lost event only delays the next invalidation, the same trade-off the old
/// MCP handler made.
pub(crate) fn spawn(
    app: AppHandle,
    server: Arc<ServerClient>,
    sync: impl Fn(SyncMode) + Send + Sync + 'static,
) {
    std::thread::Builder::new()
        .name("justplan-revision".to_string())
        .spawn(move || {
            let mut last = None;
            // The previous round could not reach the server; the next
            // successful one is the reconnect.
            let mut down = false;
            loop {
                let (next, round) = poll_once(&server, last);
                last = next;
                let was_down = down;
                if should_notify(&mut down, &round) {
                    if let Err(error) = app.emit(CHANGED_EVENT, changed_payload()) {
                        eprintln!("revision poll: could not emit {CHANGED_EVENT}: {error}");
                    }
                }
                if let Some(mode) = sync_mode(&round, was_down) {
                    if !matches!(mode, SyncMode::None) {
                        sync(mode);
                    }
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        })
        .expect("the revision poll thread must start");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_test_harness::TestServer;

    #[test]
    fn an_unchanged_revision_triggers_no_reload() {
        let server = TestServer::start("revision-unchanged");

        // The first observation only baselines.
        let (last, round) = poll_once(&server.client, None);
        assert_eq!(round, Round::Baseline);
        assert!(last.is_some(), "a running server always reports a revision");

        // Every poll until something changes sees the same revision.
        for _ in 0..3 {
            let (again, round) = poll_once(&server.client, last);
            assert_eq!(round, Round::Unchanged);
            assert_eq!(again, last);
        }
    }

    #[test]
    fn a_change_made_elsewhere_reaches_the_client_without_a_restart() {
        let server = TestServer::start("revision-change");
        let (last, _) = poll_once(&server.client, None);

        // The agent's mutation, written straight into the server's database
        // the way an MCP call from another process does: this client never
        // sees the call, only its revision. Each `with_mutation` bumps the
        // revision exactly as the server's own operations do.
        let db_path = server.dir.join("data").join(justplan_core::db::DB_FILE_NAME);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let project = justplan_core::revision::with_mutation(&conn, |conn| {
            justplan_core::projects::add_project(conn, "Garden")
        })
        .unwrap();
        justplan_core::revision::with_mutation(&conn, |conn| {
            justplan_core::tasks::add_task(conn, project.id, "propose", "Water", "The roses", &[])
        })
        .unwrap();
        drop(conn);

        // The next poll sees the advance and tells the frontend to reload —
        // no restart, no client-side action.
        let (next, round) = poll_once(&server.client, last);
        assert!(next > last, "{next:?} must be past {last:?}");
        assert_eq!(round, Round::Reload, "a change from elsewhere must surface");
    }

    #[test]
    fn a_restarted_server_with_a_lower_revision_reloads() {
        let server = TestServer::start("revision-restart");
        let (last, _) = poll_once(&server.client, None);

        // A lower revision can only mean the server restarted on a different
        // database; the client must not trust its baseline any more.
        let (next, round) = poll_once(&server.client, Some(last.unwrap() + 10));
        assert!(next < Some(last.unwrap() + 10));
        assert_eq!(round, Round::Reload, "a lower revision reloads everything");
    }

    #[test]
    fn the_reconnect_notifies_once_and_only_once() {
        let mut down = false;
        // A failed round sets the down flag but notifies nothing.
        assert_eq!(round_after(&mut down, Round::Unreachable), false);
        // The next successful round is the reconnect: notify once.
        assert_eq!(round_after(&mut down, Round::Unchanged), true);
        // Steady state: nothing.
        assert_eq!(round_after(&mut down, Round::Unchanged), false);
        // An advance or a drop reloads.
        assert_eq!(round_after(&mut down, Round::Reload), true);
    }

    fn round_after(down: &mut bool, round: Round) -> bool {
        should_notify(down, &round)
    }

    #[test]
    fn sync_modes_classify_baseline_live_resync_and_steady_state() {
        // First successful read: baseline.
        assert_eq!(sync_mode(&Round::Baseline, false), Some(SyncMode::Baseline));
        // Connected revision advance: live.
        assert_eq!(sync_mode(&Round::Reload, false), Some(SyncMode::Live));
        // First success after an outage, whether the anchor moved or not.
        assert_eq!(sync_mode(&Round::Reload, true), Some(SyncMode::Resync));
        assert_eq!(sync_mode(&Round::Unchanged, true), Some(SyncMode::Resync));
        // Steady state and failed reads never sync.
        assert_eq!(sync_mode(&Round::Unchanged, false), Some(SyncMode::None));
        assert_eq!(sync_mode(&Round::Unreachable, false), None);
        assert_eq!(sync_mode(&Round::Unreachable, true), None);
    }

    #[test]
    fn a_revision_advance_classifies_as_live_against_the_real_server() {
        let server = TestServer::start("revision-sync-live");
        let (last, round) = poll_once(&server.client, None);
        assert_eq!(sync_mode(&round, false), Some(SyncMode::Baseline));
        let (last, round) = poll_once(&server.client, last);
        assert_eq!(round, Round::Unchanged);
        assert_eq!(sync_mode(&round, false), Some(SyncMode::None));

        let db_path = server.dir.join("data").join(justplan_core::db::DB_FILE_NAME);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        justplan_core::revision::with_mutation(&conn, |conn| {
            justplan_core::projects::add_project(conn, "Garden")
        })
        .unwrap();
        drop(conn);
        let (_, round) = poll_once(&server.client, last);
        assert_eq!(round, Round::Reload);
        assert_eq!(sync_mode(&round, false), Some(SyncMode::Live));

        // An unreachable round followed by a successful unchanged one is a
        // reconnect resync.
        let mut down = false;
        assert!(!should_notify(&mut down, &Round::Unreachable));
        assert!(down);
        assert_eq!(
            sync_mode(&Round::Unchanged, down),
            Some(SyncMode::Resync)
        );
    }
}