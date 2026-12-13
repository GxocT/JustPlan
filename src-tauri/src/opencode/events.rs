//! The `/api/event` stream handle: the pure client side of the event
//! pipeline.
//!
//! Owns the SSE connection to the service, re-resolves the registration file
//! on every connect and reconnect (the port and the password rotate on a
//! restart), reconnects with bounded backoff and yields parsed event frames
//! plus connection-gap signals over a channel. The stream is live-only with
//! no replay: every gap signal tells the consumer to resync via the REST API.
//! Knows nothing about tasks, databases or the host. Imports `std` and
//! `serde_json` only.

use std::io::{self, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::opencode::client::EventFrame;
use crate::opencode::http::{self, SseParser};
use crate::opencode::service::{Registration, basic_auth, dial_address};

/// The shortest wait between connect attempts.
const MIN_BACKOFF: Duration = Duration::from_millis(250);
/// The longest wait between connect attempts: the wait doubles per failed
/// attempt and caps here, and resets once a connection proved itself by
/// staying up this long.
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// The backoff wait is sliced so a stop signal is noticed within this window.
const STOP_SLICE: Duration = Duration::from_millis(50);
/// The request path of the event stream.
const EVENT_PATH: &str = "/api/event";

/// What the event consumer receives from the stream.
#[derive(Debug)]
pub(crate) enum StreamMessage {
    /// One parsed event frame, exactly as the service published it.
    Event(EventFrame),
    /// The connection was lost, could not be established, or a reconnect
    /// followed a failure or a drop: the stream is live-only, so events may
    /// have been missed and the consumer must resync via the REST API. The
    /// first connect of a healthy run signals nothing.
    Gap,
}

/// A running `/api/event` connection handle. The stream thread ends when the
/// channel receiver is dropped or [`EventHandle::stop`] is signalled; the
/// handle itself can be dropped freely. Cloning is cheap — every clone
/// carries the same stop flag.
#[derive(Clone)]
pub(crate) struct EventHandle {
    stop: Arc<AtomicBool>,
}

impl EventHandle {
    /// Starts the stream thread: it connects to the service resolved from
    /// `registration_path` (resolved fresh on every connect), yields frames
    /// and gap signals to `sender`, reconnects with bounded backoff and
    /// re-resolves the registration on every reconnect.
    pub fn spawn(registration_path: PathBuf, sender: Sender<StreamMessage>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            run(registration_path, sender, thread_stop);
        });
        Self { stop }
    }

    /// Signals the stream thread to end. The signal is noticed between
    /// operations and during backoff waits; a thread blocked inside a healthy
    /// stream read ends when that connection ends or the process exits.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Whether [`EventHandle::stop`] has been signalled on this handle. The
    /// pipeline's consumer checks it per message: a stopped pipeline forwards
    /// nothing more, even while its stream thread is still alive on a healthy
    /// read (design D1).
    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
impl EventHandle {
    /// A handle with no stream thread behind it: the pipeline-lifecycle tests
    /// put it in the slot and observe [`EventHandle::is_stopped`] without
    /// racing a real thread.
    pub fn detached() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// The stream loop: connect, read frames until the connection ends, signal
/// the gap, wait with bounded backoff and connect again — resolving the
/// registration from the file on every attempt.
fn run(
    registration_path: PathBuf,
    sender: Sender<StreamMessage>,
    stop: Arc<AtomicBool>,
) {
    let mut backoff = MIN_BACKOFF;
    // A failure or a drop has been seen: every connect that follows it
    // proves events were missed, so it signals the gap too and the consumer
    // resyncs the moment the service is back.
    let mut had_trouble = false;
    while !stop.load(Ordering::SeqCst) {
        // The registration is resolved fresh on every connect: a restarted
        // service rotates the port and the password.
        let stream = match Registration::load_from(&registration_path) {
            Ok(registration) => connect_stream(&registration),
            Err(_) => Err(unusable("the service registration could not be resolved")),
        };
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => {
                // No service to connect to: a gap (the consumer resyncs and
                // fails per row, naming the fix) and a bounded wait.
                if sender.send(StreamMessage::Gap).is_err() || sleep(&stop, backoff) {
                    return;
                }
                had_trouble = true;
                backoff = grow(backoff);
                continue;
            }
        };
        if had_trouble && sender.send(StreamMessage::Gap).is_err() {
            return;
        }
        let connected_at = Instant::now();
        read_stream(stream, &sender, &stop);
        if stop.load(Ordering::SeqCst) {
            return;
        }
        // The connection ended: a gap, and a wait that grows while the
        // service flaps and resets once it had proven itself stable.
        if sender.send(StreamMessage::Gap).is_err() {
            return;
        }
        had_trouble = true;
        backoff = if connected_at.elapsed() >= MAX_BACKOFF {
            MIN_BACKOFF
        } else {
            grow(backoff)
        };
    }
}

