//! Service discovery and authentication for the OpenCode shared background
//! service.
//!
//! Resolves the registration file `%USERPROFILE%\.local\state\opencode\
//! service.json` (`{id, version, url, pid, password}`), rewrites a `0.0.0.0`
//! URL to `127.0.0.1`, provides the Basic credentials, verifies the
//! connection through `/api/info` and gates on the service major version.
//! The file is resolved on every request and every reconnect, never cached
//! across a gap: a restarted service rotates the port and the password.
//! Imports `std` and `serde_json` only.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// One resolved registration: what the service published in its
/// registration file when it started.
#[derive(Debug, PartialEq)]
pub(crate) struct Registration {
    /// The service instance id (a uuid), stable per installation.
    pub id: String,
    /// The service version, e.g. `2.5.0`; the major gates compatibility.
    pub version: String,
    /// The base URL with the wildcard bind host rewritten to `127.0.0.1`,
    /// e.g. `http://127.0.0.1:28894`.
    pub url: String,
    /// The service process id, as published at startup.
    pub pid: u64,
    /// The Basic auth password; rotates on every service restart.
    pub password: String,
}

/// Why a registration could not be resolved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RegistrationError {
    /// `USERPROFILE` is not set; the path cannot be built.
    NoUserProfile,
    /// The registration file does not exist: the service is not running.
    Missing,
    /// The file exists but could not be read.
    Io,
    /// The file is not a registration object: bad JSON, missing or wrongly
    /// typed fields, empty `id`, `version`, `url` or `password`.
    Malformed,
}

impl Registration {
    /// Parses the registration JSON. The `url` wildcard host is rewritten
    /// here, so a parsed registration is always dialable.
    pub fn parse(json: &str) -> Result<Self, RegistrationError> {
        let value: Value = serde_json::from_str(json).map_err(|_| RegistrationError::Malformed)?;
        let object = value.as_object().ok_or(RegistrationError::Malformed)?;
        let text = |name: &str| -> Result<String, RegistrationError> {
            let value = object
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or(RegistrationError::Malformed)?;
            Ok(value.to_string())
        };
        Ok(Self {
            id: text("id")?,
            version: text("version")?,
            url: rewrite_wildcard_host(&text("url")?),
            pid: object
                .get("pid")
                .and_then(Value::as_u64)
                .ok_or(RegistrationError::Malformed)?,
            password: text("password")?,
        })
    }

    /// Reads and parses the registration file at `path`, fresh on every
    /// call: nothing is cached across calls, by design — a restarted
    /// service rotates the port and the password.
    pub fn load_from(path: &Path) -> Result<Self, RegistrationError> {
        let bytes = std::fs::read(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                RegistrationError::Missing
            } else {
                RegistrationError::Io
            }
        })?;
        let json = String::from_utf8(bytes).map_err(|_| RegistrationError::Malformed)?;
        Self::parse(&json)
    }

    /// Resolves the registration from the well-known path under
    /// `USERPROFILE`, fresh on every call.
    pub fn load() -> Result<Self, RegistrationError> {
        Self::load_from(&registration_path()?)
    }
}

/// The registration file path: `%USERPROFILE%\.local\state\opencode\
/// service.json`, built from the environment (no `dirs` crate).
pub(crate) fn registration_path() -> Result<PathBuf, RegistrationError> {
    let home =
        std::env::var_os("USERPROFILE").ok_or(RegistrationError::NoUserProfile)?;
    Ok(path_under_home(Path::new(&home)))
}

/// The well-known registration path under a home directory; split out so
/// the join is testable without touching the environment.
fn path_under_home(home: &Path) -> PathBuf {
    home.join(".local")
        .join("state")
        .join("opencode")
        .join("service.json")
}

/// Rewrites the wildcard bind host to the loopback literal: the service
/// registers `http://0.0.0.0:<port>`, the client dials `127.0.0.1`. Any
/// other URL is returned unchanged.
fn rewrite_wildcard_host(url: &str) -> String {
    match url.strip_prefix("http://0.0.0.0:") {
        Some(rest) => format!("http://127.0.0.1:{rest}"),
        _ => url.to_string(),
    }
}

/// The Basic auth username the service expects; fixed, never configured.
const AUTH_USERNAME: &str = "opencode";

/// The only supported service major version; the v2 API is the contract.
const SUPPORTED_MAJOR: u32 = 2;

