//! Change notification (design D6): poll the server's revision and re-emit
//! the existing frontend event when data changed elsewhere — an agent via
//! MCP, or a second client instance. The client holds no planner data of
//! its own, so the event is the whole mechanism: the frontend re-reads
//! everything through the commands, exactly as it does for in-process
//! changes today.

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

/// One poll round: read the server's revision and classify it against the
/// last seen one. Returns the new baseline and whether the frontend must
/// reload. The first observation only baselines — the UI reads fresh data
/// when it opens. An advance, or a drop (the server restarted on a different
/// database), reloads; an unchanged revision does nothing. A failed read is
/// not a change — the connection state already reports the outage, and the
/// next round tries again.
pub(crate) fn poll_once(server: &ServerClient, last: Option<i64>) -> (Option<i64>, bool) {
    let current = match server.call("revision", json!({})) {
        Ok(value) => value.as_i64(),
        Err(_) => return (last, false),
    };
    let Some(current) = current else {
        return (last, false);
    };
    match last {
        Some(previous) if current > previous => (Some(current), true),
        Some(previous) if current < previous => (Some(current), true),
        _ => (Some(current), false),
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
/// restarted server is noticed (a lower revision reloads everything). An
/// emit failure is logged, not fatal: a lost event only delays the next
/// invalidation, the same trade-off the old MCP handler made.
pub(crate) fn spawn(app: AppHandle, server: Arc<ServerClient>) {
    std::thread::Builder::new()
        .name("justplan-revision".to_string())
        .spawn(move || {
            let mut last = None;
            loop {
                let (next, reload) = poll_once(&server, last);
                last = next;
                if reload {
                    if let Err(error) = app.emit(CHANGED_EVENT, changed_payload()) {
                        eprintln!("revision poll: could not emit {CHANGED_EVENT}: {error}");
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
        let (last, reload) = poll_once(&server.client, None);
        assert!(last.is_some(), "a running server always reports a revision");
        assert!(!reload, "the first observation must not reload");

        // Every poll until something changes sees the same revision.
        for _ in 0..3 {
            let (again, reload) = poll_once(&server.client, last);
            assert_eq!(again, last);
            assert!(!reload, "an unchanged revision must trigger nothing");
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
            justplan_core::tasks::add_task(conn, project.id, "todo", "Water", "The roses")
        })
        .unwrap();
        drop(conn);

        // The next poll sees the advance and tells the frontend to reload —
        // no restart, no client-side action.
        let (next, reload) = poll_once(&server.client, last);
        assert!(next > last, "{next:?} must be past {last:?}");
        assert!(reload, "a change from elsewhere must surface");
    }

    #[test]
    fn a_restarted_server_with_a_lower_revision_reloads() {
        let server = TestServer::start("revision-restart");
        let (last, _) = poll_once(&server.client, None);

        // A lower revision can only mean the server restarted on a different
        // database; the client must not trust its baseline any more.
        let (next, reload) = poll_once(&server.client, Some(last.unwrap() + 10));
        assert!(next < Some(last.unwrap() + 10));
        assert!(reload, "a lower revision must trigger a full reload");
    }
}