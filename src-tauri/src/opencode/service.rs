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

#[cfg(test)]
mod tests {
    use super::*;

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
}
