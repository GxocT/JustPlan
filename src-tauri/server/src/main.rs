//! The JustPlan server process.
//!
//! The same binary serves two ways: the SCM starts it as a Windows service,
//! or it runs in the foreground, started by the client or a terminal. The
//! handshake decides which loop runs — the service manager connects only
//! when it started the process. On top of those, `--install-service` runs
//! the one-shot elevated installer and exits. A foreground start resolves
//! the portable layout next to its own executable and serves until an
//! authenticated shutdown request; a service start owns the process until
//! the manager stops it. Any failure exits non-zero after it has been logged.

use justplan_core::server_config::ServerPaths;
use justplan_server::{installer, run, service};

fn main() {
    // The installer modes are one-shot elevated runs; they branch before the
    // SCM handshake, which only a service start goes through. A handled mode
    // exits on either outcome — the process is the one-shot, never a server:
    // falling through on success would turn the elevated installer into a
    // stray portable server fighting the service for the port.
    match installer::dispatch(std::env::args().skip(1)) {
        Some(Ok(())) => std::process::exit(0),
        Some(Err(error)) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
        None => {}
    }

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
