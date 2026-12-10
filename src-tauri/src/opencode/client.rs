//! Typed OpenCode v2 API calls and the `/api/event` stream handle.
//!
//! Session create/get, prompt send, interrupt and permission list/reply over
//! [`crate::opencode::http`], plus the event handle that owns the SSE
//! connection, re-resolves the service from the registration file on every
//! reconnect and yields raw parsed events plus connection-gap signals.
//! Imports `std` and `serde_json` only.

use serde_json::Value;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::http::{open_stream, SseParser};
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
}