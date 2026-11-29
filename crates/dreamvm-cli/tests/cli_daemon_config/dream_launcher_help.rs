//! Help text of the namespaced and copied-application compatibility launchers.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::{DIALYZER_OTP29_OPTIONS, dreamvm_cli, help_mentions_option};
#[cfg(unix)]
use support::cli::{compat_path_symlink_dir, dream_path_command, path_with_prepended};

#[test]
fn namespaced_elixir_help_is_self_contained() {
    dreamvm_cli()
        .args(["elixir", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage: dreamvm elixir [options]"))
        .stdout(predicate::str::contains("--rpc-eval NODE"))
        .stdout(predicate::str::contains("first rotating log are ready"))
        .stdout(predicate::str::contains("RUN_ERL_LOG_GENERATIONS"))
        .stdout(predicate::str::contains("run_erl").not())
        .stdout(predicate::str::contains("to_erl").not())
        .stdout(predicate::str::contains("-extra").not())
        .stdout(predicate::str::contains("ADR").not())
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_iex_help_includes_inherited_options_without_external_cross_references() {
    dreamvm_cli()
        .args(["iex", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--dot-iex \"FILE\""))
        .stdout(predicate::str::contains("--rpc-eval NODE"))
        .stdout(predicate::str::contains("elixir --help").not())
        .stdout(predicate::str::contains("run_erl").not())
        .stdout(predicate::str::contains("to_erl").not())
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_compatibility_help_explains_each_launcher_without_booting_the_vm() {
    for (tool, expected) in [
        ("erl", "usual Erlang spelling"),
        ("erlc", "-describe-feature <feature>"),
        ("escript", "does not have a standalone help"),
        ("ct_run", "-no_auto_compile"),
        ("dialyzer", "--build_plt"),
        ("typer", "--annotate-in-place"),
        ("mix", "dreamvm mix help --search PATTERN"),
    ] {
        dreamvm_cli()
            .args([tool, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("Usage: dreamvm {tool}")))
            .stdout(predicate::str::contains(expected))
            .stdout(predicate::str::contains("ADR").not())
            .stdout(predicate::str::contains("CB-").not())
            .stdout(predicate::str::contains("DT-").not())
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn namespaced_dialyzer_help_covers_the_otp_29_option_model() {
    let output = dreamvm_cli()
        .args(["dialyzer", "--help"])
        .output()
        .expect("run namespaced Dialyzer help");
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).expect("Dialyzer help is UTF-8");

    for option in DIALYZER_OTP29_OPTIONS {
        assert!(
            help_mentions_option(&help, option),
            "missing Dialyzer option {option}"
        );
    }
    assert!(help.contains("--shell"), "missing launcher-level --shell");
    assert!(help.contains("DIALYZER_CONFIG"));
    for obsolete_or_internal in [
        "--files",
        "--src_code",
        "-pz",
        "--format",
        "--solver",
        "--resources",
    ] {
        assert!(
            !help.contains(obsolete_or_internal),
            "namespaced help advertises invalid or internal option {obsolete_or_internal}"
        );
    }
}

#[cfg(unix)]
#[test]
fn elixir_family_basename_help_matches_the_launcher_contract() {
    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    for (tool, usage) in [
        ("elixir", "Usage: elixir [options]"),
        ("elixirc", "Usage: elixirc [elixir switches]"),
        ("iex", "Usage: iex [options]"),
    ] {
        let mut command = dream_path_command(tool, &path);
        command.arg("--help");
        let output = command.output().expect("run compatibility help");
        assert_eq!(
            output.status.code(),
            Some(1),
            "{tool} launcher help exits 1"
        );
        assert!(output.stdout.is_empty(), "{tool} help writes to stderr");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(usage), "{tool} help:\n{stderr}");
        assert!(
            !stderr.starts_with("--help : Standalone options can't be combined"),
            "{tool} must print help instead of passing a standalone flag into the VM"
        );
    }
}

#[test]
fn namespaced_compatibility_help_uses_dream_invocations_and_standard_streams() {
    for tool in [
        "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "elixir", "elixirc", "iex", "mix",
    ] {
        dreamvm_cli()
            .args([tool, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::starts_with(format!(
                "Usage: dreamvm {tool}"
            )))
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn copied_application_help_uses_its_own_command_name() {
    let directory = tempfile::tempdir().expect("create copied application directory");
    let application = directory
        .path()
        .join(format!("guide{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(assert_cmd::cargo::cargo_bin("dreamvm"), &application)
        .expect("copy DREAM application executable");

    for tool in [
        "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "elixir", "elixirc", "iex", "mix",
    ] {
        let output = std::process::Command::new(&application)
            .args([tool, "--help"])
            .output()
            .unwrap_or_else(|error| panic!("run copied application {tool} help: {error}"));
        assert!(output.status.success(), "copied application {tool} help");
        assert!(output.stderr.is_empty(), "copied application {tool} stderr");
        let help = String::from_utf8(output.stdout).expect("compatibility help is UTF-8");
        assert!(
            help.starts_with(&format!("Usage: guide {tool}")),
            "copied application {tool} help used the wrong invocation:\n{help}"
        );
        assert!(
            !help.contains("Usage: dreamvm"),
            "copied application {tool} help leaked the stock executable name:\n{help}"
        );
        if tool == "mix" {
            assert!(
                !help.contains("dreamvm mix"),
                "copied application Mix examples leaked the stock executable name:\n{help}"
            );
        }
    }
}

#[test]
fn copied_application_native_help_does_not_assume_the_stock_executable_name() {
    let directory = tempfile::tempdir().expect("create copied application directory");
    let application = directory
        .path()
        .join(format!("guide{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(assert_cmd::cargo::cargo_bin("dreamvm"), &application)
        .expect("copy DREAM application executable");

    for command in [
        "run", "inspect", "daemon", "cluster", "doctor", "link", "build", "new", "check",
    ] {
        let output = std::process::Command::new(&application)
            .args([command, "--help"])
            .output()
            .unwrap_or_else(|error| panic!("run copied application {command} help: {error}"));
        assert!(output.status.success(), "copied application {command} help");
        assert!(
            output.stderr.is_empty(),
            "copied application {command} stderr"
        );
        let help = String::from_utf8(output.stdout).expect("native command help is UTF-8");
        assert!(
            help.contains(&format!("Usage: guide {command}")),
            "copied application {command} help used the wrong invocation:\n{help}"
        );
        assert!(
            !help.contains("dreamvm ") && !help.contains("`dreamvm` binary"),
            "copied application {command} help assumed the stock executable name:\n{help}"
        );
    }
}

#[test]
fn namespaced_erl_help_covers_common_runtime_controls_and_remote_shells() {
    let output = dreamvm_cli()
        .args(["erl", "--help"])
        .output()
        .expect("run namespaced Erlang help");
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).expect("Erlang help is UTF-8");

    for option in [
        "+S", "+A", "+P", "+Q", "+t", "+e", "+zdbbl", "+C", "+pc", "+fnl", "+fnu", "+fna", "+W",
    ] {
        assert!(
            help.contains(option),
            "missing Erlang runtime control {option}"
        );
    }
    assert!(help.contains("configure DREAM's runtime"));
    assert!(
        help.contains("-epmd COMMAND"),
        "missing custom EPMD launcher flag"
    );
    assert!(
        help.contains("-remsh NAME"),
        "missing Erlang remote-shell flag"
    );
    assert!(
        help.contains("assigns a hidden local name when none is given"),
        "remote-shell help must explain the unnamed-client behavior"
    );
}

#[test]
fn empty_namespaced_elixir_compilers_keep_the_launcher_failure_contract() {
    for tool in ["elixir", "elixirc"] {
        dreamvm_cli()
            .arg(tool)
            .assert()
            .code(1)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::starts_with(format!(
                "Usage: dreamvm {tool}"
            )));
    }
}

#[test]
fn every_project_command_names_its_manifest_the_same_way() {
    for command in [
        &["run"][..],
        &["build"],
        &["test"],
        &["check"],
        &["config", "check"],
        &["config", "effective"],
    ] {
        let output = dreamvm_cli()
            .args(command)
            .arg("--help")
            .output()
            .expect("run --help");
        let help = String::from_utf8_lossy(&output.stdout);
        let option = help
            .lines()
            .skip_while(|line| !line.trim_start().starts_with("--manifest <FILE>"))
            .take_while(|line| !line.trim_start().starts_with("--profile"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            option.contains("[aliases: --manifest-path]"),
            "dreamvm {}: {option:?}",
            command.join(" ")
        );
    }
}
