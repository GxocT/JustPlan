//! The client build script: stages the server binary for the portable
//! upgrade (design D11).
//!
//! The upgrade replaces the locked `justplan-server.exe` after shutting the
//! mismatched server down, so the client carries its own copy of the new
//! server binary. The copy is staged here from the workspace server binary of
//! the same profile; a build where that binary is not there yet simply carries
//! no copy, and the upgrade action says so instead of failing the build. The
//! release flow builds the server first (`beforeBuildCommand`), so a release
//! always carries the copy.

use std::path::{Path, PathBuf};

fn main() {
    stage_embedded_server();
    tauri_build::build();
}

/// Copies the profile-matching server binary into `OUT_DIR` when it exists and
/// announces the staged copy with a cfg. The source path is tracked whether or
/// not it exists, so a build that runs before the server binary appears picks
/// the copy up on the next build without a manual clean.
fn stage_embedded_server() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let source = manifest
        .join("target")
        .join(profile)
        .join("justplan-server.exe");

    println!("cargo:rerun-if-changed={}", source.display());
    // The cfg is emitted on every run so the check-cfg list stays stable.
    println!("cargo:rustc-check-cfg=cfg(justplan_embedded_server)");

    if !source.is_file() {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let staged = out_dir.join("justplan-server.exe");
    // Copy only when the content differs, so a rebuilt server with identical
    // bytes does not needlessly invalidate the client build.
    if read(&source) != read(&staged) {
        std::fs::copy(&source, &staged)
            .unwrap_or_else(|error| panic!("the server binary could not be staged: {error}"));
    }
    println!("cargo:rustc-cfg=justplan_embedded_server");
}

/// The file's bytes, or `None` when it cannot be read.
fn read(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}
