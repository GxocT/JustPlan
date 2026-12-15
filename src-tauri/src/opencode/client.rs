//! Typed OpenCode v2 API calls and the `/api/event` stream handle.
//!
//! Session create/get, prompt send, interrupt, message-history walk and
//! permission list/reply over
//! [`crate::opencode::http`], plus the event handle that owns the SSE
//! connection, re-resolves the service from the registration file on every
//! reconnect and yields raw parsed events plus connection-gap signals.
//! Imports `std` and `serde_json` only.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::opencode::service::{Registration, RegistrationError};

/// One `/api/event` frame: the `{id, type, data}` envelope the service puts
/// on the wire (verified live against v2.5.0). `data` carries the event's
/// properties — `sessionID` on session events, the request on
/// `permission.asked` — and extra envelope fields such as `created` are
/// tolerated and ignored.
#[derive(Debug, PartialEq)]
pub(crate) struct EventFrame {
    /// The frame id (`evt_...`), unique per published event.
    pub id: String,
    /// The event type, e.g. `session.execution.succeeded`. Note: `session.idle`
    /// is declared in the v2 schema but never emitted; execution completion
    /// arrives as `session.execution.*`.
    pub event_type: String,
    /// The event properties; [`Value::Null`] when the frame carries none.
    pub data: Value,
}

/// Why an SSE payload is not a usable event frame.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameError {
    /// The payload is not valid JSON.
    MalformedJson,
    /// The JSON is not an object, or `id` or `type` is missing or not a string.
    MalformedEnvelope,
}

impl EventFrame {
    /// Parses one dispatched SSE payload into the wire envelope. A frame
    /// without `id` or `type` is rejected: without them the event cannot be
    /// identified, logged or filtered.
    pub fn parse(payload: &str) -> Result<Self, FrameError> {
        let value: Value = serde_json::from_str(payload).map_err(|_| FrameError::MalformedJson)?;
        let object = value.as_object().ok_or(FrameError::MalformedEnvelope)?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or(FrameError::MalformedEnvelope)?;
        let event_type = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or(FrameError::MalformedEnvelope)?;
        let data = object.get("data").cloned().unwrap_or(Value::Null);
        Ok(Self {
            id: id.to_string(),
            event_type: event_type.to_string(),
            data,
        })
    }
}

// ---- the typed API ----

/// Why an API call failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ClientError {
    /// The registration could not be resolved or re-read.
    NoRegistration(RegistrationError),
    /// The registration URL is not a dialable `http://host:port`.
    BadUrl,
    /// The service is not reachable: connection refused or timeout.
    Unreachable,
    /// The service answered 401, even after one re-read of the registration.
    Unauthorized,
    /// The service answered a non-2xx status.
    Http(u16),
    /// The answer was not the JSON the call expects.
    Malformed,
}

/// The session state the dispatch flow reads: the id and the execution
/// outcome. A session that has not finished carries no outcome — the
/// service adds it once the run reaches a terminal state (`succeeded`,
/// `failed` or `interrupted`).
#[derive(Debug, PartialEq)]
pub(crate) struct Session {
    pub id: String,
    pub outcome: Option<String>,
}

impl Session {
    /// Reads the session out of a v2.5.0 answer, unwrapping the `data`
    /// envelope the service puts single objects in.
    fn from_reply(reply: &crate::opencode::http::HttpResponse) -> Result<Self, ClientError> {
        let body = reply.json().map_err(|_| ClientError::Malformed)?;
        let session = body.get("data").unwrap_or(&body);
        let id = session
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(ClientError::Malformed)?;
        let outcome = session
            .get("outcome")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(Self {
            id: id.to_string(),
            outcome,
        })
    }
}

