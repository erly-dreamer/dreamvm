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
fn source_bundle_excludes_text_and_cbor_crash_dumps() {
    let temp = tempfile::tempdir().unwrap();
    let dream = temp.path().join("dreamvm");
    let erly = temp.path().join("erly");
    for root in [&dream, &erly] {
        write(&root.join("Cargo.toml"), b"[workspace]\n");
        write(
            &root.join("crates/example/src/lib.rs"),
            b"pub fn run() {}\n",
        );
        write(&root.join("crates/example/erl_crash.dump"), b"text dump");
        write(
            &root.join("crates/example/erl_crash.dump.cbor"),
            b"cbor dump",
        );
        write(
            &root.join("crates/example/src/erl_crash.dump.cbor.txt"),
            b"source input",
        );
    }
    let bytes = build_support::pack_source_workspaces(&dream, &erly).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    for prefix in ["dreamvm", "erly"] {
        assert!(archive.by_name(&format!("{prefix}/Cargo.toml")).is_ok());
        assert!(
            archive
                .by_name(&format!("{prefix}/crates/example/src/lib.rs"))
                .is_ok()
        );
        assert!(
            archive
                .by_name(&format!(
                    "{prefix}/crates/example/src/erl_crash.dump.cbor.txt"
                ))
                .is_ok()
        );
        for name in ["erl_crash.dump", "erl_crash.dump.cbor"] {
            assert!(
                archive
                    .by_name(&format!("{prefix}/crates/example/{name}"))
                    .is_err()
            );
        }
    }
}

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
