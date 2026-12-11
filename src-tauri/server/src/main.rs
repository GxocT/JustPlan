//! The JustPlan server process.
//!
//! Resolves the portable layout next to its own executable, loads the config
//! and opens the database. Until the routed listener lands, a successful start
//! records itself in `planner.log` and exits; a failed start exits non-zero.

use justplan_core::server_config::ServerPaths;
use justplan_server::startup;

fn main() {
    let paths = match ServerPaths::portable() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };

    if let Err(error) = startup::prepare(&paths) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
