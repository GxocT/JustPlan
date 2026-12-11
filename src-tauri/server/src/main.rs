//! The JustPlan server process.
//!
//! The same binary serves two ways: the SCM starts it as a Windows service,
//! or it runs in the foreground, started by the client or a terminal. The
//! handshake decides which loop runs — the service manager connects only
//! when it started the process. A foreground start resolves the portable
//! layout next to its own executable and serves until an authenticated
//! shutdown request; a service start owns the process until the manager
//! stops it. Any failure exits non-zero after it has been logged.

use justplan_core::server_config::ServerPaths;
use justplan_server::{run, service};

fn main() {
    // The SCM handshake is the fork: everything but a service start falls
    // through to the foreground loop below.
    match service::handshake() {
        service::Handshake::Foreground => {}
        service::Handshake::Service(exit_code) => std::process::exit(exit_code),
        service::Handshake::Failed(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }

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
