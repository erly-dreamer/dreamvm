//! Deterministic contracts for the `dreamvm-cli` build script's workspace
//! source archive and forwarded embedded runtime features.

#![allow(missing_docs)]

#[path = "../build_support.rs"]
mod build_support;

use std::path::Path;

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("fixture file has a parent")).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn source_bundle_excludes_crash_dumps_with_any_suffix() {
    let temp = tempfile::tempdir().unwrap();
    let dream = temp.path().join("dreamvm");
    write(&dream.join("Cargo.toml"), b"[workspace]\n");
    write(&dream.join("Cargo.lock"), b"version = 4\n");
    write(
        &dream.join("crates/example/src/lib.rs"),
        b"pub fn run() {}\n",
    );
    let dump_names = [
        "erl_crash.dump",
        "erl_crash.dump.cbor",
        "erl_crash.dump.1234",
    ];
    for name in dump_names {
        write(&dream.join("crates/example/src").join(name), b"crash dump");
    }
    write(
        &dream.join("crates/example/src/erl_crash.dump_notes.txt"),
        b"source input",
    );
    let bytes = build_support::pack_source_workspace(&dream).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert!(archive.by_name("dreamvm/Cargo.toml").is_ok());
    assert!(archive.by_name("dreamvm/crates/example/src/lib.rs").is_ok());
    assert!(
        archive
            .by_name("dreamvm/crates/example/src/erl_crash.dump_notes.txt")
            .is_ok()
    );
    for name in dump_names {
        assert!(
            archive
                .by_name(&format!("dreamvm/crates/example/src/{name}"))
                .is_err()
        );
    }
}

#[test]
fn source_bundle_requires_workspace_manifests() {
    let temp = tempfile::tempdir().unwrap();
    let dream = temp.path().join("dreamvm");
    write(&dream.join("Cargo.toml"), b"[workspace]\n");
    write(
        &dream.join("crates/example/src/lib.rs"),
        b"pub fn run() {}\n",
    );

    let error = build_support::pack_source_workspace(&dream).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(error.to_string().contains("Cargo.lock"), "{error}");
    let error = build_support::emit_source_rerun_and_stamp(0, &dream).unwrap_err();
    assert!(error.to_string().contains("Cargo.lock"), "{error}");

    write(&dream.join("Cargo.lock"), b"version = 4\n");
    std::fs::remove_file(dream.join("Cargo.toml")).unwrap();
    let error = build_support::pack_source_workspace(&dream).unwrap_err();
    assert!(error.to_string().contains("Cargo.toml"), "{error}");
}

/// The forwarded `embedded-otp` feature exposes the production archive: this
/// test only pins the forwarding (the constant is wired through) and that the
/// archive carries the measured production policy label with real bytes.
/// Entry-level membership and compression are validated where the archive is
/// produced, in `dreamvm-embedded-bundles`' own `build_archive_policy` suite.
#[cfg(feature = "embedded-otp")]
#[test]
fn forwarded_embedded_otp_feature_exposes_production_archive() {
    assert_eq!(
        dreamvm_embedded_bundles::OTP_ZIP_POLICY,
        Some("boot-beams-stored"),
        "dreamvm-cli's forwarded embedded-otp feature must use the measured production archive policy"
    );
    let archive = dreamvm_embedded_bundles::embedded_otp_zip()
        .expect("embedded-otp feature must populate the OTP archive");
    assert!(!archive.is_empty());
}
