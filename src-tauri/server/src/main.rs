//! The JustPlan server process.
//!
//! Resolves the portable layout next to its own executable and serves until an
//! authenticated shutdown request. A second start while a healthy server runs
//! exits without binding or opening the database; any failure exits non-zero
//! after it has been logged.

use justplan_core::server_config::ServerPaths;
use justplan_server::run;

fn main() {
    let paths = match ServerPaths::portable() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };

    if let Err(error) = run::serve(&paths) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
