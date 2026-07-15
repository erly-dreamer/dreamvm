//! The native starter is copyable, uses the public SDK, and tests successfully.

use std::process::Command;

fn dream_bin() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

#[test]
fn help_describes_each_explicit_project_kind() {
    let output = Command::new(dream_bin())
        .args(["new", "--help"])
        .output()
        .expect("run dreamvm new --help");

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).expect("new help is UTF-8");
    assert!(help.contains("--native"));
    assert!(help.contains("--erlang"));
    assert!(help.contains("--elixir"));
    assert!(help.contains("--gleam"));
    assert!(help.contains("--name <NAME>"));
    assert!(help.contains("Rust only"));
    assert!(help.contains("rebar3 application"));
    assert!(help.contains("Mix application"));
    assert!(help.contains("Gleam application"));
}

#[test]
fn native_starter_tests_as_an_external_project() {
    let temp = tempfile::TempDir::new().expect("create starter temp directory");
    let project = temp.path().join("sample-service");

    let output = Command::new(dream_bin())
        .args(["new", "--native"])
        .arg(&project)
        .output()
        .expect("create native starter");
    assert!(
        output.status.success(),
        "starter failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("starter output is UTF-8");
    assert!(stdout.contains("Created native DREAM project `sample-service`"));
    assert!(stdout.contains("cargo test"));

    let manifest = std::fs::read_to_string(project.join("Cargo.toml"))
        .expect("generated Cargo.toml is readable");
    assert!(manifest.contains("default-features = false"));
    assert!(manifest.contains("features = [\"native-processes\"]"));
    assert!(manifest.contains("dreamvm-test"));
    assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm-native"));
    assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm-test"));
    assert!(!manifest.contains(env!("CARGO_MANIFEST_DIR")));
    assert!(project.join("src/lib.rs").is_file());
    assert!(project.join("tests/calculator.rs").is_file());
    assert!(project.join("README.md").is_file());
    assert_eq!(
        std::fs::read(project.join("Cargo.lock")).expect("generated lockfile is readable"),
        std::fs::read(project.join(".dreamvm/source/dreamvm/Cargo.lock"))
            .expect("bundled lockfile is readable"),
        "the starter must begin with the dependency graph bundled by its dreamvm binary"
    );
    assert!(
        project
            .join(".dreamvm/source/dreamvm/crates/dreamvm-native/Cargo.toml")
            .is_file(),
        "starter must carry the SDK instead of referring to the generator checkout"
    );

    let target = dream_bin()
        .parent()
        .and_then(std::path::Path::parent)
        .expect("dreamvm binary is below the Cargo target directory")
        .join("tests/native-starter");
    let tested = Command::new("cargo")
        .arg("test")
        .arg("--offline")
        .current_dir(&project)
        .env("CARGO_TARGET_DIR", target)
        .output()
        .expect("run generated cargo test");
    assert!(
        tested.status.success(),
        "generated cargo test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&tested.stdout),
        String::from_utf8_lossy(&tested.stderr)
    );
}

#[test]
fn native_starter_refuses_to_overwrite_a_destination() {
    let temp = tempfile::TempDir::new().expect("create starter temp directory");
    let project = temp.path().join("existing");
    std::fs::create_dir(&project).expect("create existing destination");
    std::fs::write(project.join("keep.txt"), "keep me\n").expect("write existing file");

    let output = Command::new(dream_bin())
        .args(["new", "--native"])
        .arg(&project)
        .output()
        .expect("run starter against existing destination");

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("destination already exists"));
    assert_eq!(
        std::fs::read_to_string(project.join("keep.txt")).unwrap(),
        "keep me\n"
    );
}
