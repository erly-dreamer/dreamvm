//! `dreamvm build` refuses the compiler flags Cargo will see only when they
//! end up selecting `panic = "abort"`: the environment's, then the manifest's.

use std::process::Command;
use std::time::Duration;

use crate::support;

/// Run `dreamvm build` for a project whose `[rust]` has `manifest_flags` (a TOML
/// array body), with `env` set, and return the build's stderr and whether it
/// refused panic=abort. The project's Rust manifest does not exist, so a build
/// the guard lets through stops right after it, without compiling anything.
fn build(env: &[(&str, &str)], manifest_flags: &str) -> (String, bool) {
    let project = tempfile::Builder::new()
        .prefix("dream-panic-flags-")
        .tempdir()
        .expect("project dir");
    let manifest = project.path().join("dreamvm.toml");
    std::fs::write(
        &manifest,
        format!(
            "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"absent/Cargo.toml\"\nrustflags = [{manifest_flags}]\n[build]\nsnapshot = false\n"
        ),
    )
    .unwrap();
    let mut command = Command::new(support::dream_bin());
    command
        .args(["build", "--manifest"])
        .arg(&manifest)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("RUST_LOG", "off");
    for (name, value) in env {
        command.env(name, value);
    }
    let run = support::run_bounded(command, Duration::from_secs(120));
    assert!(!run.timed_out, "dreamvm build timed out:\n{}", run.stderr);
    let refused = run.stderr.contains("refuses `-C panic=abort`");
    if refused {
        assert_eq!(run.code(), 2, "a refusal is a usage error:\n{}", run.stderr);
    } else {
        assert!(run.stderr.contains("does not exist"), "{}", run.stderr);
    }
    (run.stderr, refused)
}

#[test]
fn an_abort_in_rustflags_is_refused_and_names_its_source() {
    let (stderr, refused) = build(&[("RUSTFLAGS", "-C panic=abort")], "");
    assert!(refused, "{stderr}");
    assert!(stderr.contains("RUSTFLAGS"), "{stderr}");
}

#[test]
fn an_abort_in_the_manifest_is_refused_and_names_the_manifest() {
    let (stderr, refused) = build(&[], "\"-C\", \"panic=abort\"");
    assert!(refused, "{stderr}");
    assert!(
        stderr.contains("rust.rustflags in dreamvm.toml"),
        "{stderr}"
    );
}

#[test]
fn a_later_manifest_unwind_overrides_an_environment_abort() {
    let (stderr, refused) = build(
        &[("RUSTFLAGS", "-C panic=abort")],
        "\"-C\", \"panic=unwind\"",
    );
    assert!(!refused, "{stderr}");
}

#[test]
fn an_abort_in_encoded_rustflags_is_refused() {
    let (stderr, refused) = build(&[("CARGO_ENCODED_RUSTFLAGS", "-C\u{1f}panic=abort")], "");
    assert!(refused, "{stderr}");
    assert!(stderr.contains("CARGO_ENCODED_RUSTFLAGS"), "{stderr}");
}

#[test]
fn encoded_rustflags_replace_plain_rustflags() {
    let (stderr, refused) = build(
        &[
            ("CARGO_ENCODED_RUSTFLAGS", "-C\u{1f}opt-level=1"),
            ("RUSTFLAGS", "-C panic=abort"),
        ],
        "",
    );
    assert!(!refused, "Cargo ignores RUSTFLAGS here:\n{stderr}");
}
