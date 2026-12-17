//! Runtime-only agent attention signals: qualifying unattended transitions
//! are counted per owning project, emitted as `agent-attention` and cleared
//! according to window focus and the active board view. Nothing here is
//! persisted; the tracker lives for the process lifetime and resets on
//! integration off or database switch.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use justplan_protocol::{AgentMappingDto, AgentStatusDto};

use crate::opencode::client::EventFrame;
use crate::revision_poll::SyncMode;

/// The event name the frontend listens on for attention snapshots.
pub(crate) const AGENT_ATTENTION: &str = "agent-attention";

/// The runtime attention snapshot the frontend reads on mount.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentAttentionSnapshotDto {
    /// Non-zero counts keyed by project id as a JSON object, sorted.
    pub counts: BTreeMap<String, u32>,
    pub total: u32,
}

/// The payload of one `agent-attention` event. `chime` means a qualifying
/// attention transition occurred, not that a count changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentAttentionEvent {
    pub counts: BTreeMap<String, u32>,
    pub total: u32,
    pub chime: bool,
}

/// Where attention events are delivered: the Tauri event bus in production,
/// a recorder in tests.
pub(crate) trait AttentionSink: Send + Sync {
    fn emit(&self, event: &AgentAttentionEvent);
}

/// The production sink: emits [`AGENT_ATTENTION`] on the Tauri event bus.
pub(crate) struct AppAttentionSink(pub(crate) AppHandle);

impl AttentionSink for AppAttentionSink {
    fn emit(&self, event: &AgentAttentionEvent) {
        if let Err(error) = self.0.emit(AGENT_ATTENTION, event.clone()) {
            eprintln!("agent_attention: could not emit {AGENT_ATTENTION}: {error}");
        }
    }
}

/// One mapped task's recorded state: the dedupe baseline for live frames and
/// snapshots.
#[derive(Clone, Debug, Default)]
struct ObservedTask {
    session_id: String,
    outcome: Option<String>,
    permission_ids: HashSet<String>,
    pending_question: bool,
}

#[derive(Debug)]
struct Inner {
    counts: HashMap<i64, u32>,
    observed: HashMap<i64, ObservedTask>,
    suppressed_sessions: HashSet<String>,
    active_project: Option<i64>,
    board_visible: bool,
    focused: bool,
    questions_baselined: bool,
}

impl Inner {
    fn new() -> Self {
        Self {
            counts: HashMap::new(),
            observed: HashMap::new(),
            suppressed_sessions: HashSet::new(),
            active_project: None,
            board_visible: false,
            // The app opens focused.
            focused: true,
            questions_baselined: false,
        }
    }

    fn snapshot(&self) -> AgentAttentionSnapshotDto {
        let counts: BTreeMap<String, u32> = self
            .counts
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(project_id, count)| (project_id.to_string(), *count))
            .collect();
        let total = counts.values().sum();
        AgentAttentionSnapshotDto { counts, total }
    }

    fn event(&self, chime: bool) -> AgentAttentionEvent {
        let snapshot = self.snapshot();
        AgentAttentionEvent {
            counts: snapshot.counts,
            total: snapshot.total,
            chime,
        }
    }

    /// The observation for a live session frame: a frame of a different
    /// session replaces the outcome and waiting markers first; the task-level
    /// pending-question flag survives the replacement.
    fn observe_mut(&mut self, task_id: i64, session_id: &str) -> &mut ObservedTask {
        let same_session = self
            .observed
            .get(&task_id)
            .map(|observed| observed.session_id == session_id)
            .unwrap_or(false);
        if !same_session {
            let pending_question = self
                .observed
                .get(&task_id)
                .map(|observed| observed.pending_question)
                .unwrap_or(false);
            self.observed.insert(
                task_id,
                ObservedTask {
                    session_id: session_id.to_string(),
                    outcome: None,
                    permission_ids: HashSet::new(),
                    pending_question,
                },
            );
        }
        self.observed.get_mut(&task_id).expect("observation was just ensured")
    }

    /// Removes a project's count, reporting whether it had one.
    fn take_count(&mut self, project_id: i64) -> bool {
        self.counts.remove(&project_id).unwrap_or(0) > 0
    }

    /// A qualifying transition: adds one to the owning project unless the
    /// focused active board is displaying it (then it is seen immediately).
    /// Always emits a chime event.
    fn qualify(&mut self, project_id: i64) -> AgentAttentionEvent {
        let seen_immediately =
            self.focused && self.board_visible && self.active_project == Some(project_id);
        if !seen_immediately {
            let count = self.counts.entry(project_id).or_insert(0);
            *count = count.saturating_add(1);
        }
        self.event(true)
    }
}

