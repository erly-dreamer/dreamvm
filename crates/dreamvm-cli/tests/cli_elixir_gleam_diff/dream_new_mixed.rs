//! Mixed starters use the same assembly path as maintained DREAM applications.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

fn generate(kind: &str, name: &str) -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::TempDir::new().expect("create starter temp directory");
    let project = temp.path().join(name);
    let output = Command::new(support::dream_bin())
        .args(["new", kind])
        .arg(&project)
        .output()
        .expect("create mixed starter");
    assert!(
        output.status.success(),
        "starter failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let app = name.replace('-', "_");
    let next = format!("  dreamvm test\n  dreamvm dev\n  dreamvm build\n  ./build/{app} run\n");
    assert!(String::from_utf8_lossy(&output.stdout).contains(&next));
    assert_contains(
        &project.join("native/service/src/lib.rs"),
        "#[bif(module = \"dreamvm_math\", typed)]",
    );
    (temp, project)
}

#[test]
fn erlang_starter_is_an_ordinary_rebar3_and_rust_project() {
    let (_temp, project) = generate("--erlang", "sample-service");

    assert_contains(&project.join("dreamvm.toml"), "kind = \"rebar3\"");
    assert_contains(&project.join("dreamvm.toml"), "runtime = \"otp\"");
    assert_contains(
        &project.join("dreamvm.toml"),
        "entry = \"sample_service:run/0\"",
    );
    assert!(!project.join("dream.build.toml").exists());
    assert_contains(
        &project.join("native/service/Cargo.toml"),
        "name = \"sample-service-native\"",
    );
    assert!(project.join("native/service/.cargo/config.toml").is_file());
    assert!(project.join("native/service/Cargo.lock").is_file());
    assert_contains(
        &project.join("src/sample_service.erl"),
        "dreamvm_native:spawn_link(dreamvm_counter",
    );
    assert!(project.join("src/sample_service.app.src").is_file());
    assert!(project.join("rebar.config").is_file());
    assert_contains(
        &project.join("test/sample_service_tests.erl"),
        "?assertEqual(42, dreamvm_math:add(20, 22))",
    );
}

#[test]
fn elixir_starter_is_an_ordinary_mix_and_rust_project() {
    let (_temp, project) = generate("--elixir", "sample-service");

    assert_contains(&project.join("dreamvm.toml"), "kind = \"mix\"");
    assert_contains(&project.join("dreamvm.toml"), "runtime = \"elixir\"");
    assert_contains(
        &project.join("dreamvm.toml"),
        "entry = \"Elixir.SampleService:run/0\"",
    );
    assert!(!project.join("dream.build.toml").exists());
    assert_contains(&project.join("mix.exs"), "SampleService.MixProject");
    assert_contains(
        &project.join("lib/sample_service.ex"),
        "DreamVM.Native.spawn_link(:dreamvm_counter",
    );
    assert_contains(
        &project.join("test/sample_service_test.exs"),
        "assert :dreamvm_math.add(20, 22) == 42",
    );
    assert!(project.join("native/service/src/lib.rs").is_file());
    assert!(project.join("native/service/.cargo/config.toml").is_file());
    assert!(project.join("native/service/Cargo.lock").is_file());

    // `cargo check --offline` inside `native/service` must succeed out of the box
    // without running `dreamvm build` first.
    let target = support::dream_bin()
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm binary is below the Cargo target directory")
        .join("tests/mixed-starter-check");
    let checked = Command::new("cargo")
        .args(["check", "--offline"])
        .current_dir(project.join("native/service"))
        .env("CARGO_TARGET_DIR", target)
        .output()
        .expect("run cargo check inside native/service");
    assert!(
        checked.status.success(),
        "cargo check inside native/service failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
}

#[test]
fn gleam_starter_is_an_ordinary_gleam_and_rust_project() {
    let (_temp, project) = generate("--gleam", "sample-service");

    assert_contains(&project.join("dreamvm.toml"), "kind = \"gleam\"");
    assert_contains(&project.join("dreamvm.toml"), "runtime = \"otp\"");
    assert_contains(
        &project.join("dreamvm.toml"),
        "entry = \"sample_service:run/0\"",
    );
    assert!(!project.join("dream.build.toml").exists());
    assert_contains(&project.join("gleam.toml"), "name = \"sample_service\"");
    assert_contains(
        &project.join("src/sample_service.gleam"),
        "spawn_link(DreamvmCounter",
    );
    assert!(project.join("manifest.toml").is_file());
    assert!(project.join("native/service/src/lib.rs").is_file());
    assert!(project.join("native/service/.cargo/config.toml").is_file());
    assert_contains(
        &project.join("test/sample_service_test.gleam"),
        "assert add(20, 22) == 42",
    );
}

#[test]
fn mixed_modes_are_mutually_exclusive() {
    let temp = tempfile::TempDir::new().expect("create starter temp directory");
    let output = Command::new(support::dream_bin())
        .args(["new", "--erlang", "--elixir"])
        .arg(temp.path().join("ambiguous"))
        .output()
        .expect("run ambiguous starter command");

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
}

#[test]
#[ignore = "builds a complete application executable"]
fn elixir_starter_tests_and_runs_outside_its_source_tree() {
    test_and_run_starter("--elixir");
}

#[test]
#[ignore = "builds a complete application executable"]
fn erlang_starter_tests_and_runs_outside_its_source_tree() {
    test_and_run_starter("--erlang");
}

#[test]
#[ignore = "builds a complete application executable"]
fn gleam_starter_tests_and_runs_outside_its_source_tree() {
    test_and_run_starter("--gleam");
}

fn test_and_run_starter(kind: &str) {
    let (_temp, project) = generate(kind, "sample-service");
    let mut test = Command::new(support::dream_bin());
    test.arg("test").current_dir(&project);
    assert_success(test, Duration::from_secs(900), "dreamvm test");

    let mut build = Command::new(support::dream_bin());
    build.arg("build").current_dir(&project);
    assert_success(build, Duration::from_secs(1800), "dreamvm build");

    let clean = support::tempdir("mixed-starter-runtime");
    let deployed = clean.join("sample_service");
    std::fs::copy(project.join("build/sample_service"), &deployed)
        .expect("copy assembled executable");
    let mut run = Command::new(deployed);
    run.arg("run")
        .current_dir(&*clean)
        .env_clear()
        .env("TMPDIR", std::env::temp_dir())
        .env("ERL_CRASH_DUMP", "/dev/null");
    assert_success(run, Duration::from_secs(30), "deployed starter run");
}

fn assert_success(mut command: Command, timeout: Duration, label: &str) {
    let output = support::output_bounded(&mut command, timeout);
    assert!(
        output.status.success(),
        "{label} failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_contains(path: &Path, expected: &str) {
    let contents = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    assert!(
        contents.contains(expected),
        "{} does not contain {expected:?}:\n{contents}",
        path.display()
    );
}