/// One authenticated API exchange against the service resolved from
/// `registration_path`. The registration is resolved fresh on every call —
/// a restarted service rotates the port and the password — and a 401
/// re-reads the file once and retries with the fresh credentials.
fn send(
    registration_path: &Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<crate::opencode::http::HttpResponse, ClientError> {
    let registration =
        Registration::load_from(registration_path).map_err(ClientError::NoRegistration)?;
    match exchange(&registration, method, path, body) {
        Ok(reply) => Ok(reply),
        Err(ClientError::Unauthorized) => {
            let fresh =
                Registration::load_from(registration_path).map_err(ClientError::NoRegistration)?;
            exchange(&fresh, method, path, body)
        }
        Err(error) => Err(error),
    }
}

/// One request/response exchange with the resolved service.
fn exchange(
    registration: &Registration,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<crate::opencode::http::HttpResponse, ClientError> {
    let (addr, authority) =
        crate::opencode::service::dial_address(&registration.url).map_err(|_| ClientError::BadUrl)?;
    let mut stream =
        crate::opencode::http::connect(addr).map_err(|_| ClientError::Unreachable)?;
    let auth = format!(
        "Basic {}",
        crate::opencode::service::basic_auth(&registration.password)
    );
    let body_bytes = body.map(|value| serde_json::to_vec(value).expect("serializable value"));
    let mut headers: Vec<(&str, &str)> = vec![
        ("Host", authority.as_str()),
        ("Authorization", auth.as_str()),
        ("Accept", "application/json"),
    ];
    if body_bytes.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    crate::opencode::http::write_request(
        &mut stream,
        method,
        path,
        &headers,
        body_bytes.as_deref(),
    )
    .map_err(|_| ClientError::Unreachable)?;
    let reply = crate::opencode::http::read_response(std::io::BufReader::new(&stream))
        .map_err(map_read_error)?;
    if reply.status == 401 {
        // Surface as the retry signal `send` acts on.
        return Err(ClientError::Unauthorized);
    }
    Ok(reply)
}

/// Maps a transport read failure onto the client vocabulary.
fn map_read_error(error: crate::opencode::http::ReadError) -> ClientError {
    match error {
        crate::opencode::http::ReadError::Io => ClientError::Unreachable,
        _ => ClientError::Malformed,
    }
}

/// Creates a session in `directory` (`POST /api/session` with
/// `{location: {directory}}`, verified live against v2.5.0) and returns
/// its id and — absent — outcome: a fresh session has not run.
pub(crate) fn create_session(
    registration_path: &Path,
    directory: &str,
) -> Result<Session, ClientError> {
    let body = serde_json::json!({ "location": { "directory": directory } });
    let reply = send(registration_path, "POST", "/api/session", Some(&body))?;
    if reply.status != 200 {
        return Err(ClientError::Http(reply.status));
    }
    Session::from_reply(&reply)
}

/// Fetches the authoritative session state (`GET /api/session/{id}`), the
/// resync source after a reconnect or restart: the stream is live-only, so
/// anything missed during a gap is recovered from here.
pub(crate) fn get_session(
    registration_path: &Path,
    id: &str,
) -> Result<Session, ClientError> {
    let reply = send(registration_path, "GET", &format!("/api/session/{id}"), None)?;
    if reply.status != 200 {
        return Err(ClientError::Http(reply.status));
    }
    Session::from_reply(&reply)
}

/// Generates a fresh prompt idempotency id. The service requires message
/// ids to match `^msg_`; the id is the caller's to keep, so a retry of the
/// same prompt carries the same id and the session stores it once.
pub(crate) fn fresh_message_id() -> String {
    use std::hash::{BuildHasher, Hash, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    // A per-process-random hasher mixed with the clock and a counter: the
    // id only needs to be unique across the app's own sends and restarts,
    // not unpredictable.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    nanos.hash(&mut hasher);
    NEXT.fetch_add(1, Ordering::SeqCst).hash(&mut hasher);
    format!("msg_{:016x}", hasher.finish())
}

/// Sends `text` to the session as a user message (`POST
/// /api/session/{id}/prompt`), carrying `message_id` as the idempotency
/// key: the service returns the original item when the same id arrives
/// again, so a retry of the same send is safe.
pub(crate) fn send_prompt(
    registration_path: &Path,
    session_id: &str,
    text: &str,
    message_id: &str,
) -> Result<(), ClientError> {
    let body = serde_json::json!({ "id": message_id, "text": text });
    let reply = send(
        registration_path,
        "POST",
        &format!("/api/session/{session_id}/prompt"),
        Some(&body),
    )?;
    if reply.status != 200 {
        return Err(ClientError::Http(reply.status));
    }
    Ok(())
}

/// Interrupts the session's active run (`POST
/// /api/session/{id}/interrupt`). The service answers `{interrupted:
/// bool}` — whether an execution was actually stopped — which the dispatch
/// layer reads from the event stream, not from this call.
pub(crate) fn interrupt_session(
    registration_path: &Path,
    session_id: &str,
) -> Result<(), ClientError> {
    let reply = send(
        registration_path,
        "POST",
        &format!("/api/session/{session_id}/interrupt"),
        None,
    )?;
    if reply.status != 200 {
        return Err(ClientError::Http(reply.status));
    }
    Ok(())
}

// ---- session message history ----

/// The history page size: the service caps the limit at 200 — verified
/// live against v2.5.0, where larger limits answer 400.
const HISTORY_PAGE_LIMIT: usize = 200;

/// Upper bound on the pagination walk: a service that never ends its
/// cursor cannot hang the backfill; the walk stops at the cap with the
/// messages it collected.
const HISTORY_MAX_PAGES: usize = 100;

/// The side of the conversation a stored message came from. The history
/// bookkeeping types (idle, synthetic, compaction, ...) carry nothing the
/// thread shows and never reach this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionMessageRole {
    User,
    Agent,
}

impl SessionMessageRole {
    /// The stored role of the message — the thread's role vocabulary, the
    /// same strings the `task_messages` rows carry.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SessionMessageRole::User => "user",
            SessionMessageRole::Agent => "agent",
        }
    }
}

/// One message of a session's history, filtered down to what the thread
/// stores: the message id — the backfill's upsert key — the role, the
/// text — for an assistant message the text parts only, reasoning and
/// tool parts are dropped — and the service's creation time in
/// milliseconds.
#[derive(Debug, PartialEq)]
pub(crate) struct SessionMessage {
    pub id: String,
    pub role: SessionMessageRole,
    pub text: String,
    pub created_at: i64,
}

/// Percent-encodes a query value: the pagination cursor is base64 and can
/// carry `+`, `/` and `=`, which would not survive the query unencoded.
fn encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Filters one history item down to a stored message. `None` for the
/// bookkeeping types and for kept types without text; kept items without
/// an id or a creation time are skipped too — the idempotency key and the
/// thread order both need them, and one odd item must not fail the whole
/// backfill. Structural failures (status, envelope) stay errors at the
/// caller.
fn parse_session_message(item: &Value) -> Option<SessionMessage> {
    let message_type = item.get("type").and_then(Value::as_str)?;
    let (role, text) = match message_type {
        "user" => (
            SessionMessageRole::User,
            item.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        "assistant" => {
            let mut texts = Vec::new();
            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                texts.push(text);
                            }
                        }
                    }
                }
            }
            (SessionMessageRole::Agent, texts.join("\n"))
        }
        _ => return None,
    };
    if text.is_empty() {
        return None;
    }
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    let created_at = item
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(Value::as_i64)?;
    Some(SessionMessage {
        id: id.to_string(),
        role,
        text: text.to_string(),
        created_at,
    })
}