pub(crate) struct AttentionTracker {
    inner: Mutex<Inner>,
    sink: Arc<dyn AttentionSink>,
}

impl AttentionTracker {
    pub(crate) fn new(sink: Arc<dyn AttentionSink>) -> Self {
        Self {
            inner: Mutex::new(Inner::new()),
            sink,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit(&self, event: Option<AgentAttentionEvent>) {
        if let Some(event) = event {
            self.sink.emit(&event);
        }
    }

    fn emit_many(&self, events: Vec<AgentAttentionEvent>) {
        for event in events {
            self.sink.emit(&event);
        }
    }

    pub(crate) fn snapshot(&self) -> AgentAttentionSnapshotDto {
        self.lock().snapshot()
    }

    /// Applies one live stream frame of a mapped session.
    pub(crate) fn apply_frame(&self, mapping: &AgentMappingDto, frame: &EventFrame) {
        let session_id = frame
            .data
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|session| !session.is_empty())
            .unwrap_or(mapping.session_id.as_str())
            .to_string();

        let event = {
            let mut inner = self.lock();
            let qualifies = match frame.event_type.as_str() {
                "session.execution.started" => {
                    let observed = inner.observe_mut(mapping.task_id, &session_id);
                    observed.outcome = None;
                    observed.permission_ids.clear();
                    false
                }
                "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted" => {
                    let outcome = frame
                        .event_type
                        .strip_prefix("session.execution.")
                        .expect("matched execution event");
                    let repeated = {
                        let observed = inner.observe_mut(mapping.task_id, &session_id);
                        if observed.outcome.as_deref() == Some(outcome) {
                            true
                        } else {
                            observed.outcome = Some(outcome.to_string());
                            false
                        }
                    };
                    if repeated {
                        false
                    } else if outcome == "interrupted"
                        && inner.suppressed_sessions.remove(&session_id)
                    {
                        false
                    } else {
                        true
                    }
                }
                "permission.asked" => {
                    let request_id = frame.data.get("id").and_then(Value::as_str);
                    match request_id {
                        Some(request_id) => {
                            let observed = inner.observe_mut(mapping.task_id, &session_id);
                            let was_empty = observed.permission_ids.is_empty();
                            observed.permission_ids.insert(request_id.to_string());
                            was_empty
                        }
                        None => false,
                    }
                }
                "permission.replied" => {
                    let request_id = frame
                        .data
                        .get("requestID")
                        .or_else(|| frame.data.get("id"))
                        .and_then(Value::as_str);
                    if let Some(request_id) = request_id {
                        if let Some(observed) = inner.observed.get_mut(&mapping.task_id) {
                            if observed.session_id == session_id {
                                observed.permission_ids.remove(request_id);
                            }
                        }
                    }
                    false
                }
                _ => false,
            };
            if qualifies {
                Some(inner.qualify(mapping.project_id))
            } else {
                None
            }
        };
        self.emit(event);
    }

    /// Baselines observations silently from resolved status snapshots
    /// (startup and reconnect resyncs never notify).
    pub(crate) fn apply_snapshots(&self, statuses: &[AgentStatusDto]) {
        let mut inner = self.lock();
        let mut next = HashMap::with_capacity(statuses.len());
        for status in statuses {
            next.insert(
                status.task_id,
                ObservedTask {
                    session_id: status.session_id.clone(),
                    outcome: status.outcome.clone(),
                    permission_ids: status
                        .permissions
                        .iter()
                        .map(|permission| permission.id.clone())
                        .collect(),
                    pending_question: status.pending_question,
                },
            );
        }
        inner.observed = next;
        // The status rows carry the database pending-ask state: the ask
        // baseline exists now.
        inner.questions_baselined = true;
    }

    /// Applies one revision-poll sync round. Baseline and resync rounds only
    /// record pending ask state; a live round diffs newly pending mapped tasks
    /// into qualifying ask transitions. Every non-steady round prunes counts
    /// of projects that no longer exist.
    pub(crate) fn apply_sync(
        &self,
        mode: SyncMode,
        mappings: &[AgentMappingDto],
        pending_tasks: &[i64],
        project_ids: &[i64],
    ) {
        if matches!(mode, SyncMode::None) {
            return;
        }
        let pending: HashSet<i64> = pending_tasks.iter().copied().collect();
        let mapped_ids: HashSet<i64> = mappings.iter().map(|mapping| mapping.task_id).collect();
        let existing_projects: HashSet<i64> = project_ids.iter().copied().collect();

        let events = {
            let mut inner = self.lock();
            let mut events = Vec::new();

            // Drop counts of projects that disappeared (an MCP-driven delete
            // or a database that changed under us).
            let before = inner.counts.len();
            inner.counts.retain(|project_id, _| existing_projects.contains(project_id));
            if inner.counts.len() != before {
                events.push(inner.event(false));
            }

            let baseline = matches!(mode, SyncMode::Baseline | SyncMode::Resync)
                || !inner.questions_baselined;
            let mut qualifying_projects = Vec::new();
            if baseline {
                for mapping in mappings {
                    let is_pending = pending.contains(&mapping.task_id);
                    let same_session = inner
                        .observed
                        .get(&mapping.task_id)
                        .map(|observed| observed.session_id == mapping.session_id)
                        .unwrap_or(false);
                    if same_session {
                        if let Some(observed) = inner.observed.get_mut(&mapping.task_id) {
                            observed.pending_question = is_pending;
                        }
                    } else {
                        inner.observed.insert(
                            mapping.task_id,
                            ObservedTask {
                                session_id: mapping.session_id.clone(),
                                outcome: None,
                                permission_ids: HashSet::new(),
                                pending_question: is_pending,
                            },
                        );
                    }
                }
                inner.questions_baselined = true;
            } else {
                for mapping in mappings {
                    let is_pending = pending.contains(&mapping.task_id);
                    let same_session = inner
                        .observed
                        .get(&mapping.task_id)
                        .map(|observed| observed.session_id == mapping.session_id)
                        .unwrap_or(false);
                    if !same_session {
                        let prior_pending = inner
                            .observed
                            .get(&mapping.task_id)
                            .map(|observed| observed.pending_question)
                            .unwrap_or(false);
                        inner.observed.insert(
                            mapping.task_id,
                            ObservedTask {
                                session_id: mapping.session_id.clone(),
                                outcome: None,
                                permission_ids: HashSet::new(),
                                pending_question: prior_pending,
                            },
                        );
                    }
                    let changed_to_pending = {
                        let observed = inner
                            .observed
                            .get_mut(&mapping.task_id)
                            .expect("observation was just ensured");
                        if observed.pending_question != is_pending {
                            observed.pending_question = is_pending;
                            is_pending
                        } else {
                            false
                        }
                    };
                    if changed_to_pending {
                        qualifying_projects.push(mapping.project_id);
                    }
                }
            }

            // Observations only exist for mapped tasks.
            inner
                .observed
                .retain(|task_id, _| mapped_ids.contains(task_id));

            for project_id in qualifying_projects {
                events.push(inner.qualify(project_id));
            }
            events
        };
        self.emit_many(events);
    }

    /// Reports the frontend's current active project and whether its board is
    /// the visible view. With the window focused and the board visible, the
    /// active project's count clears immediately.
    pub(crate) fn set_view(&self, active_project: Option<i64>, board_visible: bool) {
        let event = {
            let mut inner = self.lock();
            inner.active_project = active_project;
            inner.board_visible = board_visible;
            if inner.focused && board_visible {
                match active_project {
                    Some(project_id) if inner.take_count(project_id) => Some(inner.event(false)),
                    _ => None,
                }
            } else {
                None
            }
        };
        self.emit(event);
    }

    /// Focus gained clears only the active project's count; focus lost only
    /// changes the flag, so unfocused events accumulate for every project.
    pub(crate) fn set_focused(&self, focused: bool) {
        let event = {
            let mut inner = self.lock();
            inner.focused = focused;
            if focused {
                let active = inner.active_project;
                match active {
                    Some(project_id) if inner.take_count(project_id) => Some(inner.event(false)),
                    _ => None,
                }
            } else {
                None
            }
        };
        self.emit(event);
    }

    /// Clears counts, observations and suppressions; leaves focus and view
    /// context in place. Emits a silent snapshot.
    pub(crate) fn reset(&self) {
        let event = {
            let mut inner = self.lock();
            inner.counts.clear();
            inner.observed.clear();
            inner.suppressed_sessions.clear();
            inner.questions_baselined = false;
            inner.event(false)
        };
        self.emit(Some(event));
    }

    /// Drops one project's count, emitting a silent snapshot when it had one.
    pub(crate) fn drop_project(&self, project_id: i64) {
        let event = {
            let mut inner = self.lock();
            if inner.take_count(project_id) {
                Some(inner.event(false))
            } else {
                None
            }
        };
        self.emit(event);
    }

    /// Marks a session whose next interrupted transition must stay silent
    /// (the user's STOP or an application-initiated delete cleanup).
    pub(crate) fn suppress_session(&self, session_id: &str) {
        let mut inner = self.lock();
        inner.suppressed_sessions.insert(session_id.to_string());
    }

    /// Marks the task's pending ask question answered: the next ask on the
    /// task is a fresh transition into waiting.
    pub(crate) fn question_answered(&self, task_id: i64) {
        let mut inner = self.lock();
        if let Some(observed) = inner.observed.get_mut(&task_id) {
            observed.pending_question = false;
        }
    }
}

#[cfg(test)]
pub(crate) struct RecordingSink {
    events: Mutex<Vec<AgentAttentionEvent>>,
}

#[cfg(test)]
impl RecordingSink {
    pub(crate) fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn events(&self) -> Vec<AgentAttentionEvent> {
        self.events.lock().unwrap().clone()
    }

