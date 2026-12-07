//! End-to-end `dreamvm check --lint` behavior (docs/reference/native-lints.md):
//! the catalog queries (`--explain-lint` / `--list-lints`), the warn-vs-deny
//! exit contract, and the scanner-only path mode, driven through the real binary.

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
        .args(["check", "--explain-lint", "DVM-L010"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DVM-L010"))
        .stdout(predicate::str::contains("panic-in-drop"))
        .stdout(predicate::str::contains("lifecycle.md"))
        .stdout(predicate::str::contains("#[allow(dreamvm::l010)]"));
}

#[test]
fn explain_accepts_a_short_id_form() {
    dreamvm()
        .args(["check", "--explain", "l1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DVM-L001"));
}

#[test]
fn explain_rejects_an_unknown_lint_with_usage_exit() {
    dreamvm()
        .args(["check", "--explain", "DVM-L999"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unknown lint"));
}

#[test]
fn list_prints_the_whole_catalog_including_the_reserved_l050() {
    dreamvm()
        .args(["check", "--list-lints"])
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
        .args(["check", "--lint"])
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
        .args(["check", "--lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .code(1)
        .stderr(predicate::str::contains("error [DVM-L010]"));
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
        .args(["check", "--lint", "--deny-lints"])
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
        .args(["check", "--lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .success(); // the sole finding is suppressed, so deny has nothing to fail on
}

#[test]
fn bare_check_outside_a_project_explains_how_to_check_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    dreamvm()
        .arg("check")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no `dreamvm.toml` found"))
        .stderr(predicate::str::contains("dreamvm check --lint PATH"));
}

#[test]
fn bare_check_in_a_project_runs_config_and_lint_phases() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"guarded\"\nruntime = \"none\"\n\n[rust]\nmanifest = \"Cargo.toml\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"guarded\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), PANIC_IN_DROP).unwrap();
    dreamvm()
        .args(["check", "--no-compile", "--deny-lints"])
        .current_dir(dir.path().join("src"))
        .env_remove("DREAMVM_CONFIG")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("config ok"))
        .stderr(predicate::str::contains("DVM-L010"));
}

#[test]
fn the_retired_lint_verb_is_an_unknown_subcommand() {
    dreamvm()
        .args(["lint", "--list"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

#[test]
fn bare_check_type_checks_a_virtual_workspace_without_root_sources() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"shop\"\nruntime = \"none\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"pricing\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("pricing/src")).unwrap();
    std::fs::write(
        dir.path().join("pricing/Cargo.toml"),
        "[package]\nname = \"pricing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("pricing/src/lib.rs"),
        "pub fn total() -> u32 { \"not a number\" }\n",
    )
    .unwrap();
    dreamvm()
        .arg("check")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .code(1)
        .stderr(predicate::str::contains("mismatched types"));
}

#[test]
fn a_file_that_cannot_be_parsed_is_incomplete_coverage_not_a_clean_pass() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ok.rs"), "pub fn add(a: u8) -> u8 { a }\n").unwrap();
    std::fs::write(dir.path().join("broken.rs"), "fn (\n").unwrap();

    // Warn mode keeps the run green but states what the result covers.
    dreamvm()
        .args(["check", "--lint"])
        .arg(dir.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("broken.rs"))
        .stderr(predicate::str::contains(
            "1 file scanned, 1 skipped; coverage is incomplete",
        ))
        .stderr(predicate::str::contains("no findings").not());

    // Under deny the gap is its own failure (the load-error status, distinct from findings = 1).
    dreamvm()
        .args(["check", "--lint", "--deny-lints"])
        .arg(dir.path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains("failing under --deny-lints"));
}

#[test]
fn a_scan_that_covered_no_file_fails_instead_of_reporting_no_findings() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.rs"), "fn (\n").unwrap();
    dreamvm()
        .args(["check", "--lint"])
        .arg(dir.path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains("no Rust source was scanned"))
        .stderr(predicate::str::contains("no findings").not());
}