/// The Basic auth header value for a registration password:
/// `base64("opencode:<password>")`, hand-rolled (no dependencies).
pub(crate) fn basic_auth(password: &str) -> String {
    let mut input = String::with_capacity(AUTH_USERNAME.len() + 1 + password.len());
    input.push_str(AUTH_USERNAME);
    input.push(':');
    input.push_str(password);
    base64_encode(input.as_bytes())
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 encoding with `=` padding (RFC 4648).
fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(triple >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[(triple >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[triple as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Why verifying the service through `/api/info` failed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HealthError {
    /// The registration could not be resolved or re-read.
    NoRegistration(RegistrationError),
    /// The registration URL is not a dialable `http://host:port`.
    BadUrl,
    /// The service is not reachable: connection refused or timeout.
    Unreachable,
    /// The service answered 401, even after one re-read of the registration.
    Unauthorized,
    /// The service answered 403: credentials recognized but refused.
    Forbidden,
    /// The service answered another non-200 status.
    Rejected(u16),
    /// The answer was not the expected JSON carrying a version.
    Malformed,
    /// The service is up but runs a version outside the supported major.
    UnsupportedVersion(String),
}

/// One `/api/info` exchange: authenticate, read the answer, gate on its
/// major version. Returns the service version when healthy. This is the
/// single-request check; the re-read-on-401 policy lives in [`verify`].
pub(crate) fn health_check(registration: &Registration) -> Result<String, HealthError> {
    let (addr, authority) = dial_address(&registration.url)?;
    let mut stream = crate::opencode::http::connect(addr).map_err(|_| HealthError::Unreachable)?;
    let auth = format!("Basic {}", basic_auth(&registration.password));
    crate::opencode::http::write_request(
        &mut stream,
        "GET",
        "/api/info",
        &[
            ("Host", authority.as_str()),
            ("Authorization", auth.as_str()),
            ("Accept", "application/json"),
        ],
        None,
    )
    .map_err(|_| HealthError::Unreachable)?;
    let response =
        crate::opencode::http::read_response(std::io::BufReader::new(&stream))
            .map_err(map_read_error)?;
    match response.status {
        200 => {}
        401 => return Err(HealthError::Unauthorized),
        403 => return Err(HealthError::Forbidden),
        status => return Err(HealthError::Rejected(status)),
    }
    let body: Value = response.json().map_err(|_| HealthError::Malformed)?;
    let version = body
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .ok_or(HealthError::Malformed)?;
    if major_of(version) != Some(SUPPORTED_MAJOR) {
        return Err(HealthError::UnsupportedVersion(version.to_string()));
    }
    Ok(version.to_string())
}

/// Verifies the running service: resolves the registration fresh, checks
/// `/api/info` and gates on the version. A 401 re-reads the registration
/// file once and retries — a restarted service rotates the password, so
/// the retry carries the fresh credentials rather than repeating the old.
pub(crate) fn verify() -> Result<String, HealthError> {
    let path = registration_path().map_err(HealthError::NoRegistration)?;
    verify_from(&path)
}

/// [`verify`] against an explicit registration file path, so tests can
/// point it at a stub server.
pub(crate) fn verify_from(path: &Path) -> Result<String, HealthError> {
    let registration =
        Registration::load_from(path).map_err(HealthError::NoRegistration)?;
    match health_check(&registration) {
        Ok(version) => Ok(version),
        Err(HealthError::Unauthorized) => {
            let fresh =
                Registration::load_from(path).map_err(HealthError::NoRegistration)?;
            health_check(&fresh)
        }
        Err(error) => Err(error),
    }
}

/// The dial address and the `Host` authority of a registration URL, which
/// must be `http://host:port` (loopback after the wildcard rewrite).
fn dial_address(url: &str) -> Result<(SocketAddr, String), HealthError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or(HealthError::BadUrl)?;
    // The authority is whatever precedes the first path slash.
    let authority = rest.split('/').next().unwrap_or(rest).to_string();
    let (host, port) = authority
        .split_once(':')
        .ok_or(HealthError::BadUrl)?;
    let port: u16 = port.parse().map_err(|_| HealthError::BadUrl)?;
    let mut addresses = (host, port).to_socket_addrs().map_err(|_| HealthError::BadUrl)?;
    let addr = addresses.next().ok_or(HealthError::BadUrl)?;
    Ok((addr, authority))
}

/// The major version number of a version string, when it is numeric.
fn major_of(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// Maps a transport read failure onto the health vocabulary.
fn map_read_error(error: crate::opencode::http::ReadError) -> HealthError {
    match error {
        crate::opencode::http::ReadError::Io => HealthError::Unreachable,
        _ => HealthError::Malformed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A sample registration shaped like the live v2.5.0 file (synthetic
    /// password), with the wildcard host the service actually registers.
    const SAMPLE: &str = r#"{"id":"49f421dd-5c17-4ed3-a0e4-30df25e3a70b","version":"2.5.0","url":"http://0.0.0.0:28894","pid":17688,"password":"sample-password"}"#;

    #[test]
    fn the_sample_registration_parses_and_rewrites_the_wildcard_host() {
        let registration = Registration::parse(SAMPLE).unwrap();
        assert_eq!(registration.id, "49f421dd-5c17-4ed3-a0e4-30df25e3a70b");
        assert_eq!(registration.version, "2.5.0");
        assert_eq!(registration.url, "http://127.0.0.1:28894");
        assert_eq!(registration.pid, 17688);
        assert_eq!(registration.password, "sample-password");
    }

    #[test]
    fn an_already_loopback_url_is_untouched() {
        let registration = Registration::parse(
            r#"{"id":"x","version":"2.5.0","url":"http://127.0.0.1:4096","pid":1,"password":"p"}"#,
        )
        .unwrap();
        assert_eq!(registration.url, "http://127.0.0.1:4096");
    }

    #[test]
    fn a_non_wildcard_url_is_untouched() {
        let registration = Registration::parse(
            r#"{"id":"x","version":"2.5.0","url":"http://192.168.1.147:4096","pid":1,"password":"p"}"#,
        )
        .unwrap();
        assert_eq!(registration.url, "http://192.168.1.147:4096");
    }

    #[test]
    fn a_registration_missing_any_field_is_malformed() {
        // Each field removed in turn, plus wrong types and empty strings.
        for json in [
            r#"{"version":"2.5.0","url":"http://0.0.0.0:1","pid":1,"password":"p"}"#,
            r#"{"id":"x","url":"http://0.0.0.0:1","pid":1,"password":"p"}"#,
            r#"{"id":"x","version":"2.5.0","pid":1,"password":"p"}"#,
            r#"{"id":"x","version":"2.5.0","url":"http://0.0.0.0:1","password":"p"}"#,
            r#"{"id":"x","version":"2.5.0","url":"http://0.0.0.0:1","pid":1}"#,
            r#"{"id":"","version":"2.5.0","url":"http://0.0.0.0:1","pid":1,"password":"p"}"#,
            r#"{"id":"x","version":"","url":"http://0.0.0.0:1","pid":1,"password":"p"}"#,
            r#"{"id":"x","version":"2.5.0","url":"","pid":1,"password":"p"}"#,
            r#"{"id":"x","version":"2.5.0","url":"http://0.0.0.0:1","pid":1,"password":""}"#,
            r#"{"id":"x","version":"2.5.0","url":"http://0.0.0.0:1","pid":"17688","password":"p"}"#,
            r#"not json"#,
            r#"[]"#,
            r#"null"#,
        ] {
            let error = Registration::parse(json).unwrap_err();
            assert_eq!(error, RegistrationError::Malformed, "accepted {json}");
        }
    }

    #[test]
    fn a_missing_file_is_missing() {
        let path = std::env::temp_dir()
            .join(format!(
                "justplan-opencode-test-{}-missing",
                std::process::id()
            ))
            .join("service.json");
        // Whatever the temp dir holds, this unique leaf does not exist.
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        assert_eq!(
            Registration::load_from(&path).unwrap_err(),
            RegistrationError::Missing
        );
    }

    #[test]
    fn the_registration_file_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-test-{}-roundtrip",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        std::fs::write(&path, SAMPLE).unwrap();
        let registration = Registration::load_from(&path).unwrap();
        assert_eq!(registration.url, "http://127.0.0.1:28894");
        assert_eq!(registration.password, "sample-password");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_is_not_utf8_is_malformed() {
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-test-{}-utf8",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(
            Registration::load_from(&path).unwrap_err(),
            RegistrationError::Malformed
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_path_is_built_under_the_user_profile() {
        let path = path_under_home(Path::new(r"C:\Users\Tester"));
        assert_eq!(
            path,
            Path::new(r"C:\Users\Tester\.local\state\opencode\service.json")
        );
    }

    // ---- Basic auth ----

    #[test]
    fn base64_follows_rfc_4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn the_basic_auth_header_carries_the_service_username_and_password() {
        // The expected values are the real encodings of the credential.
        assert_eq!(basic_auth("sample-password"), "b3BlbmNvZGU6c2FtcGxlLXBhc3N3b3Jk");
        assert_eq!(basic_auth("pw1"), "b3BlbmNvZGU6cHcx");
        assert_eq!(basic_auth("rotated-pw"), "b3BlbmNvZGU6cm90YXRlZC1wdw==");
    }

    // ---- the stub server ----

    /// A scripted stub server: one request per connection, popping the
    /// canned responses in order (500 once the script runs out). The hook
    /// runs before each answer with the 1-based request number, so a test
    /// can mutate the world between attempts — a service restart, say.
    struct Stub {
        url: String,
        authorizations: Arc<Mutex<Vec<String>>>,
        requests: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
    }

    impl Stub {
        fn start(script: Vec<Vec<u8>>) -> Self {
            Stub::start_with_hook(script, Arc::new(|_| {}))
        }

        fn start_with_hook(
            script: Vec<Vec<u8>>,
            hook: Arc<dyn Fn(usize) + Send + Sync>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let script = Arc::new(Mutex::new(script));
            let authorizations = Arc::new(Mutex::new(Vec::new()));
            let requests = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (script2, auth2, req2, stop2) = (
                script.clone(),
                authorizations.clone(),
                requests.clone(),
                stop.clone(),
            );
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { break };
                    let count = req2.fetch_add(1, Ordering::SeqCst) + 1;
                    hook(count);
                    // Read the request head; the client sends one request
                    // per connection, GET without a body.
                    let mut reader = std::io::BufReader::new(&stream);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        if let Some(value) = line.strip_prefix("Authorization: ") {
                            auth2.lock().unwrap().push(value.trim().to_string());
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let response = script
                        .lock()
                        .unwrap()
                        .get(count - 1)
                        .cloned()
                        .unwrap_or_else(|| status_response(500, ""));
                    let _ = stream.write_all(&response);
                    let _ = stream.flush();
                }
            });
            Self {
                url,
                authorizations,
                requests,
                stop,
            }
        }

        fn authorizations(&self) -> Vec<String> {
            self.authorizations.lock().unwrap().clone()
        }

        fn request_count(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }

        fn stop(self) {
            self.stop.store(true, Ordering::SeqCst);
            // Wake the blocked `incoming()`: one connection it discards.
            let _ = TcpStream::connect(
                self.url
                    .strip_prefix("http://")
                    .unwrap()
                    .parse::<SocketAddr>()
                    .unwrap(),
            );
        }
    }

    /// A canned HTTP response with the given status and a small body.
    fn status_response(status: u16, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    /// A registration JSON pointing at `url` with the given password.
    fn registration_json(url: &str, password: &str) -> String {
        format!(
            r#"{{"id":"test-instance","version":"2.5.0","url":"{url}","pid":1,"password":"{password}"}}"#
        )
    }

    /// A fresh temp directory holding a registration file, removed on drop
    /// of the test; the unique suffix keeps parallel tests apart.
    struct TempRegistration {
        path: PathBuf,
    }

    impl TempRegistration {
        fn new(tag: &str, json: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "justplan-opencode-stub-{}-{tag}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("service.json");
            std::fs::write(&path, json).unwrap();
            Self { path }
        }
    }

    impl Drop for TempRegistration {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
        }
    }

    // ---- health check against the stub ----

    #[test]
    fn a_healthy_2x_service_verifies_and_sends_the_credentials() {
        let stub = Stub::start(vec![status_response(
            200,
            r#"{"version":"2.5.0","pid":17688,"hostname":"PC"}"#,
        )]);
        let registration =
            Registration::parse(&registration_json(&stub.url, "pw1")).unwrap();
        let version = health_check(&registration).unwrap();
        assert_eq!(version, "2.5.0");
        assert_eq!(stub.request_count(), 1);
        assert_eq!(
            stub.authorizations(),
            vec![format!("Basic {}", basic_auth("pw1"))]
        );
        stub.stop();
    }

    #[test]
    fn versions_outside_the_2x_major_are_rejected() {
        // 2.x passes; other majors fail with the version carried along.
        for (version, ok) in [
            ("2.0.0", true),
            ("2.9.9", true),
            ("1.0.0", false),
            ("3.1.0", false),
        ] {
            let stub = Stub::start(vec![status_response(
                200,
                &format!(r#"{{"version":"{version}"}}"#),
            )]);
            let registration =
                Registration::parse(&registration_json(&stub.url, "pw")).unwrap();
            let result = health_check(&registration);
            if ok {
                assert_eq!(result.unwrap(), version);
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    HealthError::UnsupportedVersion(version.to_string())
                );
            }
            stub.stop();
        }
    }

    #[test]
    fn error_statuses_map_onto_the_health_vocabulary() {
        // 401 and 403 are the auth failures; anything else is rejected.
        for (status, expected) in [
            (401u16, HealthError::Unauthorized),
            (403, HealthError::Forbidden),
            (500, HealthError::Rejected(500)),
            (503, HealthError::Rejected(503)),
        ] {
            let stub = Stub::start(vec![status_response(status, "")]);
            let registration =
                Registration::parse(&registration_json(&stub.url, "pw")).unwrap();
            assert_eq!(health_check(&registration).unwrap_err(), expected);
            stub.stop();
        }
    }

    #[test]
    fn a_200_without_a_usable_version_is_malformed() {
        for body in ["not json", "{}", r#"{"version":42}"#, r#"{"version":""}"#] {
            let stub = Stub::start(vec![status_response(200, body)]);
            let registration =
                Registration::parse(&registration_json(&stub.url, "pw")).unwrap();
            assert_eq!(health_check(&registration).unwrap_err(), HealthError::Malformed);
            stub.stop();
        }
    }

    #[test]
    fn a_401_rereads_the_registration_once_and_retries_with_the_fresh_password() {
        // The stub rewrites the registration file on the first request —
        // a service restart rotating the password — then answers 401 once
        // and 200 after. The retry must carry the fresh credentials.
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-stub-{}-rotate",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        // The stub URL is only known after binding: the hook reads it from
        // this slot when the first request lands.
        let url_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let stub = Stub::start_with_hook(
            vec![
                status_response(401, ""),
                status_response(200, r#"{"version":"2.5.0"}"#),
            ],
            {
                let path = path.clone();
                let slot = url_slot.clone();
                Arc::new(move |count: usize| {
                    if count == 1 {
                        let url = slot.lock().unwrap().clone().expect("url set");
                        let json = registration_json(&url, "new-pw");
                        std::fs::write(&path, json).unwrap();
                    }
                })
            },
        );
        *url_slot.lock().unwrap() = Some(stub.url.clone());
        std::fs::write(&path, registration_json(&stub.url, "old-pw")).unwrap();

        let version = verify_from(&path).unwrap();
        assert_eq!(version, "2.5.0");
        assert_eq!(stub.request_count(), 2);
        // First attempt with the stale password, retry with the fresh one.
        assert_eq!(
            stub.authorizations(),
            vec![
                format!("Basic {}", basic_auth("old-pw")),
                format!("Basic {}", basic_auth("new-pw")),
            ]
        );
        stub.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_persistent_401_stops_after_exactly_one_reread() {
        // The script would allow a third request; the policy must not make
        // it: one re-read, one retry, then Unauthorized.
        let stub = Stub::start(vec![
            status_response(401, ""),
            status_response(401, ""),
            status_response(200, r#"{"version":"2.5.0"}"#),
        ]);
        let temp = TempRegistration::new("persistent-401", &registration_json(&stub.url, "pw"));
        assert_eq!(
            verify_from(&temp.path).unwrap_err(),
            HealthError::Unauthorized
        );
        assert_eq!(stub.request_count(), 2);
        stub.stop();
    }

    #[test]
    fn a_service_that_is_not_listening_is_unreachable() {
        // Bind a port, release it, and dial the released port: nothing
        // listens there anymore.
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let registration = Registration::parse(&format!(
            r#"{{"id":"x","version":"2.5.0","url":"http://127.0.0.1:{port}","pid":1,"password":"pw"}}"#
        ))
        .unwrap();
        assert_eq!(health_check(&registration).unwrap_err(), HealthError::Unreachable);
    }

    #[test]
    fn a_registration_url_that_is_not_dialable_is_bad() {
        for url in ["http://", "http://nodotexample", "ftp://127.0.0.1:1", "http://127.0.0.1:notaport"] {
            let registration = Registration::parse(&format!(
                r#"{{"id":"x","version":"2.5.0","url":"{url}","pid":1,"password":"pw"}}"#
            ))
            .unwrap();
            assert_eq!(
                health_check(&registration).unwrap_err(),
                HealthError::BadUrl,
                "accepted {url}"
            );
        }
    }

    // ---- the verify policy over a registration file ----

    #[test]
    fn verify_reads_a_fresh_registration_and_verifies() {
        let stub = Stub::start(vec![status_response(200, r#"{"version":"2.5.0"}"#)]);
        let temp = TempRegistration::new("verify", &registration_json(&stub.url, "pw1"));
        let version = verify_from(&temp.path).unwrap();
        assert_eq!(version, "2.5.0");
        stub.stop();
    }

    #[test]
    fn verify_without_a_registration_file_reports_no_registration() {
        let dir = std::env::temp_dir().join(format!(
            "justplan-opencode-stub-{}-missing",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("service.json");
        assert_eq!(
            verify_from(&path).unwrap_err(),
            HealthError::NoRegistration(RegistrationError::Missing)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