/// Opens the `/api/event` stream: resolves the dial address, authenticates
/// and writes the request. The read timeout is cleared for the life of the
/// stream: heartbeats are not a liveness contract, and a timeout would break
/// a healthy connection.
fn connect_stream(registration: &Registration) -> io::Result<TcpStream> {
    let (addr, authority) =
        dial_address(&registration.url).map_err(|_| unusable("the service url is not dialable"))?;
    let mut stream = http::connect(addr)?;
    stream.set_read_timeout(None)?;
    let auth = format!("Basic {}", basic_auth(&registration.password));
    http::write_request(
        &mut stream,
        "GET",
        EVENT_PATH,
        &[
            ("Host", authority.as_str()),
            ("Authorization", auth.as_str()),
            ("Accept", "text/event-stream"),
        ],
        None,
    )?;
    Ok(stream)
}

/// Reads frames from the connected stream until it ends (the peer closed,
/// the transport failed, the answer was not a stream, or the stop was
/// signalled). Every end is a gap; the caller acts on it.
fn read_stream(
    stream: TcpStream,
    sender: &Sender<StreamMessage>,
    stop: &AtomicBool,
) {
    let response = match http::open_stream(BufReader::new(&stream)) {
        Ok(response) => response,
        Err(_) => return,
    };
    if response.status != 200 {
        // Not a stream: the same end-of-connection path as a drop.
        return;
    }
    let mut parser = SseParser::new();
    let mut body = response.into_body();
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match body.read_line() {
            Ok(Some(line)) => {
                if let Some(payload) = parser.feed(&line) {
                    // A payload that is not a usable envelope is skipped:
                    // one malformed frame never kills the stream.
                    if let Ok(frame) = EventFrame::parse(&payload)
                        && sender.send(StreamMessage::Event(frame)).is_err()
                    {
                        return;
                    }
                }
            }
            // A clean end of stream or a transport failure: both end the
            // connection; the caller signals the gap.
            Ok(None) | Err(_) => return,
        }
    }
}

/// Sleeps up to `duration`, noticing `stop` within one slice. Returns `true`
/// when the stop was signalled.
fn sleep(stop: &AtomicBool, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(STOP_SLICE.min(deadline - Instant::now()));
    }
    stop.load(Ordering::SeqCst)
}

/// Doubles the wait, capped at [`MAX_BACKOFF`].
fn grow(backoff: Duration) -> Duration {
    backoff.saturating_mul(2).min(MAX_BACKOFF)
}

