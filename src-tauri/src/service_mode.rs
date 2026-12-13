//! Deployment-mode detection: is the JustPlan Windows service installed?
//!
//! The mode decides which server config the client reads and whether it may
//! start a portable server (design D7): an installed service always wins,
//! even while stopped. The query goes straight to the service manager —
//! the `justplan-scm` declarations, shared with the server's service loop —
//! so there is no dependency, no subprocess and no elevation. Everything
//! below the [`installed`] function is one seam the tests replace, and the
//! Windows-specific part is one swap point for a future non-Windows port.

use justplan_core::server_config::SERVICE_NAME;

/// Whether the JustPlan service is installed. A stopped service still
/// counts: installation, not liveness, selects the mode. The query is
/// read-only and never fails the caller — any problem answers `false`.
pub fn installed() -> bool {
    query(SERVICE_NAME)
}

/// Maps the service detection onto the deployment mode.
pub fn mode_for(service_installed: bool) -> crate::server_client::Mode {
    if service_installed {
        crate::server_client::Mode::Service
    } else {
        crate::server_client::Mode::Portable
    }
}

/// The SCM query itself: the shared existence check in [`justplan_scm`],
/// which opens the service with the status right — the zero-access form it
/// replaced was denied (ERROR_ACCESS_DENIED) on current Windows builds, so
/// every check answered false. A null answer — manager unreachable, service
/// absent, anything — means "not installed" for the client's purposes,
/// because portable mode is the safe default.
#[cfg(windows)]
fn query(name: &str) -> bool {
    justplan_scm::service_exists(name)
}

/// The non-Windows branch. The Linux port detects its service through its
/// own unit; until then portable mode is the only one, and the seam stays.
#[cfg(not(windows))]
fn query(_name: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_query_answers_without_elevation_or_panic() {
        // A read-only SCM query against the real machine: the result depends
        // on whether the service is installed, the contract is that the call
        // always answers — no panic, no elevation, no subprocess.
        let _ = installed();
    }

    #[test]
    fn the_mode_mapping_follows_the_detection() {
        assert_eq!(mode_for(true), crate::server_client::Mode::Service);
        assert_eq!(mode_for(false), crate::server_client::Mode::Portable);
    }
}