    pub(crate) fn take(&self) -> Vec<AgentAttentionEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

#[cfg(test)]
impl AttentionSink for RecordingSink {
    fn emit(&self, event: &AgentAttentionEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn new_tracker() -> (AttentionTracker, Arc<RecordingSink>) {
        let sink = Arc::new(RecordingSink::new());
        (AttentionTracker::new(sink.clone()), sink)
    }

    fn mapping(task_id: i64, project_id: i64, session_id: &str) -> AgentMappingDto {
        AgentMappingDto {
            task_id,
            project_id,
            session_id: session_id.to_string(),
            directory: "C:\\work".to_string(),
            dispatch_status: None,
        }
    }

    fn frame(event_type: &str, session_id: &str, extra: Value) -> EventFrame {
        let mut data = serde_json::Map::new();
        data.insert("sessionID".to_string(), json!(session_id));
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                data.insert(key, value);
            }
        }
        EventFrame {
            id: "evt_1".to_string(),
            event_type: event_type.to_string(),
            data: Value::Object(data),
        }
    }

    fn started(session_id: &str) -> EventFrame {
        frame("session.execution.started", session_id, json!({}))
    }

    fn finished(event_type: &str, session_id: &str) -> EventFrame {
        frame(event_type, session_id, json!({}))
    }

