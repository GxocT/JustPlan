//! The one-shot outcome log: every elevated one-shot (install, uninstall,
//! update, start) appends its result to one shared file in the temp folder.
//! The one-shot's console closes with the process, and a failure that exists
//! only there is a failure nobody saw — the client reads this log to report
//! what the elevated run actually answered, and a run that never reports is
//! itself the answer: the elevated process did not run. The log is purely
//! diagnostic: writing never changes the result it describes, and reading
//! never trusts a line older than the caller's request — a stale line is
//! another run's answer.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The log file every one-shot appends to. The elevated process runs as the
/// same user, so it resolves to the same file the client reads.
pub fn path() -> PathBuf {
    std::env::temp_dir().join("justplan-oneshot.log")
}

/// Millis since the epoch — the log's line stamps: sortable, locale-free,
/// and comparable across the writer (the one-shot) and the reader (the
/// client) on the same machine.
pub fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Appends one outcome line: `{millis} {mode} ok` or `{millis} {mode}
/// failed: {error}`. Best-effort — a log that cannot be written never turns
/// a finished run into a failed one.
pub fn append(mode: &str, result: &Result<(), String>) {
    append_at(&path(), mode, result);
}

/// `append` against an explicit file — the seam the tests run through.
pub fn append_at(file: &Path, mode: &str, result: &Result<(), String>) {
    let outcome = match result {
        Ok(()) => "ok".to_string(),
        Err(error) => format!("failed: {error}"),
    };
    let line = format!("{} {mode} {outcome}", now_millis());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// The last failure this mode reported at or after `since_millis`, without
/// its stamp — `None` when the mode reported no fresh failure, whether it
/// answered successfully or never ran at all.
pub fn last_failure(mode: &str, since_millis: u128) -> Option<String> {
    last_failure_at(&path(), mode, since_millis)
}

/// `last_failure` against an explicit file — the seam the tests run through.
pub fn last_failure_at(file: &Path, mode: &str, since_millis: u128) -> Option<String> {
    let content = std::fs::read_to_string(file).ok()?;
    content
        .lines()
        .rev()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let millis = parts.next()?.parse::<u128>().ok()?;
            let reported_mode = parts.next()?;
            let outcome = parts.next()?;
            (millis >= since_millis
                && reported_mode == mode
                && outcome.starts_with("failed:"))
                .then(|| outcome.to_string())
        })
        .next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("justplan-oneshot-{name}.log"))
    }

    #[test]
    fn a_reported_failure_is_what_the_reader_finds() {
        let file = test_file("round-trip");
        let _ = std::fs::remove_file(&file);
        append_at(&file, "install", &Ok(()));
        append_at(
            &file,
            "uninstall",
            &Err("the service could not be stopped".to_string()),
        );
        assert_eq!(
            last_failure_at(&file, "uninstall", 0),
            Some("failed: the service could not be stopped".to_string()),
            "the failure the one-shot reported is the failure the client shows"
        );
        assert_eq!(
            last_failure_at(&file, "install", 0),
            None,
            "a successful run reports no failure"
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_line_older_than_the_request_belongs_to_another_run() {
        let file = test_file("stale");
        let _ = std::fs::remove_file(&file);
        append_at(
            &file,
            "uninstall",
            &Err("an earlier attempt".to_string()),
        );
        assert_eq!(
            last_failure_at(&file, "uninstall", now_millis() + 60_000),
            None,
            "a request made after the line must not read it as its own answer"
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn the_latest_failure_of_a_repeated_mode_wins() {
        let file = test_file("latest");
        let _ = std::fs::remove_file(&file);
        append_at(&file, "update", &Err("first".to_string()));
        append_at(&file, "update", &Err("second".to_string()));
        assert_eq!(
            last_failure_at(&file, "update", 0),
            Some("failed: second".to_string())
        );
        let _ = std::fs::remove_file(&file);
    }
}