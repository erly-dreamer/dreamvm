//! End-to-end `dreamvm lint` behavior (E6, docs/rust-interop/13-lints.md):
//! the catalog queries (`--explain` / `--list`) and the warn-vs-deny exit
//! contract, driven through the real binary.

use assert_cmd::Command;
use predicates::prelude::*;

/// A native crate source that trips exactly one warn lint (panic in a Drop).
const PANIC_IN_DROP: &str = "struct Guard;\nimpl Drop for Guard {\n    fn drop(&mut self) {\n        panic!(\"boom\");\n    }\n}\n";

fn dreamvm() -> Command {
    Command::cargo_bin("dreamvm").expect("dreamvm binary builds")
}

#[test]
fn explain_renders_the_page_for_a_known_lint() {
    dreamvm()
        .args(["lint", "--explain", "DVM-L010"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DVM-L010"))
        .stdout(predicate::str::contains("panic-in-drop"))
        .stdout(predicate::str::contains("05-lifecycle.md"))
        .stdout(predicate::str::contains("#[allow(dreamvm::l010)]"));
}

#[test]
fn explain_accepts_a_short_id_form() {
    dreamvm()
        .args(["lint", "--explain", "l1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DVM-L001"));
}

#[test]
fn explain_rejects_an_unknown_lint_with_usage_exit() {
    dreamvm()
        .args(["lint", "--explain", "DVM-L999"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unknown lint"));
}

#[test]
fn list_prints_the_whole_catalog_including_the_reserved_l050() {
    dreamvm()
        .args(["lint", "--list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DVM-L001"))
        .stdout(predicate::str::contains("DVM-L050"))
        .stdout(predicate::str::contains("vec-u8-encoded-as-list"));
}

#[test]
fn warn_by_default_reports_but_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), PANIC_IN_DROP).unwrap();
    dreamvm()
        .args(["lint"])
        .arg(dir.path())
        .assert()
        .success() // warn-by-default never fails
        .stderr(predicate::str::contains("DVM-L010"))
        .stderr(predicate::str::contains("warning"));
}

#[test]
fn deny_lints_turns_a_finding_into_a_nonzero_exit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), PANIC_IN_DROP).unwrap();
    dreamvm()
        .args(["lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .code(1)
        .stderr(predicate::str::contains("error"));
}

#[test]
fn a_clean_crate_passes_even_under_deny() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub fn add(a: u8, b: u8) -> u8 { a + b }\n",
    )
    .unwrap();
    dreamvm()
        .args(["lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("no findings"));
}

#[test]
fn item_level_allow_suppresses_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    // The allow rides the Drop impl (the item the finding is inside).
    let src = "struct Guard;\n#[allow(dreamvm::l010)]\nimpl Drop for Guard {\n    fn drop(&mut self) { panic!(\"boom\"); }\n}\n";
    std::fs::write(dir.path().join("lib.rs"), src).unwrap();
    dreamvm()
        .args(["lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .success(); // the sole finding is suppressed, so deny has nothing to fail on
}
