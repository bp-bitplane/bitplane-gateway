//! Embeds the daemon the local host runs: the `bitplane-sessiond` binary
//! named by `BPG_DAEMON` (see `scripts/build-daemon.sh`), and its version as
//! `BPG_DAEMON_VERSION`. Without `BPG_DAEMON` the payload is empty and the
//! local host fails with `error { phase: install }`.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=BPG_DAEMON");
    println!("cargo:rerun-if-env-changed=BPG_DAEMON_VERSION");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("daemon");
    let daemon = std::env::var_os("BPG_DAEMON").filter(|path| !path.is_empty());
    let version = match &daemon {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", PathBuf::from(path).display());
            std::fs::copy(path, &out).expect("BPG_DAEMON is readable");
            std::env::var("BPG_DAEMON_VERSION")
                .ok()
                .unwrap_or_else(|| version_of(path))
        }
        None => {
            std::fs::write(&out, b"").unwrap();
            std::env::var("BPG_DAEMON_VERSION").unwrap_or_default()
        }
    };
    println!("cargo:rustc-env=BPG_DAEMON_VERSION={version}");
}

/// What `<daemon> version` reports; a cross-compiled daemon can't run here,
/// so it needs `BPG_DAEMON_VERSION` instead.
fn version_of(daemon: &std::ffi::OsStr) -> String {
    let output = Command::new(daemon)
        .arg("version")
        .output()
        .expect("BPG_DAEMON runs here; set BPG_DAEMON_VERSION when cross-compiling");
    assert!(output.status.success(), "`BPG_DAEMON version` failed");
    let line: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("`version` prints one JSON line");
    line["version"]
        .as_str()
        .expect("`version` has a version")
        .to_string()
}