    fn status(task_id: i64, session_id: &str, outcome: Option<&str>, pending: bool) -> AgentStatusDto {
        AgentStatusDto {
            task_id,
            session_id: session_id.to_string(),
            outcome: outcome.map(str::to_string),
            permissions: Vec::new(),
            pending_question: pending,
            error: None,
        }
    }

    #[test]
    fn a_fresh_tracker_has_no_counts() {
        let (tracker, sink) = new_tracker();
        let snapshot = tracker.snapshot();
        assert!(snapshot.counts.is_empty());
        assert_eq!(snapshot.total, 0);
        assert!(sink.events().is_empty());
    }

    #[test]
    fn terminal_outcomes_increment_only_the_owning_project() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");

        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot(), AgentAttentionSnapshotDto {
            counts: BTreeMap::from([("10".to_string(), 1)]),
            total: 1,
        });
        tracker.apply_frame(&b, &finished("session.execution.failed", "ses_b"));
        tracker.apply_frame(&a, &finished("session.execution.interrupted", "ses_a"));
        assert_eq!(
            tracker.snapshot(),
            AgentAttentionSnapshotDto {
                counts: BTreeMap::from([("10".to_string(), 2), ("20".to_string(), 1)]),
                total: 3,
            }
        );
        let events = sink.events();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|event| event.chime));
        assert_eq!(events.last().unwrap().total, 3);
    }

    #[test]
    fn repeated_frames_do_not_double_count_or_chime() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let mapping = mapping(1, 10, "ses_1");
        tracker.apply_frame(&mapping, &started("ses_1"));
        assert!(sink.events().is_empty());
        tracker.apply_frame(&mapping, &finished("session.execution.succeeded", "ses_1"));
        assert_eq!(sink.events().len(), 1);
        tracker.apply_frame(&mapping, &finished("session.execution.succeeded", "ses_1"));
        assert_eq!(sink.events().len(), 1);
        assert_eq!(tracker.snapshot().total, 1);
    }

    #[test]
    fn a_new_session_after_an_old_succeeded_one_counts_again() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let dict = mapping(1, 10, "ses_1");
        tracker.apply_frame(&dict, &finished("session.execution.succeeded", "ses_1"));
        assert_eq!(tracker.snapshot().total, 1);

        let next = mapping(1, 10, "ses_2");
        tracker.apply_frame(&next, &started("ses_2"));
        tracker.apply_frame(&next, &finished("session.execution.succeeded", "ses_2"));
        assert_eq!(tracker.snapshot().total, 2);
        assert_eq!(sink.events().len(), 2);
    }

    #[test]
    fn permission_entry_counts_once_until_cleared_and_requested_again() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let dict = mapping(1, 10, "ses_1");
        tracker.apply_frame(&dict, &started("ses_1"));

        tracker.apply_frame(
            &dict,
            &frame("permission.asked", "ses_1", json!({ "id": "per_1" })),
        );
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);

        // Another request while already waiting adds nothing.
        tracker.apply_frame(
            &dict,
            &frame("permission.asked", "ses_1", json!({ "id": "per_2" })),
        );
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);

        // Clearing the last request leaves waiting without an event; the next
        // entry counts again.
        tracker.apply_frame(
            &dict,
            &frame("permission.replied", "ses_1", json!({ "requestID": "per_1" })),
        );
        tracker.apply_frame(
            &dict,
            &frame("permission.replied", "ses_1", json!({ "requestID": "per_2" })),
        );
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);

        tracker.apply_frame(
            &dict,
            &frame("permission.asked", "ses_1", json!({ "id": "per_3" })),
        );
        assert_eq!(tracker.snapshot().total, 2);
        assert_eq!(sink.events().len(), 2);
    }

    #[test]
    fn snapshots_baseline_silently_and_dedupe_later_frames() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let dict = mapping(1, 10, "ses_1");
        tracker.apply_snapshots(&[status(1, "ses_1", Some("succeeded"), false)]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A repeated terminal frame for the recorded session stays silent.
        tracker.apply_frame(&dict, &finished("session.execution.succeeded", "ses_1"));
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A startup baseline with waiting permission/ask also stays silent.
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        tracker.apply_snapshots(&[
            status(1, "ses_1", None, true),
            AgentStatusDto {
                task_id: 2,
                session_id: "ses_2".to_string(),
                outcome: None,
                permissions: vec![justplan_protocol::AgentPermissionDto {
                    id: "per_1".to_string(),
                    action: "bash".to_string(),
                    resources: vec!["ls".to_string()],
                    message: None,
                }],
                pending_question: false,
                error: None,
            },
        ]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // Repeating the recorded waiting permission adds nothing.
        tracker.apply_frame(
            &mapping(2, 20, "ses_2"),
            &frame("permission.asked", "ses_2", json!({ "id": "per_1" })),
        );
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());
    }

    fn baseline_sync(tracker: &AttentionTracker, mappings: &[AgentMappingDto], pending: &[i64], projects: &[i64]) {
        tracker.apply_sync(SyncMode::Baseline, mappings, pending, projects);
    }

    #[test]
    fn sync_baseline_is_silent_and_live_new_ask_counts_once() {
        let (tracker, sink) = new_tracker();
        let dict = mapping(1, 10, "ses_1");
        let mapped = [dict.clone()];
        // Startup baseline with an already pending ask: silent.
        baseline_sync(&tracker, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A live round with no change: silent.
        tracker.apply_sync(SyncMode::Live, &mapped, &[1], &[10]);
        assert!(sink.events().is_empty());

        // Answering clears the flag; a later live ask counts as a new entry.
        tracker.question_answered(1);
        tracker.apply_sync(SyncMode::Live, &mapped, &[], &[10]);
        assert_eq!(tracker.snapshot().total, 0);

        tracker.set_focused(false);
        tracker.apply_sync(SyncMode::Live, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);
        assert!(sink.events()[0].chime);

        // A second pending ask on the same task while pending adds nothing.
        tracker.apply_sync(SyncMode::Live, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);
    }

    #[test]
    fn live_ask_on_fresh_observation_counts_but_unmapped_ignored() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let mapped = [mapping(1, 10, "ses_1")];
        baseline_sync(&tracker, &mapped, &[], &[10]);
        // Pending ask for task 2 has no mapping: ignored.
        tracker.apply_sync(SyncMode::Live, &mapped, &[2], &[10]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A newly seen mapped task with a pending ask enters waiting live.
        tracker.apply_sync(SyncMode::Live, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);
    }

    #[test]
    fn sync_resync_baselines_silently_even_if_observed_was_behind() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let mapped = [mapping(1, 10, "ses_1")];
        baseline_sync(&tracker, &mapped, &[], &[10]);
        tracker.apply_sync(SyncMode::Resync, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());
    }

    #[test]
    fn sync_prunes_counts_of_deleted_projects_silently() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");
        tracker.apply_sync(SyncMode::Baseline, &[a.clone(), b.clone()], &[], &[10, 20]);
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        tracker.apply_frame(&b, &finished("session.execution.succeeded", "ses_b"));
        assert_eq!(tracker.snapshot().total, 2);
        sink.take();

        // Project 10 disappeared while the sync read the new project list.
        tracker.apply_sync(SyncMode::Live, &[b], &[], &[20]);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get("20"), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(!events[0].chime);
        assert_eq!(events[0].total, 1);
    }

    #[test]
    fn focused_active_board_sees_events_immediately_but_still_chimes() {
        let (tracker, sink) = new_tracker();
        tracker.set_view(Some(10), true);
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");

        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot().total, 0);
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(events[0].chime);
        assert_eq!(events[0].total, 0);

        // Another project still increments.
        tracker.apply_frame(&b, &finished("session.execution.succeeded", "ses_b"));
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 2);
    }

    #[test]
    fn settings_view_and_unfocused_window_accumulate_active_project() {
        let (tracker, sink) = new_tracker();
        let a = mapping(1, 10, "ses_a");
        tracker.set_view(Some(10), false);
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot().total, 1);

        tracker.set_focused(false);
        tracker.set_view(Some(10), true);
        tracker.apply_frame(&a, &finished("session.execution.failed", "ses_a"));
        assert_eq!(tracker.snapshot().total, 2);
        assert_eq!(sink.events().len(), 2);
        assert!(sink.events().iter().all(|event| event.chime));
    }

    #[test]
    fn focusing_clears_only_the_active_project() {
        let (tracker, sink) = new_tracker();
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");
        tracker.set_focused(false);
        tracker.set_view(Some(10), true);
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        tracker.apply_frame(&b, &finished("session.execution.succeeded", "ses_b"));
        assert_eq!(tracker.snapshot().total, 2);
        sink.take();

        tracker.set_focused(true);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get("20"), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(!events[0].chime);
    }

    #[test]
    fn selecting_another_board_while_focused_clears_that_project() {
        let (tracker, sink) = new_tracker();
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");
        tracker.set_focused(false);
        tracker.set_view(Some(10), true);
        tracker.apply_frame(&b, &finished("session.execution.succeeded", "ses_b"));
        tracker.apply_frame(&b, &finished("session.execution.failed", "ses_b"));
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot().total, 3);
        tracker.set_focused(true);
        // Focus cleared active project 10 (one count).
        assert_eq!(tracker.snapshot().total, 2);
        sink.take();

        tracker.set_view(Some(20), true);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.total, 0);
        assert!(snapshot.counts.is_empty());
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(!events[0].chime);
    }

    #[test]
    fn suppress_session_silences_only_the_next_interrupt() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let a = mapping(1, 10, "ses_a");
        tracker.apply_frame(&a, &started("ses_a"));
        tracker.suppress_session("ses_a");
        tracker.apply_frame(&a, &finished("session.execution.interrupted", "ses_a"));
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());

        // A service-initiated interruption later still counts.
        let b = mapping(2, 20, "ses_b");
        tracker.apply_frame(&b, &started("ses_b"));
        tracker.apply_frame(&b, &finished("session.execution.interrupted", "ses_b"));
        assert_eq!(tracker.snapshot().total, 1);
        assert_eq!(sink.events().len(), 1);
    }

    #[test]
    fn reset_clears_everything_silently_and_keeps_view_context() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let a = mapping(1, 10, "ses_a");
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot().total, 1);
        sink.take();

        tracker.reset();
        assert_eq!(tracker.snapshot().total, 0);
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(!events[0].chime);
        assert_eq!(events[0].total, 0);

        // A duplicate frame after reset has no observation and counts again,
        // while the baseline flag was cleared.
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        assert_eq!(tracker.snapshot().total, 1);
        assert!(sink.events().last().unwrap().chime);
    }

    #[test]
    fn reset_requires_a_fresh_silent_ask_baseline() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let mapped = [mapping(1, 10, "ses_1")];
        baseline_sync(&tracker, &mapped, &[], &[10]);
        tracker.reset();
        sink.take();

        // A pending ask already present after a database switch is baselined
        // silently by the next successful sync, even in live mode.
        tracker.apply_sync(SyncMode::Live, &mapped, &[1], &[10]);
        assert_eq!(tracker.snapshot().total, 0);
        assert!(sink.events().is_empty());
    }

    #[test]
    fn deleting_a_project_drops_only_its_counts() {
        let (tracker, sink) = new_tracker();
        tracker.set_focused(false);
        let a = mapping(1, 10, "ses_a");
        let b = mapping(2, 20, "ses_b");
        tracker.apply_frame(&a, &finished("session.execution.succeeded", "ses_a"));
        tracker.apply_frame(&a, &finished("session.execution.failed", "ses_a"));
        tracker.apply_frame(&b, &finished("session.execution.succeeded", "ses_b"));
        sink.take();

        tracker.drop_project(10);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.counts.get("20"), Some(&1));
        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert!(!events[0].chime);
        assert_eq!(events[0].total, 1);

        // Dropping a project without a count emits nothing.
        sink.take();
        tracker.drop_project(999);
        assert!(sink.events().is_empty());
    }
}