/// Fetches the session's message history (`GET /api/session/{id}/message`)
/// in ascending order, following the pagination cursor to the end, and
/// filters every item down to what the thread stores (see
/// [`parse_session_message`]). This is the backfill's authoritative source:
/// the event stream is live-only, so everything the thread shows beyond
/// the live delta comes from here.
pub(crate) fn list_session_messages(
    registration_path: &Path,
    session_id: &str,
) -> Result<Vec<SessionMessage>, ClientError> {
    let mut messages = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..HISTORY_MAX_PAGES {
        let mut path = format!("/api/session/{session_id}/message?limit={HISTORY_PAGE_LIMIT}");
        if let Some(next) = cursor.as_deref() {
            // The cursor encodes the order itself, and the service rejects a
            // cursor combined with `order` (InvalidCursorError: "Cursor
            // cannot be combined with order"), so only the first page names
            // the order — every later page carries the cursor alone.
            path.push_str("&cursor=");
            path.push_str(&encode_query_value(next));
        } else {
            path.push_str("&order=asc");
        }
        let reply = send(registration_path, "GET", &path, None)?;
        if reply.status != 200 {
            return Err(ClientError::Http(reply.status));
        }
        let body = reply.json().map_err(|_| ClientError::Malformed)?;
        let items = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or(ClientError::Malformed)?;
        for item in items {
            if let Some(message) = parse_session_message(item) {
                messages.push(message);
            }
        }
        // The cursor ends only when the service stops offering one; a page
        // that is short of the limit still carries the next anchor.
        cursor = body
            .get("cursor")
            .and_then(|cursor| cursor.get("next"))
            .and_then(Value::as_str)
            .filter(|next| !next.is_empty())
            .map(str::to_string);
        if cursor.is_none() {
            return Ok(messages);
        }
    }
    Ok(messages)
}

// ---- permissions ----

/// A permission request the session is waiting on, as the REST list
/// reports it: the action and the resources it touches, plus the message
/// shown to the user. (`GET /api/session/{id}/permission`.)
#[derive(Debug, PartialEq)]
pub(crate) struct PermissionRequest {
    pub id: String,
    pub session_id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub message: Option<String>,
}

/// The decision sent with a permission reply. The service also knows
/// `always`, which this change deliberately does not offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionDecision {
    Once,
    Reject,
}

impl PermissionDecision {
    fn as_str(self) -> &'static str {
        match self {
            PermissionDecision::Once => "once",
            PermissionDecision::Reject => "reject",
        }
    }
}

/// The outcome of a permission reply. `Applied` means the service took the
/// decision; `Stale` means the request was already resolved elsewhere —
/// treated as an ordinary outcome, not an error (spec: a decision made
/// elsewhere is respected).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PermissionReply {
    Applied,
    Stale,
}