fn unusable(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::service::basic_auth;
    use crate::opencode::testutil::{
        registration_json, status_response, Stub, TempRegistration,
    };
    use std::io::Write;
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::Mutex;

    /// One SSE answer: the stream head plus the `data:` payloads, closed
    /// after — the scripted stub drops the connection once it wrote them.
    fn sse_response(payloads: &[&str]) -> Vec<u8> {
        let mut out = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n".to_vec();
        for payload in payloads {
            out.extend_from_slice(format!("data: {payload}\n\n").as_bytes());
        }
        out
    }

    const STARTED: &str =
        r#"{"id":"evt_1","type":"session.execution.started","data":{"sessionID":"ses_x"}}"#;
    const SUCCEEDED: &str =
        r#"{"id":"evt_2","type":"session.execution.succeeded","data":{"sessionID":"ses_x"}}"#;

    /// Collects messages until `count` arrived or the deadline passed.
    fn collect(
        receiver: &std::sync::mpsc::Receiver<StreamMessage>,
        count: usize,
    ) -> Vec<StreamMessage> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut messages = Vec::new();
        while messages.len() < count && Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => messages.push(message),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        messages
    }

    #[test]
    fn frames_flow_to_the_consumer_in_order() {
        let stub = Stub::start(vec![sse_response(&[STARTED, SUCCEEDED])]);
        let temp =
            TempRegistration::new("events-frames", &registration_json(&stub.url, "pw"));
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let frames = collect(&receiver, 2);
        let events: Vec<&EventFrame> = frames
            .iter()
            .filter_map(|message| match message {
                StreamMessage::Event(frame) => Some(frame),
                StreamMessage::Gap => None,
            })
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "session.execution.started");
        assert_eq!(events[0].data["sessionID"], serde_json::json!("ses_x"));
        assert_eq!(events[1].event_type, "session.execution.succeeded");
        handle.stop();
        stub.stop();
    }

    #[test]
    fn a_dropped_stream_signals_the_gap_and_reconnects() {
        // First connection carries one frame and closes; the reconnect
        // carries another. The consumer sees Event, the drop gap, the
        // recovery gap of the successful reconnect, then the next Event.
        let stub = Stub::start(vec![
            sse_response(&[STARTED]),
            sse_response(&[SUCCEEDED]),
        ]);
        let temp = TempRegistration::new("events-drop", &registration_json(&stub.url, "pw"));
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect(&receiver, 4);
        assert!(matches!(messages[0], StreamMessage::Event(_)));
        assert!(matches!(messages[1], StreamMessage::Gap), "{:?}", messages[1]);
        assert!(matches!(messages[2], StreamMessage::Gap), "{:?}", messages[2]);
        assert!(matches!(messages[3], StreamMessage::Event(_)));
        // The reconnect went to the same service with the same credentials.
        assert!(stub.request_count() >= 2);
        handle.stop();
        stub.stop();
    }

    #[test]
    fn every_reconnect_rereads_the_registration() {
        // The first service delivers one frame and drops; the registration
        // file points at a second service with a rotated password. The
        // reconnect must use the fresh credentials, not the ones in memory.
        // The rotation runs through the first stub's request hook: the file
        // is rewritten before the frame is even written, so the reconnect
        // that follows the drop always reads the rotated file — no race
        // against the test thread (the reconnect after a drop is immediate,
        // a post-delivery write could land after it).
        let second = Stub::start(vec![sse_response(&[SUCCEEDED])]);
        let rotated = Arc::new(registration_json(&second.url, "rotated-pw"));
        let path_slot: Arc<std::sync::Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&path_slot);
        let first = Stub::start_with_hook(
            vec![sse_response(&[STARTED])],
            Arc::new(move |number| {
                if number != 1 {
                    return;
                }
                let path = slot.lock().unwrap().clone().expect("path set before spawn");
                std::fs::write(&path, rotated.as_str()).unwrap();
            }),
        );
        let temp =
            TempRegistration::new("events-rotate", &registration_json(&first.url, "pw1"));
        *path_slot.lock().unwrap() = Some(temp.path.clone());
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect(&receiver, 1);
        assert!(matches!(messages[0], StreamMessage::Event(_)));
        // The drop gap and the recovery gap precede the rotated service's
        // frame; the event proves the reconnect used the fresh file.
        let messages = collect(&receiver, 3);
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Event(_))),
            "the rotated service never delivered a frame: {messages:?}"
        );
        // The first service saw exactly one connect; the second one the
        // reconnect, carrying the rotated password.
        assert_eq!(first.request_count(), 1);
        assert_eq!(second.request_count(), 1);
        assert_eq!(
            second.requests()[0].header("Authorization"),
            Some(format!("Basic {}", basic_auth("rotated-pw")).as_str())
        );
        handle.stop();
        first.stop();
        second.stop();
    }

    #[test]
    fn a_reconnect_after_trouble_signals_the_gap_once_the_service_is_back() {
        // Nothing is listening at first: every failed attempt is a gap. When
        // the service appears, the successful reconnect signals a gap too —
        // that is the moment the consumer resyncs — and then the stream
        // delivers.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let temp = TempRegistration::new(
            "events-recover",
            &format!(
                r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
            ),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        // The first gap arrives while nothing listens.
        let messages = collect(&receiver, 1);
        assert!(matches!(messages[0], StreamMessage::Gap));
        // Bring the service up on the same port: one stream answer, then
        // close. The thread outlives the test; the process exit ends it.
        let listener = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n");
                let _ = stream.write_all(format!("data: {STARTED}\n\n").as_bytes());
                let _ = stream.flush();
            }
        });

        // Collect until an event arrives: an event can only follow a
        // successful reconnect, and that reconnect signalled the gap first
        // because the attempts before it failed.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_event = false;
        let mut gaps_before_event = 0;
        while Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(StreamMessage::Event(_)) => {
                    saw_event = true;
                    break;
                }
                Ok(StreamMessage::Gap) => gaps_before_event += 1,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        assert!(saw_event, "the service never recovered the stream");
        assert!(
            gaps_before_event >= 1,
            "the recovery never signalled the gap"
        );
        handle.stop();
    }

    #[test]
    fn a_non_200_answer_signals_the_gap_without_frames() {
        let stub = Stub::start(vec![status_response(401, "")]);
        let temp = TempRegistration::new(
            "events-non200",
            &registration_json(&stub.url, "pw"),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect(&receiver, 1);
        assert!(matches!(messages[0], StreamMessage::Gap));
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Event(_))),
            "a non-stream answer must not yield frames: {messages:?}"
        );
        handle.stop();
        stub.stop();
    }

    #[test]
    fn a_malformed_frame_is_skipped_without_killing_the_stream() {
        let stub = Stub::start(vec![sse_response(&[
            STARTED,
            "not json",
            r#"{"type":"session.idle","data":{}}"#,
            SUCCEEDED,
        ])]);
        let temp = TempRegistration::new(
            "events-malformed",
            &registration_json(&stub.url, "pw"),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect(&receiver, 2);
        let events: Vec<&StreamMessage> = messages
            .iter()
            .filter(|message| matches!(message, StreamMessage::Event(_)))
            .collect();
        assert_eq!(events.len(), 2);
        handle.stop();
        stub.stop();
    }

    #[test]
    fn stop_ends_the_stream_thread() {
        // An empty script: every connect is answered 500, so the loop keeps
        // signalling gaps and waiting. After `stop()` the sender must drop.
        let stub = Stub::start(vec![]);
        let temp =
            TempRegistration::new("events-stop", &registration_json(&stub.url, "pw"));
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = EventHandle::spawn(temp.path.clone(), sender);

        let messages = collect(&receiver, 1);
        assert!(matches!(messages[0], StreamMessage::Gap));
        handle.stop();
        // Drain until the channel disconnects: the thread returned.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    assert!(Instant::now() < deadline, "the thread never ended");
                }
                Ok(_) => {}
            }
        }
        stub.stop();
    }
}