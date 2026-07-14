//! Windows coverage for `dreamvm link` executable entries.

#![cfg(windows)]

use std::path::PathBuf;
use std::process::Command;

fn test_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

#[test]
fn link_creates_executable_entries_that_dispatch_by_bare_name() {
    let directory = tempfile::tempdir().expect("create command directory");
    let binary = test_binary();

    let first = Command::new(&binary)
        .arg("link")
        .arg(directory.path())
        .output()
        .expect("run dreamvm link");
    assert!(
        first.status.success(),
        "dreamvm link failed: {}{}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );

    let erl = directory.path().join("erl.exe");
    assert!(erl.is_file(), "dreamvm link did not create erl.exe");
    let help = Command::new("erl")
        .arg("--help")
        .env("PATH", directory.path())
        .output()
        .expect("find and execute erl.exe by its bare command name");
    assert!(
        help.status.success(),
        "erl.exe did not dispatch successfully: {}{}",
        String::from_utf8_lossy(&help.stdout),
        String::from_utf8_lossy(&help.stderr)
    );

    let second = Command::new(&binary)
        .arg("link")
        .arg(directory.path())
        .output()
        .expect("run dreamvm link again");
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stdout).contains("exists (ok)"));
}

#[test]
fn force_refuses_an_unowned_executable() {
    let directory = tempfile::tempdir().expect("create command directory");
    let erl = directory.path().join("erl.exe");
    std::fs::write(&erl, b"not DREAM").expect("write unrelated erl.exe");

    let output = Command::new(test_binary())
        .args(["link", "--force"])
        .arg(directory.path())
        .output()
        .expect("run dreamvm link --force");
    assert!(!output.status.success());
    assert_eq!(std::fs::read(erl).unwrap(), b"not DREAM");
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot establish ownership"));
}
