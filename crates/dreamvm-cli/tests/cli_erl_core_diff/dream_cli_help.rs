//! Global flags, help surfaces, and `doctor`.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;

// ---------------------------------------------------------------------------
// Global flags
// ---------------------------------------------------------------------------

#[test]
fn version_flag_exits_0() {
    dreamvm_cli().arg("--version").assert().success();
}

#[test]
fn help_flag_exits_0() {
    dreamvm_cli()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Project Workflow:"))
        .stdout(predicate::str::contains("Operations & Runtime:"))
        .stdout(predicate::str::contains("Debugging & Inspection:"))
        .stdout(predicate::str::contains(
            "Erlang    erl, erlc, escript, ct_run, dialyzer, typer",
        ))
        .stdout(predicate::str::contains(
            "Elixir    elixir, elixirc, iex, mix",
        ))
        .stdout(predicate::str::contains("CB-").not())
        .stdout(predicate::str::contains("DT-").not())
        .stdout(predicate::str::contains("E1 assembly").not());
}

#[test]
fn otp_discovery_sentinel_only_refuses_the_erl_probe() {
    // The probe sets exactly `1`; other values and non-`erl` commands run normally.
    for value in ["", "0", "1"] {
        dreamvm_cli()
            .env("DREAMVM_OTP_DISCOVERY", value)
            .arg("--help")
            .assert()
            .success();
    }
    for probe in [
        &["-noshell", "-eval", "halt()."][..],
        &["erl", "-noshell", "-eval", "halt()."][..],
    ] {
        dreamvm_cli()
            .env("DREAMVM_OTP_DISCOVERY", "1")
            .args(probe)
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot use it for OTP discovery"));
    }
}

#[test]
fn run_help_exits_0() {
    dreamvm_cli()
        .args(["run", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "<module:function/arity> [terms...]",
        ))
        .stdout(predicate::str::contains("[-- <APP_ARGS>...]"))
        .stdout(predicate::str::contains("ADR").not())
        .stdout(predicate::str::contains("dreamvm-cli").not());
}

#[test]
fn inspect_help_exits_0() {
    dreamvm_cli()
        .args(["inspect", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("native-costs").not())
        .stdout(predicate::str::contains("rustler-compatibility"));
}

#[test]
fn daemon_help_is_written_for_operators() {
    dreamvm_cli()
        .args(["daemon", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Erlang runtime flags that a release wrapper may pass",
        ))
        .stdout(predicate::str::contains(
            "kernel application's `shutdown_timeout` setting may supply",
        ))
        .stdout(predicate::str::contains("ADR").not())
        .stdout(predicate::str::contains("Phase").not())
        .stdout(predicate::str::contains("dreamvm-cli").not());
}

#[cfg(unix)]
#[test]
fn copied_embedded_binary_doctor_needs_no_checkout_or_external_beam_tools() {
    let sandbox = tempfile::tempdir().expect("doctor sandbox");
    let copied_binary = sandbox.path().join("myapp");
    std::fs::copy(assert_cmd::cargo::cargo_bin("dreamvm"), &copied_binary)
        .expect("copy assembled-style executable");

    let empty_path = sandbox.path().join("empty-path");
    let home = sandbox.path().join("home");
    std::fs::create_dir_all(&empty_path).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let mut command = std::process::Command::new(&copied_binary);
    command
        .args(["doctor", "--epmd-address", "127.0.0.1:0"])
        .current_dir(sandbox.path())
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &empty_path);
    let output = command.output().expect("run copied executable doctor");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "a validated embedded runtime is self-contained\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("PASS  runtime profile: elixir"), "{stdout}");
    assert!(
        stdout.contains("validated embedded OTP and Elixir"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "PASS  runtime overrides: none; using the executable's selected runtime profile"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("PASS  build provenance: no `dreamvm build` provenance stamp"),
        "{stdout}"
    );
    assert!(
        stdout.contains("PASS  development toolchain: not requested"),
        "{stdout}"
    );
    assert!(!stdout.contains("FAIL"), "{stdout}");
    assert!(!stdout.contains("mise.toml"), "{stdout}");
    assert!(!stdout.contains("`erl` not found"), "{stdout}");
    assert!(stderr.is_empty(), "doctor stderr:\n{stderr}");
}

#[cfg(unix)]
#[test]
fn doctor_checks_external_beam_tools_only_for_an_explicit_development_manifest() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = tempfile::tempdir().expect("doctor development sandbox");
    let tools = sandbox.path().join("tools");
    let home = sandbox.path().join("home");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let erl = tools.join("erl");
    std::fs::write(&erl, "#!/bin/sh\nprintf '29\\n'\n").unwrap();
    std::fs::set_permissions(&erl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mise_toml = sandbox.path().join("mise.toml");
    std::fs::write(&mise_toml, "[tools]\nerlang = \"29.0.5\"\n").unwrap();

    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
    command
        .args(["doctor", "--epmd-address", "127.0.0.1:0", "--mise-toml"])
        .arg(&mise_toml)
        .current_dir(sandbox.path())
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &tools);
    let output = command.output().expect("run development doctor");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success(), "doctor output:\n{stdout}");
    assert!(
        stdout.contains(
            "PASS  development toolchain: pinned OTP 29.0.5, active `erl` reports OTP 29 \
             (major release compared)"
        ),
        "{stdout}"
    );
}

#[test]
fn doctor_help_separates_runtime_and_development_requirements() {
    dreamvm_cli()
        .args(["doctor", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Embedded and assembled executables do not need",
        ))
        .stdout(predicate::str::contains("external `erl` at runtime"));
}

#[test]
fn beam_project_tool_selection_and_runtime_boundary_are_documented() {
    let output = dreamvm_cli()
        .args(["build", "--help"])
        .output()
        .expect("run dreamvm build --help");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("build help is UTF-8");
    let help_words = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("`[[project.beam_projects]] kind = \"gleam\"`"));
    assert!(help.contains("gleam export erlang-shipment"));
    assert!(help.contains("--scratch-dir <DIR>"));
    assert!(help.contains("--locked"));
    assert!(help.contains("DREAMVM_BUILD_SCRATCH_DIR"));
    assert!(help_words.contains("Omitted rebar3 and Gleam tools use the versions pinned by DREAM"));
    assert!(
        help_words
            .contains("imports a matching host executable or downloads a checked official release")
    );
    assert!(help_words.contains("persistent content-addressed cache"));
    assert!(help_words.contains("Later builds reuse the verified object"));
    assert!(help_words.contains("An explicit `tool` remains a build-host override"));
    assert!(help_words.contains("resulting executable contains the produced OTP applications"));
    assert!(help_words.contains("not the producer tools"));

    dreamvm_cli()
        .arg("gleam")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand 'gleam'"));
}

#[test]
fn locked_build_requires_a_committed_cargo_lock_for_rust_projects() {
    let project = tempfile::tempdir().expect("temporary project");
    let manifest = project.path().join("dreamvm.toml");
    std::fs::create_dir_all(project.path().join("native/src")).expect("create native src");
    std::fs::write(
        project.path().join("native/Cargo.toml"),
        "[workspace]\n[package]\nname = \"probe_native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(project.path().join("native/src/lib.rs"), "").expect("write lib.rs");
    std::fs::write(
        &manifest,
        "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"native/Cargo.toml\"\n",
    )
    .expect("write build manifest");

    dreamvm_cli()
        .args(["build", "--locked", "--manifest"])
        .arg(&manifest)
        .assert()
        .code(5)
        .stderr(predicate::str::contains("--locked requires a readable"))
        .stderr(predicate::str::contains("Cargo.lock"));
}
