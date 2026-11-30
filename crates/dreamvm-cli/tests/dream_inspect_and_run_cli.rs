//! CLI-level checks for `dreamvm inspect` and the argument validation of
//! `dreamvm run`.

mod support;

use support::cli::dreamvm_cli;

use std::path::Path;

fn factorial(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("factorial.beam");
    std::fs::write(
        &path,
        dreamvm_test_support::fixtures::fixture_bytes("factorial"),
    )
    .unwrap();
    path
}

#[test]
fn invalid_run_arguments_do_not_open_the_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("run.log");
    let manifest = dir.path().join("dreamvm.toml");
    std::fs::write(
        &manifest,
        format!("[logging]\nfile = {:?}\n", log.to_str().unwrap()),
    )
    .unwrap();

    dreamvm_cli()
        .current_dir(dir.path())
        .arg("run")
        .arg("--manifest")
        .arg(&manifest)
        .args(["factorial:fact/1", "1", "2"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("arity 1"));
    assert!(!log.exists(), "usage errors must not create the log file");
}

#[test]
fn compressed_inspector_input_is_bounded_by_the_shared_format_limit() {
    let dir = tempfile::tempdir().unwrap();
    // A gzip stream (one stored block) whose BEAM header declares a 2 GiB form.
    let mut bytes = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 1, 12, 0, 0xf3, 0xff];
    bytes.extend_from_slice(b"FOR1\x7f\xff\xff\xffBEAM");
    bytes.extend_from_slice(&[0; 8]);
    let path = dir.path().join("bomb.beam");
    std::fs::write(&path, bytes).unwrap();

    for what in ["chunks", "atoms"] {
        dreamvm_cli()
            .args(["inspect", what])
            .arg(&path)
            .assert()
            .code(3)
            .stderr(predicates::str::contains("error:"));
    }
}

#[test]
fn inspect_ir_rejects_a_module_name_the_file_does_not_define() {
    let dir = tempfile::tempdir().unwrap();
    let path = factorial(dir.path());

    dreamvm_cli()
        .args(["inspect", "ir"])
        .arg(&path)
        .arg("other:fact/1")
        .assert()
        .code(3)
        .stderr(predicates::str::contains("defines module `factorial`"));
    dreamvm_cli()
        .args(["inspect", "ir"])
        .arg(&path)
        .arg("factorial:fact/1")
        .assert()
        .success()
        .stdout(predicates::str::starts_with("factorial:fact/1:\n"));
}

#[cfg(unix)]
#[test]
fn inspect_reports_a_failed_stdout_write_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let path = factorial(dir.path());
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("/dev/full");

    let output = std::process::Command::new(support::dream_bin())
        .args(["inspect", "atoms"])
        .arg(&path)
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot write output"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn chunk_summary_succeeds_when_only_executable_admission_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = dreamvm_test_support::fixtures::fixture_bytes("factorial").to_vec();
    let at = bytes.windows(4).position(|w| w == b"Code").unwrap();
    let size = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
    for byte in &mut bytes[at + 8 + 20..at + 8 + size] {
        *byte = 0xff;
    }
    let path = dir.path().join("unloadable.beam");
    std::fs::write(&path, bytes).unwrap();

    dreamvm_cli()
        .args(["inspect", "chunks"])
        .arg(&path)
        .assert()
        .success()
        .stdout(predicates::str::starts_with("Module: factorial\n"));
    dreamvm_cli()
        .args(["inspect", "ir"])
        .arg(&path)
        .arg("factorial:fact/1")
        .assert()
        .code(3);
}