/// Lists the permission requests a session is waiting on (`GET
/// /api/session/{id}/permission`), the resync source for pending approvals
/// after a connection gap.
pub(crate) fn list_permissions(
    registration_path: &Path,
    session_id: &str,
) -> Result<Vec<PermissionRequest>, ClientError> {
    let reply = send(
        registration_path,
        "GET",
        &format!("/api/session/{session_id}/permission"),
        None,
    )?;
    if reply.status != 200 {
        return Err(ClientError::Http(reply.status));
    }
    let body = reply.json().map_err(|_| ClientError::Malformed)?;
    let items = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or(ClientError::Malformed)?;
    items
        .iter()
        .map(|item| {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or(ClientError::Malformed)?;
            let session_id = item
                .get("sessionID")
                .and_then(Value::as_str)
                .ok_or(ClientError::Malformed)?;
            let action = item
                .get("action")
                .and_then(Value::as_str)
                .ok_or(ClientError::Malformed)?;
            let resources = item
                .get("resources")
                .and_then(Value::as_array)
                .map(|array| {
                    array
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let message = item
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok(PermissionRequest {
                id: id.to_string(),
                session_id: session_id.to_string(),
                action: action.to_string(),
                resources,
                message,
            })
        })
        .collect()
}

/// Sends the user's decision for a permission request (`POST
/// /api/session/{id}/permission/{requestID}/reply`). A 404 — the request
/// is already resolved — maps to [`PermissionReply::Stale`], never an
/// error.
pub(crate) fn reply_permission(
    registration_path: &Path,
    session_id: &str,
    request_id: &str,
    decision: PermissionDecision,
) -> Result<PermissionReply, ClientError> {
    let body = serde_json::json!({ "decision": decision.as_str() });
    let reply = send(
        registration_path,
        "POST",
        &format!(
            "/api/session/{session_id}/permission/{request_id}/reply"
        ),
        Some(&body),
    )?;
    match reply.status {
        204 => Ok(PermissionReply::Applied),
        // A 404 carries three error shapes; only a missing permission
        // request means "already resolved", the others stay errors.
        404 => {
            let tag = reply
                .json()
                .ok()
                .and_then(|body| body.get("_tag").and_then(Value::as_str).map(str::to_string));
            if tag.as_deref() == Some("PermissionNotFoundError") {
                Ok(PermissionReply::Stale)
            } else {
                Err(ClientError::Http(404))
            }
        }
        other => Err(ClientError::Http(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::http::{open_stream, SseParser};
    use crate::opencode::service::basic_auth;
    use crate::opencode::testutil::{
        registration_json, status_response, Stub, TempRegistration,
    };
    use std::io::{BufReader, Cursor};

    /// Feeds decoded lines through the SSE parser and collects the frames,
    /// the same pipeline the event handle drives in production.
    fn pipeline(lines: &[&str]) -> Vec<EventFrame> {
        let mut parser = SseParser::new();
        let mut frames = Vec::new();
        for line in lines {
            if let Some(payload) = parser.feed(line) {
                frames.push(EventFrame::parse(&payload).expect("fixture payload"));
            }
        }
        frames
    }

    // ---- the live v2.5.0 capture ----

    #[test]
    fn the_live_server_connected_frame_parses() {
        // Captured byte-for-byte from the live v2.5.0 `/api/event` stream.
        let frame = EventFrame::parse(
            r#"{"id":"evt_25f141d77001KsCkG23F0dPWXz","type":"server.connected","data":{"stream":"3f1e5294-f46c-4876-879b-7aa9d210892f"}}"#,
        )
        .unwrap();
        assert_eq!(frame.id, "evt_25f141d77001KsCkG23F0dPWXz");
        assert_eq!(frame.event_type, "server.connected");
        assert_eq!(
            frame.data["stream"],
            serde_json::json!("3f1e5294-f46c-4876-879b-7aa9d210892f")
        );
    }

    #[test]
    fn the_live_chunked_stream_yields_one_frame_and_no_heartbeats() {
        // The raw response as captured live: chunked, lowercase headers,
        // LF-only line endings inside the chunk data (the 0x82 chunk is the
        // 128-byte data line plus two LFs; 0xd is the heartbeat plus two).
        let raw = concat!(
            "HTTP/1.1 200 OK\r\n",
            "content-type: text/event-stream\r\n",
            "Transfer-Encoding: chunked\r\n",
            "\r\n",
            "82\r\n",
            "data: {\"id\":\"evt_25f141d77001KsCkG23F0dPWXz\",\"type\":\"server.connected\",\"data\":{\"stream\":\"3f1e5294-f46c-4876-879b-7aa9d210892f\"}}\n\n",
            "\r\n",
            "d\r\n",
            ": heartbeat\n\n",
            "\r\n",
            "0\r\n",
            "\r\n",
        );
        let mut stream = open_stream(BufReader::new(Cursor::new(raw.as_bytes()))).unwrap();
        assert_eq!(stream.status, 200);
        let mut parser = SseParser::new();
        let mut frames = Vec::new();
        while let Some(line) = stream.body().read_line().unwrap() {
            if let Some(payload) = parser.feed(&line) {
                frames.push(EventFrame::parse(&payload).unwrap());
            }
        }
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event_type, "server.connected");
    }

    // ---- envelope tolerance ----

    #[test]
    fn extra_envelope_fields_are_tolerated() {
        // Real v2.5.0 execution payloads carry a `created` timestamp.
        let frame = EventFrame::parse(
            r#"{"id":"evt_1","created":1795505568920,"type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#,
        )
        .unwrap();
        assert_eq!(frame.id, "evt_1");
        assert_eq!(frame.event_type, "session.execution.succeeded");
        assert_eq!(frame.data["sessionID"], serde_json::json!("ses_x"));
    }

    #[test]
    fn a_frame_without_data_defaults_to_null() {
        let frame = EventFrame::parse(r#"{"id":"evt_1","type":"global.disposed"}"#).unwrap();
        assert_eq!(frame.data, Value::Null);
    }

    // ---- rejections ----

    #[test]
    fn payloads_that_are_not_event_envelopes_are_rejected() {
        for payload in [
            "[]",
            r#""string""#,
            r#"{"type":"session.idle","data":{}}"#,
            r#"{"id":"evt_1","data":{}}"#,
            r#"{"id":42,"type":"session.idle"}"#,
            r#"{"id":"evt_1","type":42}"#,
        ] {
            let error = EventFrame::parse(payload).unwrap_err();
            assert_ne!(
                error,
                FrameError::MalformedJson,
                "{payload} should at least parse as JSON"
            );
        }
        assert_eq!(
            EventFrame::parse("not json").unwrap_err(),
            FrameError::MalformedJson
        );
    }

    // ---- the events the dispatch pipeline filters on ----

    #[test]
    fn session_execution_frames_carry_the_session_id() {
        // Shapes per the v2 event schema: started/succeeded carry the
        // sessionID, failed adds the error, interrupted the reason.
        let started = EventFrame::parse(
            r#"{"id":"evt_1","type":"session.execution.started","data":{"sessionID":"ses_x"}}"#,
        )
        .unwrap();
        assert_eq!(started.data["sessionID"], serde_json::json!("ses_x"));
        let succeeded = EventFrame::parse(
            r#"{"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#,
        )
        .unwrap();
        assert_eq!(succeeded.data["sessionID"], serde_json::json!("ses_x"));
        let failed = EventFrame::parse(
            r#"{"id":"evt_3","type":"session.execution.failed","data":{"sessionID":"ses_x","error":{"name":"MessageAbortedError"}}}"#,
        )
        .unwrap();
        assert!(failed.data.get("error").is_some());
        let interrupted = EventFrame::parse(
            r#"{"id":"evt_4","type":"session.execution.interrupted","data":{"sessionID":"ses_x","reason":"user"}}"#,
        )
        .unwrap();
        assert_eq!(interrupted.data["reason"], serde_json::json!("user"));
    }

    #[test]
    fn permission_frames_carry_the_request_and_reply() {
        // permission.asked carries the PermissionRequest: its own id, the
        // session it belongs to, the permission and its patterns.
        let asked = EventFrame::parse(
            r#"{"id":"evt_1","type":"permission.asked","data":{"id":"pr_1","sessionID":"ses_x","permission":"bash","patterns":["rm *"],"metadata":{},"always":[]}}"#,
        )
        .unwrap();
        assert_eq!(asked.data["sessionID"], serde_json::json!("ses_x"));
        assert_eq!(asked.data["id"], serde_json::json!("pr_1"));
        let replied = EventFrame::parse(
            r#"{"id":"evt_2","type":"permission.replied","data":{"sessionID":"ses_x","requestID":"pr_1","reply":"once"}}"#,
        )
        .unwrap();
        assert_eq!(replied.data["requestID"], serde_json::json!("pr_1"));
        assert_eq!(replied.data["reply"], serde_json::json!("once"));
    }

    #[test]
    fn heartbeats_between_events_never_reach_the_frames() {
        let frames = pipeline(&[
            r#"data: {"id":"evt_1","type":"session.execution.started","data":{"sessionID":"ses_x"}}"#,
            "",
            ": heartbeat",
            "",
            r#"data: {"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#,
            "",
            ": heartbeat",
            "",
        ]);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].event_type, "session.execution.started");
        assert_eq!(frames[1].event_type, "session.execution.succeeded");
    }

    // ---- the typed API: recorded v2.5.0 answers ----

    /// The recorded `POST /api/session` answer: a fresh session in the
    /// `data` envelope, no outcome (it has not run).
    const CREATED_SESSION: &str = r#"{"data":{"id":"ses_da0e46a46ffeEie2Edk9k5urdm","projectID":"7c1b77c9431c0140523098339213da8d7020b173","cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1796891973052,"updated":1796891973052},"location":{"directory":"C:\\Users\\Name\\AppData\\Local\\Temp"}}}"#;

    /// A recorded v2.5.0 session that finished with `succeeded`, wrapped
    /// in the `data` envelope the single-object answers use.
    const FINISHED_SESSION: &str = r#"{"data":{"id":"ses_da10dbd34ffeOAhwq6iZcwj2aB","projectID":"66e83dbc52d666360c53495f3a9c61e1664023a6","agent":"build","cost":0,"tokens":{"input":227958,"output":20352,"reasoning":90019,"cache":{"read":4258079,"write":0}},"outcome":"succeeded","time":{"created":1796889264946,"updated":1796891493120,"busy":1796891466380,"idle":1796890388499,"viewed":1796890388499},"title":"Apply opencode-agent-dispatch","permissions":[],"location":{"directory":"F:\\Projects\\Rust\\JustPlan"}}}"#;

    #[test]
    fn create_session_sends_the_contract_body_and_reads_the_session() {
        let stub = Stub::start(vec![status_response(200, CREATED_SESSION)]);
        let temp = TempRegistration::new(
            "create-session",
            &registration_json(&stub.url, "pw1"),
        );
        let session = create_session(&temp.path, r"C:\Projects\Test").unwrap();
        assert_eq!(session.id, "ses_da0e46a46ffeEie2Edk9k5urdm");
        assert_eq!(session.outcome, None);
        // The request matches the openapi contract.
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session");
        assert_eq!(
            requests[0].header("Authorization"),
            Some(format!("Basic {}", basic_auth("pw1")).as_str())
        );
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "location": { "directory": r"C:\Projects\Test" } })
        );
        stub.stop();
    }

    #[test]
    fn get_session_reads_the_outcome_from_the_recorded_answer() {
        let stub = Stub::start(vec![status_response(200, FINISHED_SESSION)]);
        let temp = TempRegistration::new(
            "get-session",
            &registration_json(&stub.url, "pw1"),
        );
        let session = get_session(&temp.path, "ses_da10dbd34ffeOAhwq6iZcwj2aB").unwrap();
        assert_eq!(session.id, "ses_da10dbd34ffeOAhwq6iZcwj2aB");
        assert_eq!(session.outcome.as_deref(), Some("succeeded"));
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/api/session/ses_da10dbd34ffeOAhwq6iZcwj2aB");
        assert!(requests[0].body.is_empty());
        stub.stop();
    }

    #[test]
    fn an_unwrapped_session_answer_is_tolerated() {
        // The envelope is the v2.5.0 norm, but a bare session object is
        // accepted too: the id is what matters.
        let stub = Stub::start(vec![status_response(
            200,
            r#"{"id":"ses_bare","outcome":"failed"}"#,
        )]);
        let temp =
            TempRegistration::new("bare-session", &registration_json(&stub.url, "pw"));
        let session = get_session(&temp.path, "ses_bare").unwrap();
        assert_eq!(session.id, "ses_bare");
        assert_eq!(session.outcome.as_deref(), Some("failed"));
        stub.stop();
    }

    #[test]
    fn a_401_rereads_the_registration_and_retries_the_call() {
        let stub = Stub::start(vec![
            status_response(401, ""),
            status_response(200, CREATED_SESSION),
        ]);
        let temp = TempRegistration::new(
            "create-401",
            &registration_json(&stub.url, "pw1"),
        );
        let session = create_session(&temp.path, r"C:\Projects\Test").unwrap();
        assert_eq!(session.id, "ses_da0e46a46ffeEie2Edk9k5urdm");
        assert_eq!(stub.request_count(), 2);
        stub.stop();
    }

    #[test]
    fn a_persistent_401_surfaces_as_unauthorized_after_one_retry() {
        let stub = Stub::start(vec![
            status_response(401, ""),
            status_response(401, ""),
            status_response(200, CREATED_SESSION),
        ]);
        let temp = TempRegistration::new(
            "create-401-persistent",
            &registration_json(&stub.url, "pw1"),
        );
        assert_eq!(
            create_session(&temp.path, r"C:\Projects\Test").unwrap_err(),
            ClientError::Unauthorized
        );
        assert_eq!(stub.request_count(), 2);
        stub.stop();
    }

    #[test]
    fn a_non_200_answer_is_an_http_error() {
        for status in [400u16, 404, 409, 500] {
            let stub = Stub::start(vec![status_response(status, "")]);
            let temp = TempRegistration::new(
                &format!("http-{status}"),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                get_session(&temp.path, "ses_x").unwrap_err(),
                ClientError::Http(status)
            );
            stub.stop();
        }
    }

    #[test]
    fn an_answer_without_a_session_id_is_malformed() {
        for body in ["not json", "{}", r#"{"data":{}}"#, r#"{"data":{"id":""}}"#] {
            let stub = Stub::start(vec![status_response(200, body)]);
            let temp = TempRegistration::new(
                &format!("malformed-{}", body.len()),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                get_session(&temp.path, "ses_x").unwrap_err(),
                ClientError::Malformed,
                "accepted {body}"
            );
            stub.stop();
        }
    }

    #[test]
    fn a_missing_registration_is_no_registration() {
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-client-{}-missing",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        assert_eq!(
            get_session(&path, "ses_x").unwrap_err(),
            ClientError::NoRegistration(RegistrationError::Missing)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_closed_service_is_unreachable() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let temp = TempRegistration::new(
            "closed",
            &format!(
                r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
            ),
        );
        assert_eq!(
            get_session(&temp.path, "ses_x").unwrap_err(),
            ClientError::Unreachable
        );
    }

    // ---- the typed API: prompt and interrupt ----

    /// A recorded v2.5.0 prompt answer: the inbox item the service stored,
    /// in the `data` envelope.
    const PROMPT_REPLY: &str = r#"{"data":{"id":"msg_018f3c2a7b9d0e1f","sessionID":"ses_da0e46a46ffeEie2Edk9k5urdm","time":{"created":1796891973052},"type":"user","payload":{"text":"Apply task T-42 in this directory."}}}"#;

    #[test]
    fn send_prompt_carries_the_contract_body() {
        let stub = Stub::start(vec![status_response(200, PROMPT_REPLY)]);
        let temp = TempRegistration::new("prompt", &registration_json(&stub.url, "pw1"));
        send_prompt(&temp.path, "ses_da0e46a46ffeEie2Edk9k5urdm", "Apply task T-42 in this directory.", "msg_018f3c2a7b9d0e1f").unwrap();
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].path,
            "/api/session/ses_da0e46a46ffeEie2Edk9k5urdm/prompt"
        );
        assert_eq!(
            requests[0].header("Authorization"),
            Some(format!("Basic {}", basic_auth("pw1")).as_str())
        );
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "id": "msg_018f3c2a7b9d0e1f",
                "text": "Apply task T-42 in this directory."
            })
        );
        stub.stop();
    }

    #[test]
    fn a_retry_of_the_same_prompt_carries_the_same_id() {
        // The service stores a message once per id: two sends of the same
        // id must put the same id on the wire both times.
        let stub = Stub::start(vec![
            status_response(200, PROMPT_REPLY),
            status_response(200, PROMPT_REPLY),
        ]);
        let temp = TempRegistration::new("prompt-retry", &registration_json(&stub.url, "pw"));
        send_prompt(&temp.path, "ses_x", "same text", "msg_fixed").unwrap();
        send_prompt(&temp.path, "ses_x", "same text", "msg_fixed").unwrap();
        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["id"], serde_json::json!("msg_fixed"));
            assert_eq!(body["text"], serde_json::json!("same text"));
        }
        stub.stop();
    }

    #[test]
    fn fresh_message_ids_match_the_msg_pattern_and_do_not_repeat() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let id = fresh_message_id();
            assert!(id.starts_with("msg_"), "id {id} lacks the msg_ prefix");
            assert!(seen.insert(id.clone()), "id repeated: {id}");
        }
    }

    #[test]
    fn interrupt_session_posts_to_the_interrupt_path() {
        let stub = Stub::start(vec![status_response(200, r#"{"interrupted":true}"#)]);
        let temp = TempRegistration::new("interrupt", &registration_json(&stub.url, "pw"));
        interrupt_session(&temp.path, "ses_x").unwrap();
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/api/session/ses_x/interrupt");
        assert!(requests[0].body.is_empty());
        stub.stop();
    }

    #[test]
    fn prompt_and_interrupt_surface_http_errors() {
        for status in [400u16, 404, 409, 500] {
            let stub = Stub::start(vec![status_response(status, "")]);
            let temp =
                TempRegistration::new(&format!("prompt-http-{status}"), &registration_json(&stub.url, "pw"));
            assert_eq!(
                send_prompt(&temp.path, "ses_x", "text", "msg_x").unwrap_err(),
                ClientError::Http(status)
            );
            stub.stop();
            let stub = Stub::start(vec![status_response(status, "")]);
            let temp =
                TempRegistration::new(&format!("interrupt-http-{status}"), &registration_json(&stub.url, "pw"));
            assert_eq!(
                interrupt_session(&temp.path, "ses_x").unwrap_err(),
                ClientError::Http(status)
            );
            stub.stop();
        }
    }

    // ---- the typed API: permissions ----

    /// A recorded v2.5.0 permission-list answer: one pending request in
    /// the `data` array, in the REST `Permission.Request` shape.
    const PERMISSION_LIST: &str = r#"{"data":[{"id":"perm_018f3c2a7b9d0e1f","sessionID":"ses_da0e46a46ffeEie2Edk9k5urdm","action":"bash","resources":["git push"],"save":[],"metadata":{},"message":"Push branch feature/x to origin?"}]}"#;

    #[test]
    fn list_permissions_reads_the_recorded_answer() {
        let stub = Stub::start(vec![status_response(200, PERMISSION_LIST)]);
        let temp =
            TempRegistration::new("perm-list", &registration_json(&stub.url, "pw1"));
        let requests = list_permissions(&temp.path, "ses_da0e46a46ffeEie2Edk9k5urdm").unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].id, "perm_018f3c2a7b9d0e1f");
        assert_eq!(requests[0].session_id, "ses_da0e46a46ffeEie2Edk9k5urdm");
        assert_eq!(requests[0].action, "bash");
        assert_eq!(requests[0].resources, vec!["git push".to_string()]);
        assert_eq!(
            requests[0].message.as_deref(),
            Some("Push branch feature/x to origin?")
        );
        let wire = stub.requests();
        assert_eq!(wire.len(), 1);
        assert_eq!(wire[0].method, "GET");
        assert_eq!(
            wire[0].path,
            "/api/session/ses_da0e46a46ffeEie2Edk9k5urdm/permission"
        );
        assert!(wire[0].body.is_empty());
        stub.stop();
    }

    #[test]
    fn a_permission_without_a_message_still_parses() {
        let stub = Stub::start(vec![status_response(
            200,
            r#"{"data":[{"id":"perm_x","sessionID":"ses_x","action":"edit","resources":["src/a.rs"]}]}"#,
        )]);
        let temp = TempRegistration::new("perm-nomsg", &registration_json(&stub.url, "pw"));
        let requests = list_permissions(&temp.path, "ses_x").unwrap();
        assert_eq!(requests[0].message, None);
        assert_eq!(requests[0].resources, vec!["src/a.rs".to_string()]);
        stub.stop();
    }

    #[test]
    fn a_malformed_permission_list_is_malformed() {
        for body in [
            "not json",
            "{}",
            r#"{"data":"nope"}"#,
            r#"{"data":[{"sessionID":"ses_x","action":"bash","resources":[]}]}"#,
            r#"{"data":[{"id":"perm_x","action":"bash","resources":[]}]}"#,
        ] {
            let stub = Stub::start(vec![status_response(200, body)]);
            let temp = TempRegistration::new(
                &format!("perm-malformed-{}", body.len()),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                list_permissions(&temp.path, "ses_x").unwrap_err(),
                ClientError::Malformed,
                "accepted {body}"
            );
            stub.stop();
        }
    }

    #[test]
    fn reply_permission_carries_the_decision() {
        for (decision, expected) in [
            (PermissionDecision::Once, "once"),
            (PermissionDecision::Reject, "reject"),
        ] {
            let stub = Stub::start(vec![status_response(204, "")]);
            let temp = TempRegistration::new(
                &format!("perm-reply-{expected}"),
                &registration_json(&stub.url, "pw"),
            );
            let outcome = reply_permission(&temp.path, "ses_x", "perm_x", decision).unwrap();
            assert_eq!(outcome, PermissionReply::Applied);
            let wire = stub.requests();
            assert_eq!(wire.len(), 1);
            assert_eq!(wire[0].method, "POST");
            assert_eq!(
                wire[0].path,
                "/api/session/ses_x/permission/perm_x/reply"
            );
            let body: Value = serde_json::from_slice(&wire[0].body).unwrap();
            assert_eq!(body, serde_json::json!({ "decision": expected }));
            stub.stop();
        }
    }

    #[test]
    fn an_already_resolved_request_is_stale_not_an_error() {
        // The service answers a reply to a resolved request with 404 and
        // the PermissionNotFoundError tag: stale, the view closes.
        let stub = Stub::start(vec![status_response(
            404,
            r#"{"_tag":"PermissionNotFoundError","requestID":"perm_x","message":"already resolved"}"#,
        )]);
        let temp = TempRegistration::new("perm-stale", &registration_json(&stub.url, "pw"));
        let outcome = reply_permission(&temp.path, "ses_x", "perm_x", PermissionDecision::Once).unwrap();
        assert_eq!(outcome, PermissionReply::Stale);
        stub.stop();
    }

    #[test]
    fn a_404_that_is_not_a_resolved_request_stays_an_error() {
        // The same 404 status with a different tag (the session is gone)
        // is not the "decided elsewhere" case.
        let stub = Stub::start(vec![status_response(
            404,
            r#"{"_tag":"SessionNotFoundError","id":"ses_x","message":"session not found"}"#,
        )]);
        let temp = TempRegistration::new("perm-404-other", &registration_json(&stub.url, "pw"));
        assert_eq!(
            reply_permission(&temp.path, "ses_x", "perm_x", PermissionDecision::Once).unwrap_err(),
            ClientError::Http(404)
        );
        stub.stop();
    }

    #[test]
    fn a_reply_error_status_is_an_http_error() {
        // 401 is covered by the retry policy (one re-read, then the fresh
        // attempt's status); other non-2xx statuses surface directly.
        for status in [400u16, 409, 500] {
            let stub = Stub::start(vec![status_response(status, "")]);
            let temp = TempRegistration::new(
                &format!("perm-reply-http-{status}"),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                reply_permission(&temp.path, "ses_x", "perm_x", PermissionDecision::Reject).unwrap_err(),
                ClientError::Http(status)
            );
            stub.stop();
        }
    }

    // ---- the typed API: session message history ----

    /// The first page of a recorded v2.5.0 history walk (`limit=2`,
    /// ascending): a user message, an assistant message carrying a
    /// reasoning part, a text part and the `data`/`cursor` envelope.
    const HISTORY_PAGE_1: &str = r#"{"data":[{"id":"msg_27a1b462d00143i4GGNxm06HAY","metadata":{"displayText":"тест","comments":[],"attachments":[],"agent":"build","model":{"modelID":"qwen4-35b-a3b-custom-qwen4-swift-q4-xl","providerID":"strata","variant":"xhigh"}},"time":{"created":1797344937652},"text":"тест","files":[],"agents":[],"type":"user"},{"id":"msg_27a1b46bc0018WRFwJAG4tC4J5","time":{"created":1797344937663,"firstToken":1797344939900,"streamed":1797344940375,"completed":1797344940375},"type":"assistant","agent":"build","model":{"id":"qwen4-35b-a3b-custom-qwen4-swift-q4-xl","providerID":"strata","variant":"xhigh"},"content":[{"type":"reasoning","text":"The user just wrote \"тест\" (which means \"test\" in Russian). This is just a simple test message. I should reply briefly and ask how I can help. I'll respond in Russian to match their language.","native":{"reasoningField":"reasoning_content"},"time":{"created":1797344939901,"completed":1797344940373}},{"type":"text","text":"Привет! Всё работает — я на связи. 👋\n\nЧем могу помочь?"}],"finish":"stop","rawFinish":"stop","cost":0,"tokens":{"input":8618,"output":20,"reasoning":47,"cache":{"read":0,"write":0}}}],"cursor":{"previous":"eyJpZCI6Im1zZ18yN2ExYjQ2MmQwMDE0M2k0R0dOeG0wNkhBWSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoicHJldmlvdXMifQ","next":"eyJpZCI6Im1zZ18yN2ExYjQ2YmMwMDE4V1JGd0pBRzR0QzRKNSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoibmV4dCJ9"}}"#;

    /// The recorded second page: an `idle` bookkeeping item the filter
    /// drops, with the next cursor still set — the walk ends only when the
    /// service stops offering one.
    const HISTORY_PAGE_2: &str = r#"{"data":[{"id":"msg_27a1b515a001LqhTJ2F3qprfB1","time":{"created":1797344940378},"type":"idle","outcome":"succeeded"}],"cursor":{"previous":"eyJpZCI6Im1zZ18yN2ExYjUxNWEwMDFMcWhUSjJGM3FwcmZCMSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoicHJldmlvdXMifQ","next":"eyJpZCI6Im1zZ18yN2ExYjUxNWEwMDFMcWhUSjJGM3FwcmZCMSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoibmV4dCJ9"}}"#;

    /// The recorded walk's end: an empty page without a next cursor.
    const HISTORY_END: &str = r#"{"data":[]}"#;

    #[test]
    fn list_session_messages_walks_the_pages_and_filters_to_text() {
        let stub = Stub::start(vec![
            status_response(200, HISTORY_PAGE_1),
            status_response(200, HISTORY_PAGE_2),
            status_response(200, HISTORY_END),
        ]);
        let temp = TempRegistration::new(
            "history-walk",
            &registration_json(&stub.url, "pw1"),
        );
        let messages =
            list_session_messages(&temp.path, "ses_d85e4b9d1ffeMHZ1r2Vy1gxk9M").unwrap();
        // The user text and the assistant text part survive; the reasoning
        // part and the idle item do not.
        assert_eq!(
            messages,
            vec![
                SessionMessage {
                    id: "msg_27a1b462d00143i4GGNxm06HAY".to_string(),
                    role: SessionMessageRole::User,
                    text: "тест".to_string(),
                    created_at: 1797344937652,
                },
                SessionMessage {
                    id: "msg_27a1b46bc0018WRFwJAG4tC4J5".to_string(),
                    role: SessionMessageRole::Agent,
                    text: "Привет! Всё работает — я на связи. 👋\n\nЧем могу помочь?"
                        .to_string(),
                    created_at: 1797344937663,
                },
            ]
        );
        let wire = stub.requests();
        assert_eq!(wire.len(), 3);
        for request in &wire {
            assert_eq!(request.method, "GET");
            assert!(request.body.is_empty());
            assert_eq!(
                request.header("Authorization"),
                Some(format!("Basic {}", basic_auth("pw1")).as_str())
            );
        }
        assert_eq!(
            wire[0].path,
            "/api/session/ses_d85e4b9d1ffeMHZ1r2Vy1gxk9M/message?limit=200&order=asc"
        );
        // The cursor encodes the order and the live service rejects a cursor
        // combined with `order` (InvalidCursorError), so later pages carry
        // the cursor alone.
        assert_eq!(
            wire[1].path,
            "/api/session/ses_d85e4b9d1ffeMHZ1r2Vy1gxk9M/message?limit=200&cursor=eyJpZCI6Im1zZ18yN2ExYjQ2YmMwMDE4V1JGd0pBRzR0QzRKNSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoibmV4dCJ9"
        );
        assert_eq!(
            wire[2].path,
            "/api/session/ses_d85e4b9d1ffeMHZ1r2Vy1gxk9M/message?limit=200&cursor=eyJpZCI6Im1zZ18yN2ExYjUxNWEwMDFMcWhUSjJGM3FwcmZCMSIsIm9yZGVyIjoiYXNjIiwiZGlyZWN0aW9uIjoibmV4dCJ9"
        );
        stub.stop();
    }

    #[test]
    fn several_text_parts_of_one_message_join_with_newlines() {
        let stub = Stub::start(vec![status_response(
            200,
            r#"{"data":[{"id":"msg_multi","type":"assistant","time":{"created":1},"content":[{"type":"text","text":"first"},{"type":"reasoning","text":"ignored"},{"type":"text","text":"second"}]}]}"#,
        )]);
        let temp = TempRegistration::new("history-parts", &registration_json(&stub.url, "pw"));
        let messages = list_session_messages(&temp.path, "ses_x").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "first\nsecond");
        stub.stop();
    }

    #[test]
    fn textless_and_unidentified_items_are_skipped() {
        // An assistant message with only reasoning and tool parts carries
        // no thread text; a kept item without an id cannot be upserted;
        // both are skipped and the rest of the page survives.
        let stub = Stub::start(vec![status_response(
            200,
            r#"{"data":[
                {"id":"msg_tool","type":"assistant","time":{"created":1},"content":[{"type":"reasoning","text":"thinking"},{"type":"tool","name":"shell"}]},
                {"type":"assistant","time":{"created":2},"content":[{"type":"text","text":"orphan"}]},
                {"id":"msg_ok","type":"user","time":{"created":3},"text":"hello"}
            ]}"#,
        )]);
        let temp = TempRegistration::new("history-skip", &registration_json(&stub.url, "pw"));
        let messages = list_session_messages(&temp.path, "ses_x").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, "msg_ok");
        stub.stop();
    }

    #[test]
    fn a_cursor_with_special_characters_is_percent_encoded() {
        // Base64 cursors can carry `+`, `/` and `=`; the wire must not
        // lose them to query parsing.
        let stub = Stub::start(vec![
            status_response(200, r#"{"data":[],"cursor":{"next":"a+b/c=d"}}"#),
            status_response(200, HISTORY_END),
        ]);
        let temp = TempRegistration::new("history-cursor", &registration_json(&stub.url, "pw"));
        let messages = list_session_messages(&temp.path, "ses_x").unwrap();
        assert!(messages.is_empty());
        let wire = stub.requests();
        assert_eq!(wire.len(), 2);
        assert!(
            wire[1].path.ends_with("&cursor=a%2Bb%2Fc%3Dd"),
            "unexpected path: {}",
            wire[1].path
        );
        stub.stop();
    }

    #[test]
    fn the_query_encoder_keeps_the_unreserved_characters() {
        assert_eq!(encode_query_value("aZ09-_.~"), "aZ09-_.~");
        assert_eq!(encode_query_value("a+b/c=d e"), "a%2Bb%2Fc%3Dd%20e");
    }

    #[test]
    fn history_structural_failures_are_errors() {
        for status in [400u16, 404, 500] {
            let stub = Stub::start(vec![status_response(status, "")]);
            let temp = TempRegistration::new(
                &format!("history-http-{status}"),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                list_session_messages(&temp.path, "ses_x").unwrap_err(),
                ClientError::Http(status)
            );
            stub.stop();
        }
        for body in ["not json", "{}", r#"{"data":"nope"}"#] {
            let stub = Stub::start(vec![status_response(200, body)]);
            let temp = TempRegistration::new(
                &format!("history-malformed-{}", body.len()),
                &registration_json(&stub.url, "pw"),
            );
            assert_eq!(
                list_session_messages(&temp.path, "ses_x").unwrap_err(),
                ClientError::Malformed,
                "accepted {body}"
            );
            stub.stop();
        }
    }
}