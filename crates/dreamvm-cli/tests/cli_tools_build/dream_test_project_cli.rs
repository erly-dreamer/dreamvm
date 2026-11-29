//! `dreamvm test` exit contract: 2 only for an invalid invocation, 1 for a
//! failing suite or a failed preparation step.

use assert_cmd::Command;
use predicates::prelude::*;

fn dreamvm() -> Command {
    Command::cargo_bin("dreamvm").expect("dreamvm binary builds")
}

fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    dir
}

#[test]
fn a_failing_rust_test_exits_1() {
    let dir = repository();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"pricing\"\nruntime = \"none\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"pricing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "#[test]\nfn total_is_right() { assert_eq!(1 + 1, 3); }\n",
    )
    .unwrap();
    dreamvm()
        .arg("test")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .code(1);
}

#[test]
fn cargo_test_reads_the_cargo_configuration_beside_the_rust_manifest() {
    let dir = repository();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"pricing\"\nruntime = \"none\"\n[rust]\nmanifest = \"native/pricing/Cargo.toml\"\n",
    )
    .unwrap();
    let crate_dir = dir.path().join("native/pricing");
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    std::fs::create_dir_all(crate_dir.join(".cargo")).unwrap();
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\nname = \"pricing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(
        crate_dir.join(".cargo/config.toml"),
        "[env]\nPRICING_CONFIG = \"native\"\n",
    )
    .unwrap();
    std::fs::write(
        crate_dir.join("src/lib.rs"),
        "#[test]\nfn reads_its_cargo_config() { assert_eq!(env!(\"PRICING_CONFIG\"), \"native\"); }\n",
    )
    .unwrap();
    dreamvm()
        .arg("test")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .success();
}

#[test]
fn a_failed_beam_preparation_exits_1() {
    let dir = repository();
    std::fs::write(
        dir.path().join("dreamvm.toml"),
        "[project]\nname = \"broken\"\nruntime = \"otp\"\nbeam = { kind = \"rebar3\", tool = \"missing-rebar3\" }\n",
    )
    .unwrap();
    dreamvm()
        .arg("test")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("rebar3"));
}

#[test]
fn an_invalid_invocation_exits_2() {
    let dir = repository();
    dreamvm()
        .arg("test")
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("dreamvm init"));
}

#[test]
fn an_invalid_sim_seed_is_a_usage_error_before_any_work() {
    let dir = repository();
    dreamvm()
        .args(["test", "--sim", "--seed", "bogus"])
        .current_dir(dir.path())
        .env_remove("DREAMVM_CONFIG")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--seed"))
        .stderr(predicate::str::contains("invalid seed"));
}
