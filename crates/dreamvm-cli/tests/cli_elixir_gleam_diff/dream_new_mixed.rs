//! Mixed starters use the same assembly path as maintained DREAM applications.

use std::path::{Path, PathBuf};
use std::process::Command;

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
    (temp, project)
}

#[test]
fn erlang_starter_is_an_ordinary_rebar3_and_rust_project() {
    let (_temp, project) = generate("--erlang", "sample-service");

    assert_contains(&project.join("dreamvm.toml"), "kind = \"rebar3\"");
    assert_contains(&project.join("dreamvm.toml"), "runtime = \"otp\"");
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
}

#[test]
fn elixir_starter_is_an_ordinary_mix_and_rust_project() {
    let (_temp, project) = generate("--elixir", "sample-service");

    assert_contains(&project.join("dreamvm.toml"), "kind = \"mix\"");
    assert_contains(&project.join("dreamvm.toml"), "runtime = \"elixir\"");
    assert!(!project.join("dream.build.toml").exists());
    assert_contains(&project.join("mix.exs"), "SampleService.MixProject");
    assert_contains(
        &project.join("lib/sample_service.ex"),
        ":dreamvm_native.spawn_link(:dreamvm_counter",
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
    assert!(!project.join("dream.build.toml").exists());
    assert_contains(&project.join("gleam.toml"), "name = \"sample_service\"");
    assert_contains(
        &project.join("src/sample_service.gleam"),
        "spawn_link(DreamvmCounter",
    );
    assert!(project.join("manifest.toml").is_file());
    assert!(project.join("native/service/src/lib.rs").is_file());
    assert!(project.join("native/service/.cargo/config.toml").is_file());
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
fn elixir_starter_builds_and_runs_outside_its_source_tree() {
    let (_temp, project) = generate("--elixir", "sample-service");
    let deployed = assemble_and_deploy(&project);
    let clean = deployed.parent().expect("deployed binary has a parent");
    let output = Command::new(&deployed)
        .args(["elixir", "-e", "IO.inspect(SampleService.run())"])
        .current_dir(clean)
        .env_clear()
        .output()
        .expect("run assembled starter");
    assert!(
        output.status.success(),
        "application failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{:count, 42}\n");
}

#[test]
#[ignore = "builds a complete application executable"]
fn erlang_starter_builds_and_runs_outside_its_source_tree() {
    erlang_runtime_starter_builds_and_runs("--erlang");
}

#[test]
#[ignore = "builds a complete application executable"]
fn gleam_starter_builds_and_runs_outside_its_source_tree() {
    erlang_runtime_starter_builds_and_runs("--gleam");
}

fn erlang_runtime_starter_builds_and_runs(kind: &str) {
    let (_temp, project) = generate(kind, "sample-service");
    let deployed = assemble_and_deploy(&project);
    let clean = deployed.parent().expect("deployed binary has a parent");
    let output = Command::new(&deployed)
        .args([
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~p~n\", [sample_service:run()]), halt(0).",
        ])
        .current_dir(clean)
        .env_clear()
        .output()
        .expect("run assembled starter");
    assert!(
        output.status.success(),
        "application failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "{count,42}\n");
}

fn assemble_and_deploy(project: &Path) -> PathBuf {
    let binary = project.join("build/sample-service");
    let assembled = project.join("build/assembled");
    let output = Command::new(support::dream_bin())
        .args(["build", "--eject"])
        .arg(&assembled)
        .arg("--output")
        .arg(&binary)
        .current_dir(project)
        .output()
        .expect("assemble generated project");
    assert!(
        output.status.success(),
        "assembly failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let clean = project.join("clean-runtime");
    std::fs::create_dir(&clean).expect("create clean runtime directory");
    let deployed = clean.join("sample-service");
    std::fs::copy(&binary, &deployed).expect("copy assembled executable");
    deployed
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
