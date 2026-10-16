//! Integration tests for `dreamvm-cli` using `assert_cmd`.
//!
//! These tests drive the real binary and verify exit codes and stdout/stderr.
//! All tests use the committed `.beam` fixtures from `dreamvm-test-fixtures`.

mod support;

use assert_cmd::Command;
use predicates::prelude::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Return a `Command` pointed at the `dreamvm-cli` binary.
fn dreamvm_cli() -> Command {
    Command::cargo_bin("dreamvm").expect("dreamvm-cli binary must be built")
}

/// Return the path to a fixture `.beam` file.
fn fixture_path(name: &str) -> std::path::PathBuf {
    dreamvm_test_fixtures::fixture_path(name)
}

#[cfg(unix)]
struct CapturedOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

#[cfg(unix)]
fn command_output_with_timeout(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {context}: {e}"));

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().expect("wait after kill");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout).unwrap();
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }

    if timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    CapturedOutput {
        status,
        stdout,
        stderr,
    }
}

#[cfg(unix)]
fn command_output_with_timeout_drained(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {context}: {e}"));
    let stdout = child
        .stdout
        .take()
        .expect("Stdio::piped() must provide stdout");
    let stderr = child
        .stderr
        .take()
        .expect("Stdio::piped() must provide stderr");

    let stdout_drain = std::thread::spawn(move || {
        let mut pipe = stdout;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).expect("read stdout");
        bytes
    });
    let stderr_drain = std::thread::spawn(move || {
        let mut pipe = stderr;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).expect("read stderr");
        bytes
    });

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().expect("wait after kill");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let stdout =
        String::from_utf8_lossy(&stdout_drain.join().expect("join stdout drain")).into_owned();
    let stderr =
        String::from_utf8_lossy(&stderr_drain.join().expect("join stderr drain")).into_owned();

    if timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    CapturedOutput {
        status,
        stdout,
        stderr,
    }
}

#[cfg(unix)]
fn compat_path_symlink_dir() -> tempfile::TempDir {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::TempDir::new().expect("create compat PATH tempdir");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    for name in [
        "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "run_erl", "to_erl", "heart",
        "elixir", "elixirc", "iex", "mix",
    ] {
        symlink(&bin, tmp.path().join(name))
            .unwrap_or_else(|e| panic!("create {name} compat symlink: {e}"));
    }
    tmp
}

#[cfg(unix)]
fn path_with_prepended(dir: &std::path::Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).expect("join PATH entries")
}

#[cfg(unix)]
fn dream_path_command(name: &str, path: &std::ffi::OsStr) -> std::process::Command {
    let mut command = std::process::Command::new(name);
    command
        .env("PATH", path)
        .env("DREAM_LOG", "warn")
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT");
    command
}

#[cfg(unix)]
fn after_vm_banner(bytes: &[u8]) -> &[u8] {
    bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| &bytes[index + 2..])
        .expect("version output contains a VM banner followed by a blank line")
}

/// The stable part of launcher help: command shape plus option names and their
/// documented value slots. Descriptive prose is deliberately excluded so a
/// wording change upstream does not force DREAM to copy it.
#[cfg(unix)]
#[derive(Debug, Eq, PartialEq)]
struct LauncherHelpModel {
    usage_tail: String,
    options: std::collections::BTreeMap<String, Vec<String>>,
}

#[cfg(unix)]
fn launcher_help_model(help: &str, command: &str) -> LauncherHelpModel {
    let usage_prefix = format!("Usage: {command}");
    let usage_tail = help
        .lines()
        .find_map(|line| line.strip_prefix(&usage_prefix))
        .unwrap_or_else(|| panic!("help has no `{usage_prefix}` line:\n{help}"))
        .to_owned();

    let mut options = std::collections::BTreeMap::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-') && !trimmed.starts_with('+') {
            continue;
        }
        let owned_signature;
        let signature = if let Some(signature_end) = first_double_space(trimmed) {
            &trimmed[..signature_end]
        } else {
            // Some OTP help wraps the description onto the next line. Keep the
            // option and an angle-bracketed value slot, but do not mistake a
            // same-line verb such as `-list-features list ...` for an argument.
            let mut words = trimmed.split_ascii_whitespace();
            let name = words.next().expect("non-empty option row");
            owned_signature = match words.next() {
                Some(value) if value.starts_with('<') && value.ends_with('>') => {
                    format!("{name} {value}")
                }
                _ if name == "-list-features" => name.to_owned(),
                _ => continue,
            };
            &owned_signature
        };
        for spelling in signature.split(',') {
            let mut words = spelling.split_ascii_whitespace();
            let Some(name) = words.next() else {
                continue;
            };
            let values = words
                .map(|word| word.trim_matches('"').to_owned())
                .collect::<Vec<_>>();
            if let Some(previous) = options.insert(name.to_owned(), values.clone()) {
                assert_eq!(
                    previous, values,
                    "help documents {name} with conflicting value slots"
                );
            }
        }
    }

    LauncherHelpModel {
        usage_tail,
        options,
    }
}

#[cfg(unix)]
fn first_double_space(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(2)
        .position(|window| window == b"  ")
}

#[cfg(unix)]
fn merge_help_options(
    models: &[&LauncherHelpModel],
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut merged = std::collections::BTreeMap::new();
    for model in models {
        for (name, values) in &model.options {
            if let Some(previous) = merged.insert(name.clone(), values.clone()) {
                assert_eq!(
                    previous, *values,
                    "upstream launchers disagree about {name}'s value slots"
                );
            }
        }
    }
    merged
}

/// Extract option spellings from usage rows and option-definition rows. This
/// handles tools such as Common Test and TypEr whose help is a command grammar
/// rather than aligned option columns.
#[cfg(unix)]
fn launcher_flag_names(help: &str) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-')
            && !trimmed.starts_with("[-")
            && !trimmed.starts_with("ct_run ")
        {
            continue;
        }
        for word in trimmed.split_ascii_whitespace() {
            let word = word.trim_matches(|character: char| {
                matches!(
                    character,
                    '[' | ']' | '(' | ')' | ',' | '|' | '*' | ':' | ';'
                )
            });
            if !word.starts_with('-') || word == "-" || word == "--" {
                continue;
            }
            let canonical = if word.starts_with("-D") && !word.starts_with("--") {
                "-D"
            } else {
                word
            };
            names.insert(canonical.to_owned());
        }
    }
    names
}

// ---------------------------------------------------------------------------
// `run` subcommand: happy path
// ---------------------------------------------------------------------------

#[test]
fn run_factorial_20_exits_0_and_prints_correct_value() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2432902008176640000"));
}

#[test]
fn run_factorial_0_exits_0_and_prints_1() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "0",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("1"));
}

#[test]
fn run_arith_add_exits_0_and_prints_7() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("arith").to_str().unwrap(),
            "arith:add/2",
            "3",
            "4",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("7"));
}

// ---------------------------------------------------------------------------
// `run` subcommand: run-path tracing subscriber (DREAM_LOG_FILE residuals)
// ---------------------------------------------------------------------------

/// `dreamvm run` must install a tracing subscriber so Rust-side `tracing` events
/// go somewhere. Before the fix only the daemon path called
/// `dreamvm_logging::init`, so `DREAM_LOG` / `DREAM_LOG_FILE` were ignored on
/// the run path entirely. With the subscriber installed and `DREAM_LOG_FILE`
/// set, the VM's trace events land in the file (which only exists because the
/// run path opened it).
#[test]
fn run_path_installs_tracing_subscriber_and_routes_to_dream_log_file() {
    let dir = support::tempdir("run-trace");
    let log = dir.join("vm.log");

    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        // trace level guarantees the interpreter emits events during the run.
        .env("DREAM_LOG", "trace")
        .env("DREAM_LOG_FILE", &log)
        .assert()
        .success();

    assert!(
        log.exists(),
        "run path must open DREAM_LOG_FILE (proves the subscriber was installed)"
    );
    let contents = std::fs::read_to_string(&log).expect("read log file");
    assert!(
        !contents.is_empty(),
        "run-path tracing events must reach the file; got empty file"
    );
}

// ---------------------------------------------------------------------------
// `run` subcommand: error paths
// ---------------------------------------------------------------------------

#[test]
fn run_nonexistent_beam_exits_3() {
    dreamvm_cli()
        .args([
            "run",
            "/tmp/nonexistent-dream-test-file.beam",
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .failure()
        .code(3);
}

#[test]
fn run_bad_mfa_syntax_missing_colon_exits_2() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "bad-syntax",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_bad_mfa_syntax_missing_slash_exits_2() {
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_arity_mismatch_exits_2() {
    // MFA says arity 1 but we pass 2 arguments.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "10",
            "20",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn run_runtime_exception_exits_1() {
    // exceptions:raise_error/1 raises an Erlang error exception.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("exceptions").to_str().unwrap(),
            "exceptions:raise_error/1",
            "1",
        ])
        .assert()
        .failure()
        .code(1);
}

// ---------------------------------------------------------------------------
// `run` subcommand: ring.beam end-to-end (v0.3 D1)
//
// Exercises the multi-process path: spawn-intent handoff, Scheduler::run_entry,
// CallExt-to-BIF inline advancement, Send opcode advancement, receive-block
// dispatch with cross-process wakeup. The v0.2-shipped substrate returned the
// spawned worker's Pid instead of the hop count because CallExt and Send
// incorrectly popped the call stack on entry to the BIF dispatcher; the fix is
// to advance IP inline (BIF dispatch is synchronous; no frame was pushed).
// ---------------------------------------------------------------------------

#[test]
fn run_ring_single_worker_zero_tokens_returns_0() {
    // run(1, 0): spawns one worker, sends `{next, First}`, takes the `0 ->`
    // arm of the `case` and returns 0 without entering the receive block.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "1",
            "0",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("0\n"));
}

#[test]
fn run_ring_single_worker_five_tokens_returns_5() {
    // run(1, 5): one worker; token loops back to itself 5 times before the
    // {token, 0} terminator. Count = 5.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("5\n"));
}

#[test]
fn run_ring_three_workers_three_hundred_tokens_returns_100() {
    // run(3, 300): three workers in a ring; 300 hops divided evenly => the
    // worker that receives {token, 0} has Count = 100.
    dreamvm_cli()
        .args([
            "run",
            fixture_path("ring").to_str().unwrap(),
            "ring:run/2",
            "3",
            "300",
        ])
        .assert()
        .success()
        .stdout(predicate::str::diff("100\n"));
}

// ---------------------------------------------------------------------------
// `inspect chunks` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_chunks_factorial_exits_0_and_contains_expected_output() {
    dreamvm_cli()
        .args([
            "inspect",
            "chunks",
            fixture_path("factorial").to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Module: factorial"))
        .stdout(predicate::str::contains("Atoms:"))
        .stdout(predicate::str::contains("Code:"))
        .stdout(predicate::str::contains("ExpT:"))
        .stdout(predicate::str::contains("ImpT:"));
}

#[test]
fn inspect_chunks_nonexistent_exits_3() {
    dreamvm_cli()
        .args(["inspect", "chunks", "/tmp/nonexistent-dream-test.beam"])
        .assert()
        .failure()
        .code(3);
}

// ---------------------------------------------------------------------------
// `inspect atoms` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_atoms_factorial_exits_0_and_contains_module_name() {
    dreamvm_cli()
        .args([
            "inspect",
            "atoms",
            fixture_path("factorial").to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("factorial"));
}

#[test]
fn inspect_atoms_nonexistent_exits_3() {
    dreamvm_cli()
        .args(["inspect", "atoms", "/tmp/nonexistent-dream-test.beam"])
        .assert()
        .failure()
        .code(3);
}

// ---------------------------------------------------------------------------
// `inspect ir` subcommand
// ---------------------------------------------------------------------------

#[test]
fn inspect_ir_factorial_fact_1_exits_0() {
    dreamvm_cli()
        .args([
            "inspect",
            "ir",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("factorial:fact/1"));
}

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
        .stdout(predicate::str::contains("Run Elixir code"))
        .stdout(predicate::str::contains("Compile Erlang source files"))
        .stdout(predicate::str::contains("CB-").not())
        .stdout(predicate::str::contains("DT-").not())
        .stdout(predicate::str::contains("E1 assembly").not());
}

#[test]
fn run_help_exits_0() {
    dreamvm_cli()
        .args(["run", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Erlang terms to pass to the function",
        ))
        .stdout(predicate::str::contains("ADR").not())
        .stdout(predicate::str::contains("dreamvm-cli").not());
}

#[test]
fn inspect_help_exits_0() {
    dreamvm_cli()
        .args(["inspect", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("native-costs"))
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
        stdout.contains("PASS  build provenance: stock DREAM executable"),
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
            "PASS  development toolchain: pinned OTP 29.0.5, active `erl` reports OTP 29"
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

const DIALYZER_OTP29_OPTIONS: &[&str] = &[
    "-c",
    "--com",
    "-r",
    "--input_list_file",
    "--apps",
    "--warning_apps",
    "-o",
    "--output",
    "--raw",
    "--src",
    "-D",
    "-I",
    "-pa",
    "--output_plt",
    "--plt",
    "--plts",
    "--build_plt",
    "--add_to_plt",
    "--remove_from_plt",
    "--check_plt",
    "-n",
    "--no_check_plt",
    "--incremental",
    "--plt_info",
    "--get_warnings",
    "--dump_callgraph",
    "--dump_full_dependencies_graph",
    "--error_location",
    "--fullpath",
    "--no_indentation",
    "--statistics",
    "--metrics_file",
    "-q",
    "--quiet",
    "--verbose",
    "-h",
    "--help",
    "-v",
    "--version",
    "-Wno_return",
    "-Wno_unused",
    "-Wno_improper_lists",
    "-Wno_fun_app",
    "-Wno_match",
    "-Wno_opaque",
    "-Wno_fail_call",
    "-Wno_contracts",
    "-Wno_behaviours",
    "-Wno_missing_calls",
    "-Wno_undefined_callbacks",
    "-Wunknown",
    "-Wno_unknown",
    "-Wunmatched_returns",
    "-Werror_handling",
    "-Wunderspecs",
    "-Wno_underspecs",
    "-Wextra_return",
    "-Wno_extra_return",
    "-Wmissing_return",
    "-Wno_missing_return",
    "-Woverlapping_contract",
    "-Wopaque_union",
    "-Woverspecs",
    "-Wspecdiffs",
];

fn help_mentions_option(help: &str, option: &str) -> bool {
    help.split_ascii_whitespace().any(|word| {
        word.trim_matches(|character| matches!(character, ',' | ';' | '[' | ']' | '(' | ')'))
            == option
    })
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

#[test]
fn beam_project_tool_selection_and_runtime_boundary_are_documented() {
    let output = dreamvm_cli()
        .args(["build", "--help"])
        .output()
        .expect("run dreamvm build --help");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("build help is UTF-8");
    let help_words = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains("`[[beam_projects]] kind = \"gleam\"`"));
    assert!(help.contains("gleam export erlang-shipment"));
    assert!(help.contains("--scratch-dir <DIR>"));
    assert!(help.contains("--locked"));
    assert!(help.contains("DREAM_BUILD_SCRATCH_DIR"));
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
fn locked_build_requires_a_committed_generated_lock() {
    let project = tempfile::tempdir().expect("temporary project");
    let manifest = project.path().join("dream.build.toml");
    std::fs::write(&manifest, "[runtime]\nprofile = \"minimal\"\n").expect("write build manifest");

    dreamvm_cli()
        .args(["build", "--locked", "--manifest"])
        .arg(&manifest)
        .assert()
        .code(5)
        .stderr(predicate::str::contains("--locked requires a readable"))
        .stderr(predicate::str::contains("Run `dreamvm build` once"));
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
        "run",
        "inspect",
        "crashdump",
        "daemon",
        "cluster",
        "doctor",
        "link",
        "build",
        "new",
        "lint",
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
fn namespaced_erl_version_identifies_dream_and_the_compatible_otp_release() {
    for version_arg in ["-version", "--version", "-V"] {
        dreamvm_cli()
            .args(["erl", version_arg])
            .assert()
            .success()
            .stdout(predicate::str::starts_with("DREAM emulator version "))
            .stdout(predicate::str::contains("(OTP-"))
            .stdout(predicate::str::contains(" compatible)"))
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn namespaced_erl_accepts_its_canonical_emulator_selection() {
    let emu_type = dreamvm_interp::compiled_emulator_type();
    // The ordinary CLI installs the paired runtime factory and finalized plan.
    let emu_flavor = if dreamvm_jit_cranelift::execution_word_jit_is_compiled()
        && cfg!(all(
            target_arch = "x86_64",
            target_os = "linux",
            target_endian = "little"
        )) {
        "jit"
    } else {
        "emu"
    };
    dreamvm_cli()
        .args([
            "erl",
            "-emu_type",
            emu_type,
            "-emu_flavor",
            "smp",
            "-noshell",
            "-eval",
            concat!(
                "io:format(\"emu=~p~n\", [{erlang:system_info(emu_type), erlang:system_info(emu_flavor)}]), ",
                "io:format(\"build=~p~n\", [{erlang:system_info(build_type), erlang:system_info(debug_compiled), erlang:system_info(lock_checking)}]), ",
                "CpuDetected = erlang:system_info({cpu_topology,detected}), CpuBefore = erlang:system_info(cpu_topology), ",
                "CpuAuthored = [{processor,[],[{core,[{thread,{logical,9}},{thread,{logical,2}}]}]}], ",
                "CpuNormalized = [{processor,[{thread,{logical,9}},{thread,{logical,2}}]}], ",
                "CpuPrior = erlang:system_flag(cpu_topology,CpuAuthored), ",
                "CpuRead = {CpuPrior =:= CpuBefore, erlang:system_info(cpu_topology) =:= CpuNormalized, ",
                "erlang:system_info({cpu_topology,used}) =:= CpuNormalized, erlang:system_info({cpu_topology,defined}) =:= CpuNormalized, ",
                "erlang:system_info({cpu_topology,detected}) =:= CpuDetected}, ",
                "CpuBadQuery = fun(Q) -> try erlang:system_info(Q), false catch error:badarg -> true end end, ",
                "CpuQueries = lists:all(CpuBadQuery,[{cpu_topology},{cpu_topology,used,extra},{cpu_topology,bogus},{cpu_topology,42},defined_cpu_topology,cpu_topology_used,cpu_topology_detected,cpu_topology_defined]), ",
                "CpuBadFlag = fun(V) -> try erlang:system_flag(cpu_topology,V), false catch error:badarg -> erlang:system_info({cpu_topology,defined}) =:= CpuNormalized end end, ",
                "CpuInvalid = lists:all(CpuBadFlag,[[],[{processor,{logical,-1}}],[{processor,{logical,65536}}], ",
                "[{processor,[{thread,{logical,7}},{thread,{logical,7}}]}],[{processor,[{logical,7},{logical,8}]}], ",
                "[{processor,[info],{logical,1}}],[{processor,{core,{processor,{logical,1}}}}],[{processor,{logical,1}}|bad_tail], ",
                "[{logical,0}],[{core,[{logical,0}]}],{core,{logical,0}},{core,{logical,[],0}}]), ",
                "CpuResetPrior = erlang:system_flag(cpu_topology,undefined), ",
                "CpuReset = {CpuResetPrior =:= CpuNormalized, erlang:system_info({cpu_topology,defined}) =:= undefined, erlang:system_info(cpu_topology) =:= CpuDetected}, ",
                "io:format(\"cpu=~0p~n\", [{CpuRead,CpuQueries,CpuInvalid,CpuReset}]), halt().",
            ),
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "emu={{{emu_type},{emu_flavor}}}"
        )))
        .stdout(predicate::str::contains(format!(
            "build={{{emu_type},{},false}}",
            if emu_type == "debug" { "true" } else { "false" },
        )))
        .stdout(predicate::str::contains(
            "cpu={{true,true,true,true,true},true,true,{true,true,true}}",
        ))
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_erl_rejects_an_unavailable_emulator_variant_clearly() {
    let available_type = dreamvm_interp::compiled_emulator_type();
    let unavailable_type = if available_type == "debug" {
        "opt"
    } else {
        "debug"
    };
    dreamvm_cli()
        .args(["erl", "-emu_type", unavailable_type, "-noshell"])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(format!(
            "DREAM provides '-emu_type {available_type} -emu_flavor smp'"
        )));
}

#[test]
fn namespaced_erl_start_epmd_false_requires_an_external_daemon() {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);

    dreamvm_cli()
        .args([
            "erl",
            "-start_epmd",
            "false",
            "-sname",
            "dream_start_epmd_false",
            "-noshell",
            "-eval",
            "halt().",
        ])
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .code(3)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("EPMD registration failed"));
}

#[test]
fn namespaced_erl_no_epmd_does_not_fall_back_to_native_distribution() {
    // The real supervisor owns both the error graph and its diagnostics.
    // Successful native fallback must not replace the failed original child.
    let expression = r#"
        Result = net_kernel:start([dream_no_epmd_dynamic, shortnames]),
        Expected = case Result of
            {error, {{shutdown, {failed_to_start_child, net_kernel,
                                {'EXIT', nodistribution}}},
                     {child, undefined, net_sup_dynamic,
                      {erl_distribution, start_link,
                       [#{name := dream_no_epmd_dynamic,
                          supervisor := net_sup_dynamic}]},
                      permanent, false, 1000, supervisor, [erl_distribution]}}} -> true;
            _ -> false
        end,
        io:format("NO_EPMD_RESULT=~p~n",
                  [{Expected, is_alive(), whereis(net_kernel), whereis(net_sup)}]),
        halt().
    "#;
    let mut dream = dreamvm_cli();
    dream.arg("erl");
    let mut commands = vec![dream];
    if let Some(otp_root) = support::otp_root() {
        commands.push(Command::new(support::tool_bin(&otp_root, "erl")));
    }
    for mut command in commands {
        let assertion = command
            .args([
                "-no_epmd",
                "-proto_dist",
                "inet_tcp",
                "-noshell",
                "-eval",
                expression,
            ])
            .env("ERL_FLAGS", "+S 2:2")
            .timeout(std::time::Duration::from_secs(30))
            .assert()
            .success()
            .stderr(predicate::str::is_empty());
        let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
        let rows: Vec<_> = stdout
            .lines()
            .filter(|line| line.starts_with("NO_EPMD_RESULT="))
            .collect();
        assert_eq!(
            rows,
            ["NO_EPMD_RESULT={true,false,undefined,undefined}"],
            "original supervisor refusal and absent publication: {stdout}"
        );
    }
}

#[test]
fn namespaced_erl_no_epmd_rejects_named_native_distribution_clearly() {
    dreamvm_cli()
        .args([
            "erl",
            "-no_epmd",
            "-proto_dist",
            "custom_dist",
            "-sname",
            "dream_no_epmd_named",
            "-noshell",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "requires an alternative distribution carrier; DREAM's native distribution currently uses EPMD",
        ));
}

#[cfg(unix)]
#[test]
fn namespaced_erl_epmd_runs_only_for_a_named_node_and_never_hides_failure() {
    let state = support::tempdir("erl-custom-epmd");
    let marker = state.join("started");
    let command = support::executable_tempfile(
        "custom-epmd",
        ".sh",
        "#!/bin/sh\nprintf started > \"$DREAM_EPMD_MARKER\"\n",
    );
    let command = command.to_string_lossy().into_owned();

    dreamvm_cli()
        .args(["erl", "-epmd", &command, "-noshell", "-eval", "halt()."])
        .env("DREAM_EPMD_MARKER", &marker)
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::is_empty());
    assert!(
        !marker.exists(),
        "erlexec does not start EPMD for an unnamed VM"
    );

    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);
    dreamvm_cli()
        .args([
            "erl",
            "-epmd",
            &command,
            "-start_epmd",
            "false",
            "-sname",
            "dream_custom_epmd_disabled",
            "-noshell",
            "-eval",
            "halt().",
        ])
        .env("DREAM_EPMD_MARKER", &marker)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .code(3)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("EPMD registration failed"));
    assert!(
        !marker.exists(),
        "-start_epmd false suppresses the custom startup command"
    );

    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);

    dreamvm_cli()
        .args([
            "erl",
            "-epmd",
            &command,
            "-sname",
            "dream_custom_epmd",
            "-noshell",
            "-eval",
            "halt().",
        ])
        .env("DREAM_EPMD_MARKER", &marker)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .code(3)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("EPMD registration failed"));
    assert_eq!(
        std::fs::read_to_string(marker).expect("custom EPMD command must run"),
        "started"
    );
}

#[test]
fn namespaced_erl_make_compiles_and_ignores_later_arguments() {
    let project = support::tempdir("erl-make");
    std::fs::write(
        project.join("alpha.erl"),
        "-module(alpha).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");

    dreamvm_cli()
        .current_dir(&project)
        .args([
            "erl",
            "-make",
            "-eval",
            "io:format(\"MAKE_DID_NOT_IGNORE_THE_REST~n\")",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::contains("Recompile: alpha"))
        .stdout(predicate::str::contains("MAKE_DID_NOT_IGNORE_THE_REST").not())
        .stderr(predicate::str::is_empty());

    assert!(project.join("alpha.beam").is_file());
}

#[test]
fn namespaced_erl_compile_compiles_the_named_files() {
    let project = support::tempdir("erl-compile");
    std::fs::write(
        project.join("beta.erl"),
        "-module(beta).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");

    dreamvm_cli()
        .current_dir(&project)
        .args(["erl", "-compile", "beta.erl"])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::is_empty());

    assert!(project.join("beta.beam").is_file());
}

#[test]
fn namespaced_erl_terminal_s_forwards_every_remaining_argument() {
    let project = support::tempdir("erl-terminal-s");
    std::fs::write(
        project.join("terminal_s_probe.erl"),
        "-module(terminal_s_probe).\n\
         -export([main/1]).\n\
         main(Args) -> io:format(\"args=~p~n\", [Args]), halt().\n",
    )
    .expect("write Erlang source");
    dreamvm_cli()
        .current_dir(&project)
        .args(["erlc", "terminal_s_probe.erl"])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success();

    dreamvm_cli()
        .args([
            "erl",
            "-pa",
            project.to_str().expect("UTF-8 temp path"),
            "-S",
            "terminal_s_probe",
            "main",
            "one",
            "--",
            "-two",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout("args=[\"one\",\"--\",\"-two\"]\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_erl_terminal_s_without_a_module_matches_erlexec_failure() {
    dreamvm_cli()
        .args(["erl", "-S"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(
            "Error! The -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function.\r\n\r\n",
        );
}

/// Strict launcher differential for the pinned toolchain. This is deliberately
/// opt-in: unlike the fast embedded-runtime tests, it requires the exact mise
/// installs named in `mise.toml`. Missing tools are failures, not skips.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP and Elixir tools; run as a strict compatibility check"]
fn compatibility_launchers_match_the_pinned_tools() {
    let otp_root = mise_otp_root_dir().expect("mise-selected OTP install is required");
    let elixir_root = mise_elixir_root_dir().expect("mise-selected Elixir install is required");
    let gleam_root = mise_gleam_root_dir().expect("mise-selected Gleam install is required");
    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    #[derive(Clone, Copy)]
    enum Toolchain {
        Otp,
        Elixir,
    }

    struct ExactCase {
        tool: &'static str,
        args: &'static [&'static str],
        toolchain: Toolchain,
    }

    // These queries have no VM branding. Status and both streams are exact;
    // the matrix intentionally includes empty, help, and version forms.
    let exact_cases = [
        ExactCase {
            tool: "erl",
            args: &[
                "-start_epmd",
                "false",
                "-noshell",
                "-eval",
                "io:format(\"start_epmd_ok~n\"), halt().",
            ],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erl",
            args: &[
                "-no_epmd",
                "-proto_dist",
                "custom_dist",
                "-noshell",
                "-eval",
                "io:format(\"~0tp~n\", [{init:get_argument(no_epmd),init:get_argument(proto_dist)}]),halt().",
            ],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erl",
            args: &["-S"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erlc",
            args: &["-help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "escript",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--output"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--definitely-not-an-option"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "typer",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "mix",
            args: &["--help"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "mix",
            args: &["-h"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "mix",
            args: &["--definitely-not-an-option"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "erlc",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "escript",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "typer",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
    ];
    for case in exact_cases {
        let root = match case.toolchain {
            Toolchain::Otp => &otp_root,
            Toolchain::Elixir => &elixir_root,
        };
        let tool = case.tool;
        let args = case.args;
        let upstream = root.join("bin").join(tool);
        assert!(
            upstream.is_file(),
            "missing pinned launcher: {}",
            upstream.display()
        );
        let expected = std::process::Command::new(&upstream)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run {} {args:?}: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} {args:?}: {e}"));

        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} {args:?} status"
        );
        assert_eq!(actual.stdout, expected.stdout, "{tool} {args:?} stdout");
        assert_eq!(actual.stderr, expected.stderr, "{tool} {args:?} stderr");
    }

    // `-epmd COMMAND` is an erlexec option, not an init argument. For a named
    // node it runs the complete command string through the platform shell and
    // then uses the resulting external daemon. Use separate private ports so
    // the two launchers exercise identical startup and registration paths.
    let epmd = otp_root.join("bin/epmd");
    assert!(epmd.is_file(), "missing pinned epmd: {}", epmd.display());
    let reserve_port = || {
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve private EPMD port");
        listener.local_addr().expect("private address").port()
    };
    let stop_epmd = |port: u16| {
        let _ = std::process::Command::new(&epmd)
            .arg("-kill")
            .env("ERL_EPMD_PORT", port.to_string())
            .output();
    };
    let epmd_command = format!("'{}' -daemon", epmd.display());
    let eval = "io:format(\"epmd_arg=~p~n\", [init:get_argument(epmd)]), halt().";
    let oracle_home = support::tempdir("custom-epmd-oracle-home");

    let expected_port = reserve_port();
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .args([
            "-epmd",
            &epmd_command,
            "-sname",
            "custom_epmd_oracle",
            "-noshell",
            "-eval",
            eval,
        ])
        .env("ERL_EPMD_PORT", expected_port.to_string())
        .env("HOME", &oracle_home)
        .output()
        .expect("run pinned erl with a custom EPMD command");
    stop_epmd(expected_port);

    let actual_port = reserve_port();
    let actual = dream_path_command("erl", &path)
        .args([
            "-epmd",
            &epmd_command,
            "-sname",
            "custom_epmd_dream",
            "-noshell",
            "-eval",
            eval,
        ])
        .env("ERL_EPMD_PORT", actual_port.to_string())
        .env("HOME", &oracle_home)
        .env("DREAM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl with a custom EPMD command");
    stop_epmd(actual_port);

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -epmd status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -epmd stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -epmd stderr");

    // `-make` is an erlexec mode rather than an init flag: it rewrites the
    // invocation, ignores everything after itself, compiles in the current
    // directory, and halts. Running both VMs in the same directory also makes
    // the compiler metadata directly comparable.
    let make_project = support::tempdir("launcher-make-diff");
    let make_home = support::tempdir("launcher-make-home");
    std::fs::write(
        make_project.join("alpha.erl"),
        "-module(alpha).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");
    let make_args = [
        "-make",
        "-eval",
        "io:format(\"MAKE_DID_NOT_IGNORE_THE_REST~n\")",
    ];
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(make_args)
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -make");
    let expected_beam = std::fs::read(make_project.join("alpha.beam"))
        .expect("pinned erl -make must create alpha.beam");
    std::fs::remove_file(make_project.join("alpha.beam")).expect("remove pinned output");

    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(make_args)
        .env("HOME", &make_home)
        .env("DREAM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -make");
    let actual_beam = std::fs::read(make_project.join("alpha.beam"))
        .expect("DREAM erl -make must create alpha.beam");

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -make status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -make stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -make stderr");
    assert_eq!(actual_beam, expected_beam, "erl -make compiled BEAM");

    std::fs::write(
        make_project.join("beta.erl"),
        "-module(beta).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write second Erlang source");
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(["-compile", "beta.erl"])
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -compile");
    let expected_beam = std::fs::read(make_project.join("beta.beam"))
        .expect("pinned erl -compile must create beta.beam");
    std::fs::remove_file(make_project.join("beta.beam")).expect("remove pinned output");

    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(["-compile", "beta.erl"])
        .env("HOME", &make_home)
        .env("DREAM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -compile");
    let actual_beam = std::fs::read(make_project.join("beta.beam"))
        .expect("DREAM erl -compile must create beta.beam");

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -compile status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -compile stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -compile stderr");
    assert_eq!(actual_beam, expected_beam, "erl -compile compiled BEAM");

    std::fs::write(
        make_project.join("terminal_s_probe.erl"),
        "-module(terminal_s_probe).\n\
         -export([main/1]).\n\
         main(Args) -> io:format(\"args=~p~n\", [Args]), halt().\n",
    )
    .expect("write terminal -S probe");
    let compile = std::process::Command::new(otp_root.join("bin/erlc"))
        .current_dir(&make_project)
        .arg("terminal_s_probe.erl")
        .output()
        .expect("compile terminal -S probe with pinned erlc");
    assert!(compile.status.success(), "pinned erlc: {compile:?}");
    let terminal_args = [
        "-pa",
        ".",
        "-S",
        "terminal_s_probe",
        "main",
        "one",
        "--",
        "-two",
    ];
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(terminal_args)
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -S");
    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(terminal_args)
        .env("HOME", &make_home)
        .env("DREAM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -S");
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -S status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -S stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -S stderr");

    // `-S mix` is a script lookup in upstream Elixir. DREAM's compatibility
    // names all point to one executable, so it must evaluate the installed
    // script's `Mix.CLI.main()` body directly. Compare the stable task output
    // while allowing each VM to keep its own runtime banner.
    struct MixScriptCase {
        tool: &'static str,
        args: &'static [&'static str],
        stable_line_prefix: &'static str,
    }
    let mix_script_cases = [
        MixScriptCase {
            tool: "elixir",
            args: &["-S", "mix", "--version"],
            stable_line_prefix: "Mix ",
        },
        MixScriptCase {
            tool: "iex",
            args: &[
                "-S",
                "mix",
                "run",
                "--no-mix-exs",
                "-e",
                r#"IO.puts("IEX_MIX_OK"); System.halt(0)"#,
            ],
            stable_line_prefix: "IEX_MIX_OK",
        },
    ];
    let upstream_path = std::env::join_paths(
        [elixir_root.join("bin"), otp_root.join("bin")]
            .into_iter()
            .chain(
                std::env::var_os("PATH")
                    .into_iter()
                    .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>()),
            ),
    )
    .expect("construct pinned Elixir PATH");
    for case in mix_script_cases {
        let expected = std::process::Command::new(elixir_root.join("bin").join(case.tool))
            .args(case.args)
            .env("PATH", &upstream_path)
            .output()
            .unwrap_or_else(|error| panic!("run pinned {} {:?}: {error}", case.tool, case.args));
        let actual = dream_path_command(case.tool, &path)
            .args(case.args)
            .output()
            .unwrap_or_else(|error| panic!("run DREAM {} {:?}: {error}", case.tool, case.args));

        let stable_lines = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .lines()
                .filter(|line| line.starts_with(case.stable_line_prefix))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{} {:?} status",
            case.tool,
            case.args
        );
        assert_eq!(
            stable_lines(&actual.stdout),
            stable_lines(&expected.stdout),
            "{} {:?} stable stdout",
            case.tool,
            case.args
        );
        assert_eq!(
            actual.stderr, expected.stderr,
            "{} {:?} stderr",
            case.tool, case.args
        );
    }

    // Elixir's shell launchers own their help in wrapper scripts. DREAM keeps
    // the same command shape, option names, value slots, stream, and status,
    // but uses shorter descriptions and states its unsupported modes. This
    // structural comparison avoids vendoring an upstream prose snapshot.
    let upstream_elixir_help = std::process::Command::new(elixir_root.join("bin/elixir"))
        .arg("--help")
        .output()
        .expect("run pinned elixir --help");
    let upstream_elixir_text = String::from_utf8_lossy(&upstream_elixir_help.stderr);
    let upstream_elixir_model = launcher_help_model(&upstream_elixir_text, "elixir");

    struct StructuredHelpCase {
        tool: &'static str,
        args: &'static [&'static str],
        inherits_elixir_options: bool,
    }
    let structured_help_cases = [
        StructuredHelpCase {
            tool: "elixir",
            args: &[],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixir",
            args: &["-h"],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixir",
            args: &["--help"],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &[],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &["-h"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &["--help"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "iex",
            args: &["-h"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "iex",
            args: &["--help"],
            inherits_elixir_options: true,
        },
    ];
    for case in structured_help_cases {
        let tool = case.tool;
        let args = case.args;
        let upstream = elixir_root.join("bin").join(tool);
        let expected = std::process::Command::new(&upstream)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run {} {args:?}: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} {args:?}: {e}"));

        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} {args:?} help status"
        );
        assert_eq!(
            actual.stdout.is_empty(),
            expected.stdout.is_empty(),
            "{tool} {args:?} help stdout placement"
        );
        assert_eq!(
            actual.stderr.is_empty(),
            expected.stderr.is_empty(),
            "{tool} {args:?} help stderr placement"
        );

        let expected_body = if expected.stdout.is_empty() {
            &expected.stderr
        } else {
            &expected.stdout
        };
        let actual_body = if actual.stdout.is_empty() {
            &actual.stderr
        } else {
            &actual.stdout
        };
        let expected_text = String::from_utf8_lossy(expected_body);
        let actual_text = String::from_utf8_lossy(actual_body);
        let expected_model = launcher_help_model(&expected_text, tool);
        let actual_model = launcher_help_model(&actual_text, tool);
        let expected_options = if case.inherits_elixir_options {
            merge_help_options(&[&expected_model, &upstream_elixir_model])
        } else {
            expected_model.options.clone()
        };

        assert_eq!(
            actual_model.usage_tail, expected_model.usage_tail,
            "{tool} {args:?} usage arguments"
        );
        assert_eq!(
            actual_model.options, expected_options,
            "{tool} {args:?} option names or value slots"
        );
        if tool == "iex" {
            for default in [".iex.exs", "~/.iex.exs"] {
                assert!(
                    expected_text.contains(default) && actual_text.contains(default),
                    "{tool} {args:?} must document the {default} startup default"
                );
            }
        }
    }

    // Namespaced commands are DREAM documentation, not byte-for-byte launcher
    // replicas. Their option inventories must still cover the pinned tools.
    let upstream_erlc = std::process::Command::new(otp_root.join("bin/erlc"))
        .arg("-help")
        .output()
        .expect("run pinned erlc -help");
    let dream_erlc = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
        .args(["erlc", "--help"])
        .output()
        .expect("run namespaced erlc help");
    let upstream_erlc_text = String::from_utf8_lossy(&upstream_erlc.stderr);
    let dream_erlc_text = String::from_utf8_lossy(&dream_erlc.stdout);
    assert_eq!(
        launcher_help_model(&dream_erlc_text, "dreamvm erlc").options,
        launcher_help_model(&upstream_erlc_text, "erlc").options,
        "namespaced erlc option names or value slots"
    );

    for (tool, upstream_arg) in [("ct_run", "-help"), ("typer", "--help")] {
        let expected = std::process::Command::new(otp_root.join("bin").join(tool))
            .arg(upstream_arg)
            .output()
            .unwrap_or_else(|e| panic!("run pinned {tool} {upstream_arg}: {e}"));
        let actual = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
            .args([tool, "--help"])
            .output()
            .unwrap_or_else(|e| panic!("run namespaced {tool} help: {e}"));
        let expected_body = if expected.stdout.is_empty() {
            &expected.stderr
        } else {
            &expected.stdout
        };
        let actual_body = if actual.stdout.is_empty() {
            &actual.stderr
        } else {
            &actual.stdout
        };
        assert_eq!(
            launcher_flag_names(&String::from_utf8_lossy(actual_body)),
            launcher_flag_names(&String::from_utf8_lossy(expected_body)),
            "namespaced {tool} flag inventory"
        );
    }

    // Gleam is a build-time producer, not a runtime launcher. Lock the one
    // command DREAM relies on to the selected Gleam release without claiming
    // the rest of Gleam's CLI as DREAM commands.
    let gleam_export = std::process::Command::new(gleam_root.join("gleam"))
        .args(["export", "--help"])
        .output()
        .expect("run pinned gleam export --help");
    assert!(gleam_export.status.success());
    let gleam_export_help = String::from_utf8_lossy(&gleam_export.stdout);
    assert!(
        gleam_export_help.contains("erlang-shipment"),
        "pinned Gleam no longer exposes erlang-shipment"
    );
    let dream_build = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
        .args(["build", "--help"])
        .output()
        .expect("run dreamvm build --help");
    assert!(dream_build.status.success());
    let dream_build_help = String::from_utf8_lossy(&dream_build.stdout);
    let dream_build_words = dream_build_help
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(dream_build_help.contains("gleam export erlang-shipment"));
    assert!(
        dream_build_words
            .contains("Omitted rebar3 and Gleam tools use the versions pinned by DREAM")
    );
    assert!(
        dream_build_words
            .contains("imports a matching host executable or downloads a checked official release")
    );
    assert!(dream_build_words.contains("persistent content-addressed cache"));
    assert!(dream_build_words.contains("Later builds reuse the verified object"));
    assert!(dream_build_words.contains("An explicit `tool` remains a build-host override"));
    assert!(
        dream_build_words.contains("resulting executable contains the produced OTP applications")
    );
    assert!(dream_build_words.contains("not the producer tools"));

    // The namespaced guide is deliberately shorter than OTP's prose, but its
    // option inventory must remain a subset of the pinned parser's public
    // surface. Launcher-only --shell is checked separately by the fast test.
    let upstream_dialyzer_help = std::process::Command::new(otp_root.join("bin/dialyzer"))
        .arg("--help")
        .output()
        .expect("run pinned Dialyzer help");
    let namespaced_dialyzer_help =
        std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
            .args(["dialyzer", "--help"])
            .output()
            .expect("run namespaced Dialyzer help");
    let upstream_help = String::from_utf8_lossy(&upstream_dialyzer_help.stdout);
    let namespaced_help = String::from_utf8_lossy(&namespaced_dialyzer_help.stdout);
    for option in DIALYZER_OTP29_OPTIONS {
        assert!(
            help_mentions_option(&upstream_help, option),
            "pinned Dialyzer no longer documents {option}"
        );
        assert!(
            help_mentions_option(&namespaced_help, option),
            "DREAM Dialyzer guide omits {option}"
        );
    }

    // `erl -version` is a successful stderr query in OTP. DREAM retains that
    // process contract but names itself instead of counterfeiting an ERTS
    // version string.
    let upstream = otp_root.join("bin/erl");
    let expected = std::process::Command::new(&upstream)
        .arg("-version")
        .output()
        .expect("run pinned erl -version");
    let actual = dream_path_command("erl", &path)
        .arg("-version")
        .output()
        .expect("run DREAM erl -version");
    assert_eq!(actual.status.code(), expected.status.code());
    assert!(actual.stdout.is_empty());
    assert_eq!(actual.stdout, expected.stdout);
    assert!(!expected.stderr.is_empty());
    let actual_version = String::from_utf8_lossy(&actual.stderr);
    assert!(actual_version.starts_with("DREAM emulator version "));
    assert!(actual_version.contains("(OTP-"));
    assert!(actual_version.contains(" compatible)"));

    // Elixir and Mix report their own version after the host VM banner. DREAM
    // identifies itself there instead of claiming to be ERTS; the tool-owned
    // version output that follows must remain exact.
    for (tool, upstream) in [
        ("elixir", elixir_root.join("bin/elixir")),
        ("elixirc", elixir_root.join("bin/elixirc")),
        ("iex", elixir_root.join("bin/iex")),
        ("mix", elixir_root.join("bin/mix")),
    ] {
        let expected = std::process::Command::new(&upstream)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("run {} --version: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} --version: {e}"));
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} version status"
        );
        assert_eq!(
            after_vm_banner(&actual.stdout),
            after_vm_banner(&expected.stdout)
        );
        assert_eq!(actual.stderr, expected.stderr, "{tool} version stderr");
    }

    // Mix accepts both short and long top-level version shortcuts. The short
    // form is easy to omit because the usage prose only names `--version`.
    let upstream = elixir_root.join("bin/mix");
    let expected = std::process::Command::new(&upstream)
        .arg("-v")
        .output()
        .expect("run pinned mix -v");
    let actual = dream_path_command("mix", &path)
        .arg("-v")
        .output()
        .expect("run DREAM mix -v");
    assert_eq!(actual.status.code(), expected.status.code());
    assert_eq!(
        after_vm_banner(&actual.stdout),
        after_vm_banner(&expected.stdout)
    );
    assert_eq!(actual.stderr, expected.stderr);

    // Both runtimes prepend their own VM banner to ct_run. Everything after
    // that branding boundary is exact, including the absence of an Eshell
    // banner and prompt before Common Test's help.
    let upstream = otp_root.join("bin/ct_run");
    let ct_workdir = tempfile::TempDir::new().expect("create ct_run help workdir");
    assert!(
        upstream.is_file(),
        "missing pinned launcher: {}",
        upstream.display()
    );
    let expected = std::process::Command::new(&upstream)
        .arg("-help")
        .current_dir(ct_workdir.path())
        .output()
        .expect("run pinned ct_run -help");
    let mut actual_command = dream_path_command("ct_run", &path);
    actual_command.arg("-help").current_dir(ct_workdir.path());
    let actual = actual_command.output().expect("run DREAM ct_run -help");
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "ct_run status"
    );
    assert_eq!(
        after_vm_banner(&actual.stdout),
        after_vm_banner(&expected.stdout),
        "ct_run stdout after VM banner"
    );
    assert_eq!(actual.stderr, expected.stderr, "ct_run stderr");

    // `erl -help` is not a help alias. OTP starts its ordinary shell, consumes
    // non-TTY stdin, and exits cleanly when that input is already at EOF.
    // Bound both real subprocesses so DREAM's historical idle shell becomes a
    // deterministic failure rather than hanging the compatibility suite.
    let upstream = otp_root.join("bin/erl");
    let mut expected_command = std::process::Command::new(&upstream);
    expected_command
        .arg("-help")
        .stdin(std::process::Stdio::null());
    let expected = command_output_with_timeout(
        expected_command,
        std::time::Duration::from_secs(10),
        "pinned erl -help on non-TTY EOF",
    );
    let mut actual_command = dream_path_command("erl", &path);
    actual_command
        .arg("-help")
        .stdin(std::process::Stdio::null());
    let actual = command_output_with_timeout(
        actual_command,
        std::time::Duration::from_secs(10),
        "DREAM erl -help on non-TTY EOF",
    );
    assert_eq!(actual.status.code(), expected.status.code(), "erl status");
    assert_eq!(actual.stderr, expected.stderr, "erl stderr");
}

/// A distributable application is one executable, not a directory full of
/// handwritten wrappers. BEAM code must still be able to find and launch the
/// language-tool entry points supplied by that executable. This smoke test
/// covers command discovery; `dream_build_child_tools` exercises a generated
/// application's Mix alias and real child project work.
#[cfg(unix)]
#[test]
#[ignore = "boots nested Elixir/Mix runtimes; run as a strict compatibility check"]
fn compatibility_single_binary_exposes_child_tool_entry_points() {
    let isolated_home = tempfile::TempDir::new().expect("create isolated child-tool home");
    let expression = r#"
path = System.find_executable("mix") || raise "mix is not discoverable"
{output, 0} = System.cmd("mix", ["--version"], stderr_to_stdout: true)
unless String.contains?(output, "Mix"), do: raise "unexpected mix output: #{inspect(output)}"
IO.puts("DREAM_SELF_MIX=" <> path)
IO.puts("DREAM_SELF_MIX_CHILD_OK")
"#;

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(bin);
    command
        .args(["elixir", "-e", expression])
        // Prove this does not accidentally find a developer's installed Mix.
        .env("PATH", "/usr/bin:/bin")
        // Inherited mode must supply a private HOME when the process has none;
        // Mix requires one even when MIX_HOME and HEX_HOME are explicit.
        .env_remove("HOME")
        .env("MIX_HOME", isolated_home.path().join("mix"))
        .env("HEX_HOME", isolated_home.path().join("hex"))
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT");
    let output = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(60),
        "single DREAM binary spawning its own mix entry point",
    );

    assert!(
        output.status.success(),
        "nested Mix command failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("DREAM_SELF_MIX="),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("DREAM_SELF_MIX_CHILD_OK"),
        "{}",
        output.stdout
    );
}

/// A hermetic VM drops the host environment without making DREAM's bundled
/// language tools disappear. An explicitly supplied PATH remains available
/// after DREAM's private tool directory.
#[cfg(unix)]
#[test]
fn beam_env_empty_keeps_self_tools_ahead_of_an_explicit_path() {
    let explicit_path = tempfile::TempDir::new().expect("create explicit BEAM path");
    let expression = format!(
        r#"
HostOnly = os:getenv("HOST_ONLY"),
ExplicitValue = os:getenv("EXPLICIT"),
PathValue = os:getenv("PATH"),
Entries = case PathValue of
    false -> [];
    _ -> string:split(PathValue, ":", all)
end,
{{Tools, Explicit}} = case Entries of
    [ToolEntry, ExplicitEntry] -> {{ToolEntry, ExplicitEntry}};
    _ -> {{"", ""}}
end,
Home = os:getenv("HOME"),
Mix = os:find_executable("mix"),
Ok = HostOnly =:= false
     andalso ExplicitValue =:= "kept"
     andalso Explicit =:= "{explicit}"
     andalso is_list(Home)
     andalso filename:dirname(Tools) =:= filename:dirname(Home)
     andalso is_list(Mix)
     andalso lists:prefix(Tools ++ "/", Mix),
io:format("HERMETIC_ENV host=~p explicit=~p path=~p home=~p mix=~p~n",
          [HostOnly, ExplicitValue, PathValue, Home, Mix]),
case Ok of
    true -> io:format("HERMETIC_SELF_TOOLS=~ts~n", [Mix]), halt(0);
    false -> halt(19)
end
"#,
        explicit = explicit_path.path().display()
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(bin);
    command
        .args([
            "erl",
            "--beam-env",
            "empty",
            "--beam-env-set",
            "EXPLICIT=kept",
            "--beam-env-set",
        ])
        .arg(format!("PATH={}", explicit_path.path().display()))
        .args(["--", "-noshell", "-eval", &expression])
        .env_clear()
        .env("HOST_ONLY", "must-not-leak")
        .env("PATH", "/host/path/must-not-leak");
    let output = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(30),
        "hermetic VM discovering its own Mix entry point",
    );

    assert!(
        output.status.success(),
        "hermetic child-tool probe failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(output.stdout.contains("HERMETIC_SELF_TOOLS="));
    assert!(!output.stdout.contains("/host/path/must-not-leak"));
}

// ---------------------------------------------------------------------------
// `run` with the code search path (-pa / -pz / ERL_LIBS), ADR 0010 / D1.
//
// These prove the CLI resolves a bare module name to a `.beam` on disk via
// the code path -- the on-disk loading the whole D1 chunk is about -- rather
// than requiring an explicit file path.
// ---------------------------------------------------------------------------

/// Copy a committed fixture's bytes into a fresh temp dir as `<module>.beam`
/// and return the dir. This is a genuine on-disk `ebin`-style directory the
/// code path can search; the fixture bytes are real, loadable bytecode.
fn ebin_dir_with(module: &str, fixture: &str) -> support::TempDir {
    let dir = support::tempdir("cli-pa");
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    std::fs::write(dir.join(format!("{module}.beam")), bytes).unwrap();
    dir
}

#[test]
fn run_resolves_module_from_pa_dir() {
    // `factorial` lives only in the -pa dir; the positional arg is the bare
    // module name, not a file path. The CLI must resolve it via the code path.
    let ebin = ebin_dir_with("factorial", "factorial");
    dreamvm_cli()
        .args([
            "run",
            "--pa",
            ebin.to_str().unwrap(),
            "factorial",
            "factorial:fact/1",
            "20",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2432902008176640000"));
}

#[test]
fn run_unresolvable_module_name_exits_3() {
    // No file, no -pa dir holding it: load error.
    dreamvm_cli()
        .args(["run", "no_such_module", "no_such_module:f/0"])
        .assert()
        .failure()
        .code(3);
}

#[test]
fn run_explicit_file_still_works_with_pa_present() {
    // An explicit existing file takes precedence over name resolution; the
    // -pa flag is accepted but the file path wins (it exists).
    let ebin = ebin_dir_with("factorial", "factorial");
    dreamvm_cli()
        .args([
            "run",
            "--pa",
            ebin.to_str().unwrap(),
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

// ---------------------------------------------------------------------------
// `run` with a dream.toml VM config (B2).
//
// These prove the CLI maps `--config` / `--log-level` onto VmConfig via
// dreamvm-config and that `dream.toml [code] paths` feed the same code-path
// resolver D1's flags do (ADR 0010 rung 3).
// ---------------------------------------------------------------------------

/// Write `contents` to a fresh temp `dream.toml` and return its path.
fn dream_toml_file(contents: &str) -> support::TempFile {
    support::tempfile("cli-config", ".toml", contents.as_bytes())
}

#[test]
fn dream_toml_code_paths_resolve_a_bare_module() {
    // `factorial` lives only in the ebin dir; the dream.toml [code] paths point
    // the resolver at it (no -pa flag). Proves the file-level code-path rung
    // feeds the same code-server resolver.
    let ebin = ebin_dir_with("factorial", "factorial");
    let toml = dream_toml_file(&format!("[code]\npaths = [{:?}]\n", ebin.to_str().unwrap()));
    dreamvm_cli()
        .args([
            "run",
            "--config",
            toml.to_str().unwrap(),
            "factorial",
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn log_level_flag_is_accepted_and_run_succeeds() {
    // The --log-level flag maps to VmConfig and configures the log backend;
    // a recognised level must not affect the run's result.
    dreamvm_cli()
        .args([
            "run",
            "--log-level",
            "debug",
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("120"));
}

#[test]
fn daemon_log_level_initializes_otp_and_application_environment() {
    let sys = support::tempfile(
        "logger-level",
        ".config",
        b"[{kernel, [{logger_level, warning}]}].\n",
    );
    let expression = concat!(
        "P=logger:get_primary_config(),",
        "io:format(\"LEVEL=~p ENV=~p~n\",",
        "[maps:get(level,P),application:get_env(kernel,logger_level)]),",
        "halt(0)."
    );

    dreamvm_cli()
        .env_remove("DREAM_LOG_LEVEL")
        .args([
            "erl",
            "--sys-config",
            sys.to_str().unwrap(),
            "--",
            "-noshell",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=warning ENV={ok,warning}"));

    dreamvm_cli()
        .env_remove("DREAM_LOG_LEVEL")
        .args([
            "erl",
            "--sys-config",
            sys.to_str().unwrap(),
            "--log-level",
            "error",
            "--",
            "-noshell",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=error ENV={ok,error}"));

    dreamvm_cli()
        .env_remove("DREAM_LOG_LEVEL")
        .args([
            "erl",
            "--",
            "-noshell",
            "-kernel",
            "logger_level",
            "info",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=info ENV={ok,info}"));
}

#[test]
fn malformed_dream_toml_is_a_usage_error() {
    // An unknown key is a loud parse error (deny_unknown_fields), surfaced as a
    // usage-class exit (2), not a silent ignore.
    let toml = dream_toml_file("nonsense_key = true\n");
    dreamvm_cli()
        .args([
            "run",
            "--config",
            toml.to_str().unwrap(),
            fixture_path("factorial").to_str().unwrap(),
            "factorial:fact/1",
            "5",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("dream.toml parse error"));
}

// ---------------------------------------------------------------------------
// `crashdump` subcommand (v0.5 Z2)
// ---------------------------------------------------------------------------

const PINNED_OTP_MINIMAL_DUMP: &[u8] =
    include_bytes!("../../../../erly/crates/erly-crashdump/tests/fixtures/minimal.dump");

/// Write a real CBOR crashdump (via the shared `dreamvm-logging` writer) to a
/// fresh temp file and return its path. Using the production writer keeps the
/// CLI test honest end-to-end: it reads exactly what the VM would write.
fn write_temp_crashdump() -> support::TempFile {
    use dreamvm_logging::crashdump::{CrashDump, ProcessInfo, write_crashdump};
    let mut dump = CrashDump::new(
        "Received SIGUSR1",
        "2026-05-29T12:34:56Z",
        "DREAM 0.5.0 [erts-dream] [64-bit]",
    );
    dump.processes = vec![ProcessInfo {
        pid: "<0.42.0>".to_string(),
        registered_name: Some("acceptance_counter".to_string()),
        state: "Running".to_string(),
        spawned_as: Some("acceptance:init/1".to_string()),
        current_function: Some("acceptance:loop/1".to_string()),
        reductions: Some(987_654),
        stack_heap_words: Some(2_584),
        message_queue_len: Some(3),
    }];

    let path = support::tempfile("cli-crashdump", ".cbor", b"");
    let f = std::fs::File::create(&path).expect("create temp crashdump");
    write_crashdump(&dump, f).expect("write crashdump");
    path
}

#[test]
fn crashdump_reads_real_cbor_and_prints_json() {
    let path = write_temp_crashdump();
    dreamvm_cli()
        .args(["crashdump", path.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"magic\""))
        .stdout(predicate::str::contains("DREAMVM_CRASHDUMP"))
        .stdout(predicate::str::contains("Received SIGUSR1"))
        .stdout(predicate::str::contains("acceptance_counter"));
}

#[test]
fn crashdump_reads_real_otp_text_and_preserves_quoted_atom_names() {
    let source = std::str::from_utf8(PINNED_OTP_MINIMAL_DUMP).expect("UTF-8 OTP fixture");
    assert!(
        source.contains("\n'X'\n"),
        "fixture must carry a quoted atom"
    );
    assert!(
        source.contains("\n'\\\\'\n"),
        "fixture must carry an escaped-backslash atom"
    );
    let path = support::tempfile("cli-otp-crashdump", ".dump", PINNED_OTP_MINIMAL_DUMP);

    let assertion = dreamvm_cli()
        .args(["crashdump", path.to_str().unwrap()])
        .assert()
        .success();
    let json: serde_json::Value =
        serde_json::from_slice(&assertion.get_output().stdout).expect("CLI JSON output");
    let atoms = json["atoms"]["atoms"]
        .as_array()
        .expect("serialized OTP atom table");
    assert!(atoms.iter().any(|atom| atom == "X"));
    assert!(atoms.iter().any(|atom| atom == "\\"));
    assert!(!atoms.iter().any(|atom| atom == "X'"));
    assert!(!atoms.iter().any(|atom| atom == "\\\\'"));
}

#[test]
fn crashdump_on_non_crashdump_file_is_a_bad_dump_error() {
    // A file that is not a DREAM crashdump (plain text) exits 3, not a panic.
    let path = support::tempfile("cli-notdump", ".bin", b"this is not cbor");
    dreamvm_cli()
        .args(["crashdump", path.to_str().unwrap()])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("could not be decoded"));
}

#[test]
fn crashdump_on_missing_file_is_a_usage_error() {
    dreamvm_cli()
        .args(["crashdump", "/nonexistent/path/to/dream.cbor"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot read"));
}

// ---------------------------------------------------------------------------
// `daemon` subcommand (v0.5 Z1)
// ---------------------------------------------------------------------------

#[test]
fn daemon_check_resolves_config_prints_banner_and_exits_0() {
    // --check is the dry-run / health-check hook: resolve config, print the
    // banner, exit 0 without binding any socket. The node name from the flag
    // must appear in the banner (proving the B2 precedence chain ran).
    dreamvm_cli()
        .args(["daemon", "--check", "--name", "dream_check@127.0.0.1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DREAM"))
        .stdout(predicate::str::contains("dream_check@127.0.0.1"))
        .stdout(predicate::str::contains("config OK"));
}

#[test]
fn daemon_check_rejects_an_atom_limit_below_the_otp_minimum() {
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+t", "8191"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "bad atom table size 8191; expected 8192..=16777216",
        ));
}

#[test]
fn daemon_check_rejects_an_atom_limit_above_dreams_representation() {
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+t", "16777217"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "bad atom table size 16777217; expected 8192..=16777216",
        ));
}

#[test]
fn daemon_check_reads_dream_toml_node_into_banner() {
    // The dream.toml `node` (file rung) reaches the banner when no higher rung
    // overrides it -- proving the daemon drives the full B2 resolve path.
    let toml = dream_toml_file("node = \"dream_fromfile@127.0.0.1\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_fromfile@127.0.0.1"));
}

#[test]
fn daemon_check_forward_compat_flags_set_node_name() {
    // OTP `erl`-style forward-compat flags after `--` route through B2's
    // vm.args projection. `-name` sets the node; `-proto_dist` is
    // accepted-and-ignored (a stock boot script must not choke).
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--",
            "-name",
            "dream_erlflags@127.0.0.1",
            "-setcookie",
            "secret",
            "-proto_dist",
            "inet_tls",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_erlflags@127.0.0.1"));
}

#[test]
fn daemon_explicit_name_flag_beats_forward_compat_name() {
    // An explicit --name wins over a `-name` in the forward-compat flags
    // (explicit CLI rung beats the vm.args projection via merge_over).
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_explicit@127.0.0.1",
            "--",
            "-name",
            "dream_fromargs@127.0.0.1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_explicit@127.0.0.1"))
        .stdout(predicate::str::contains("dream_fromargs@127.0.0.1").not());
}

/// PEER-1: the `peer:start(#{connection => standard_io})` round-trip.
///
/// OTP's `peer` module boots a child node by re-executing this binary with an
/// argv that carries `-user peer` (and no clap subcommand token). The argv-
/// routing half of this round-trip is fixed: `is_peer_self_spawn` routes that
/// argv to the OTP-flag node-boot path instead of letting it die on a clap
/// usage error (proved by the `unit_tests::peer_self_spawn_*` unit tests in
/// `main.rs`). The child now BOOTS as a node.
///
/// This test asserts the FULL end-to-end contract: the child writes
/// `{started, node()}` back over the stdio control channel and answers
/// `peer:call(Pid, erlang, node, [])`. Closing the `-user <Mod>` user-process
/// gap made it pass: DREAM now honours OTP's `-user <Mod>` boot flag
/// (`user_sup:check_flags/3` -> `{list_to_atom(User), start, []}` ->
/// `apply(peer, start, [])`, `lib/kernel/src/user_sup.erl:124,105`) by starting
/// `<Mod>:start/0` as the `user` process. `peer:start/0`'s `io_server/0` opens
/// the `{fd, 0, 1}` control port, registers `user`, and writes the
/// `{started, node()}` handshake back to the origin -- so `peer:start/1` returns
/// `{ok, Pid, Node}` and `peer:call(Pid, erlang, node, [])` answers `Node`,
/// matching OTP 29.0.5 (`node =:= call`). The bounded `wait_boot` keeps a wedge
/// from hanging the suite.
/// RAII reaper for a `peer:start(#{connection => standard_io})` child node.
///
/// A standard_io peer child re-executes the binary as
/// `dreamvm -sname <name> -user peer`. In OTP the child self-halts when the
/// origin dies (origin death -> child stdin EOF on its `{fd, 0, 1}` control
/// port -> `erlang:halt(1)`). DREAM's child only halts on a *clean* origin
/// shutdown (the origin's `peer:stop` -> `port_close` explicitly kills the
/// child OS process); it does NOT yet self-halt when the origin dies
/// *uncleanly* -- e.g. when assert_cmd's `.timeout()` SIGKILLs the parent
/// `erl` because the round-trip wedged, so the in-eval `peer:stop` never runs.
/// Without a safety net that wedge would orphan a child daemon (holding a node
/// name, an epmd registration, and ports), degrading the whole test
/// environment. This guard SIGKILLs any surviving `-sname <name> -user peer`
/// process on drop -- pass, fail, or panic -- so the test never leaks a child.
/// The systematic gap (child self-halt on uncleanly-killed origin) is tracked
/// in `docs/process/backlog.md`; mirrors the `EpmdGuard` reap-on-drop pattern.
#[cfg(unix)]
struct PeerChildReaper {
    name: String,
}

#[cfg(unix)]
impl PeerChildReaper {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

#[cfg(unix)]
impl Drop for PeerChildReaper {
    fn drop(&mut self) {
        // Scope the kill to our unique node name so a concurrent peer test's
        // child is never touched. The pattern matches the *child* argv
        // (`-sname <name> -user peer`); it deliberately omits the leading
        // hyphen so `pkill` does not parse the pattern as a flag, and the
        // `sname ` prefix means it cannot match the parent `erl`'s own argv
        // (which carries `name => '<name>'`, not `-sname <name>`).
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", &format!("sname {} -user peer", self.name)])
            .status();
    }
}

#[test]
fn peer_start_standard_io_round_trip_matches_otp() {
    // A deterministic, process-unique peer node name lets the reaper scope its
    // SIGKILL to exactly this test's child (vs `peer:random_name()`, whose name
    // Rust would not know up front).
    let peer_name = format!("dream_peer_rt_{}", std::process::id());
    // Belt-and-suspenders: reap the child on test exit even if the round-trip
    // wedges and the timeout SIGKILLs the parent before `peer:stop` runs.
    #[cfg(unix)]
    let _reaper = PeerChildReaper::new(&peer_name);

    // `match=true` is printed only when the round-trip's `{ok, Pid, Node}` and
    // `peer:call(Pid, erlang, node, [])` agree -- the OTP-matching contract.
    let eval = format!(
        "R = (catch peer:start(#{{connection => standard_io, \
         name => '{peer_name}', wait_boot => 15000}})), \
         case R of {{ok, Pid, Node}} -> \
         Call = peer:call(Pid, erlang, node, []), \
         io:format(\"PEER_OK node=~p match=~p~n\", [Node, Call =:= Node]), \
         peer:stop(Pid); \
         Other -> io:format(\"PEER_FAIL ~p~n\", [Other]) end, halt()."
    );
    dreamvm_cli()
        .args(["erl", "-noshell", "-eval", &eval])
        // 1.0s isolated, but the round-trip boots a whole peer child node
        // (wait_boot => 15000 alone) then handshakes + calls it. A saturated
        // full-workspace sweep tripped the old 60s cap at 60.07s -- the child
        // boot/handshake stretched past it under contention. 120s keeps the
        // watchdog well clear of the 15s internal boot budget under load while
        // still bounding a genuinely-wedged round-trip (env-fragile cap class).
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .success()
        .stdout(predicate::str::contains("PEER_OK"))
        .stdout(predicate::str::contains("match=true"));
}

/// The re-exec gate must recognise BOTH of OTP's flag sigils, not just `-`.
///
/// `peer:command_line/2` is `PreArgs ++ NameArg ++ CmdOpts ++ StartCmd`, and
/// `name_arg(error, error, _) -> []` (`lib/stdlib/src/peer.erl`), so an unnamed
/// peer puts the CALLER's `args` first in the child argv. Emulator flags carry
/// `+`: `erlexec.c`'s `switch (argv[i][0])` has a `case '+'` beside its
/// `case '-'`, rewriting `+X` to `-X` for the emulator's own `Eargs`.
///
/// So this call re-execs the launcher as `["+S1:1", "-user", "peer"]`. Keying
/// the gate on `-` alone dropped that into clap, which answered `unrecognized
/// subcommand '+S1:1'` and exited 2; `peer` reported
/// `{'EXIT', {boot_failed, {exit_status, 2}}}`, and on the connection modes
/// that cannot observe a child's status it reported nothing at all until the
/// boot timeout -- the exact silent failure the gate exists to prevent.
///
/// `+S1:1` is load-bearing as the probe: it asks the child for one scheduler,
/// so the reply proves the flag reached the emulator rather than being
/// swallowed. OTP answers `PEER_OK 1`.
/// Reap the unnamed `+S1:1` peer child on any exit, including a panic or a
/// regression that wedges the round-trip. `+S1:1 -user peer` is an argv no
/// other test in the workspace produces.
#[cfg(unix)]
struct PlusFlagPeerChildReaper;

#[cfg(unix)]
impl Drop for PlusFlagPeerChildReaper {
    fn drop(&mut self) {
        // The pattern omits the leading `+` for the same reason
        // `PeerChildReaper` omits the leading `-`: `pkill` must not read the
        // pattern as a flag.
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", "S1:1 -user peer"])
            .status();
    }
}

#[test]
fn peer_start_with_a_leading_emulator_flag_matches_otp() {
    // The child must be UNNAMED: `NameArg` precedes `CmdOpts`, so naming it
    // would put `-sname <name>` first and the `+` flag mid-argv, where the gate
    // never looks. That leaves nothing for `PeerChildReaper` to key on, so the
    // reaper here matches the argv this test alone produces.
    #[cfg(unix)]
    let _reaper = PlusFlagPeerChildReaper;

    let eval = "R = (catch peer:start(#{connection => standard_io, \
         args => [\"+S1:1\"], wait_boot => 20000})), \
         case R of {ok, Pid, _} -> \
         io:format(\"PEER_OK schedulers=~p~n\", \
                   [peer:call(Pid, erlang, system_info, [schedulers])]), \
         peer:stop(Pid); \
         Other -> io:format(\"PEER_FAIL ~p~n\", [Other]) end, halt().";

    dreamvm_cli()
        .args(["erl", "-noshell", "-eval", eval])
        // Same env-fragile cap class as the round-trip test above: this boots a
        // whole child node (20s internal boot budget) and calls it.
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .success()
        .stdout(predicate::str::contains("PEER_OK"))
        .stdout(predicate::str::contains("schedulers=1"));
}

/// A node name whose host part the selected domain cannot run under must be
/// refused before the node boots, the way OTP refuses it.
///
/// `net_kernel:create_hostpart/2` answers `{error, short}` for a dotted host
/// under `shortnames`; `create_name/3` logs `Can't set short node name!` and
/// returns `{error, badarg}`, `net_sup` reports `{'EXIT', nodistribution}`, and
/// `clean_halt => true` takes the VM down. Verified against the pinned OTP:
/// `erl -sname n@127.0.0.1 -noshell -eval 'halt(0).'` exits 1 having run no
/// user code, while `erl -sname n@bare`, `erl -name n@bare` and
/// `erl -name n@127.0.0.1` all boot and print their node name.
///
/// DREAM used to boot the refused pair, and what it booted was
/// self-contradictory: `node() = 'n@127.0.0.1'` with
/// `net_kernel:longnames() = false`.
#[test]
fn a_dotted_host_under_short_names_is_refused_like_otp() {
    // The refused pair: dotted host, short domain, explicitly selected.
    dreamvm_cli()
        .args([
            "erl",
            "-sname",
            "n@127.0.0.1",
            "-noshell",
            "-eval",
            "io:format(\"BOOTED ~p~n\", [node()]), halt(0).",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .code(1)
        .stdout(predicate::str::contains("BOOTED").not())
        .stderr(predicate::str::contains("Can't set short node name!"));

    // The three neighbouring shapes OTP accepts must keep booting. A dotless
    // host is valid under BOTH domains, and a dotted host is exactly what the
    // long domain is for -- the refusal is not symmetric.
    //
    // Each name is process-unique because these DO register with EPMD, and a
    // fixed name would collide with a concurrent run in another worktree and
    // fail as `duplicate_name` rather than as the thing under test.
    //
    // A BARE `-name` is deliberately absent: OTP refuses that too when the host
    // has no resolver domain, and DREAM does not reproduce that arm yet. It has
    // a parity-register row rather than an assertion here, so closing it does
    // not have to come back and edit this test.
    let pid = std::process::id();
    for (flag, name) in [
        ("-sname", format!("dream_short_bare_{pid}")),
        ("-name", format!("dream_long_dotless_{pid}@localhost")),
        ("-name", format!("dream_long_dotted_{pid}@127.0.0.1")),
    ] {
        dreamvm_cli()
            .args([
                "erl",
                flag,
                &name,
                "-noshell",
                "-eval",
                "io:format(\"BOOTED ~p~n\", [node()]), halt(0).",
            ])
            .timeout(std::time::Duration::from_secs(60))
            .assert()
            .success()
            .stdout(predicate::str::contains("BOOTED"));
    }
}

/// PEER-2: a `peer:start(#{connection => standard_io})` child must self-halt
/// when its origin dies *uncleanly* (no `peer:stop`).
///
/// OTP contract (`stdlib/src/peer.erl`): the child opens its `{fd, 0, 1}`
/// control port `[eof, binary]`, so when the origin dies its stdin pipe
/// write-end closes; the child reads EOF, its `peer:io_server/0` receives
/// `{Port, eof}` and calls `erlang:halt(1)`. A *clean* `peer:stop` instead has
/// the origin `port_close` the child (killing the OS process from the origin
/// side), so the leak only surfaces when the origin is killed without running
/// its in-eval `peer:stop` -- e.g. a crashed or SIGKILLed origin.
///
/// We act as the origin: boot the child over a pipe, let it reach
/// `io_server_loop`, then close the pipe's write-end WITHOUT a clean stop and
/// assert the child exits with code 1. Before the fix the child reparented to
/// PID 1 and survived forever: the EOF *did* drive `erlang:halt(1)` ->
/// `RunResult::HaltRequested`, but `run_until_signal`'s shutdown unconditionally
/// awaited the in-flight off-tick dist-accept task, which on an idle node is
/// parked on an inbound connection that never arrives -- blocking the process
/// exit indefinitely. The fix aborts that accept task on the forced-exit path.
#[cfg(unix)]
#[test]
fn peer_standard_io_child_self_halts_on_unclean_origin_death() {
    use std::process::{Command, Stdio};

    let peer_name = format!("dream_peer_eof_{}", std::process::id());
    // Reap the child on any exit (incl. panic / a regression that re-introduces
    // the hang) so a failing run never leaks a `-sname _ -user peer` daemon.
    let _reaper = PeerChildReaper::new(&peer_name);

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(bin)
        .args(["-sname", &peer_name, "-user", "peer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn standard_io peer child");

    // Let the child boot far enough to open its `{fd, 0, 1}` control port and
    // enter `io_server_loop`. Until we close the pipe it idles awaiting origin
    // traffic, so it must still be running here.
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "child must still be running before the origin 'dies' (boot failure?)"
    );

    // Origin death: drop the pipe's write-end. The child's stdin (fd 0)
    // read-end now has no writer -> EOF -> `{Port, eof}` -> `erlang:halt(1)`.
    drop(child.stdin.take());

    // Poll for self-halt. The halt latency is bounded by the idle-select
    // backstop, so allow a generous window (the bug it guards against is the
    // child surviving *forever*, not a few seconds of latency).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "peer child did not self-halt within 30s of origin death (stdin EOF); \
                 it survived its origin -- the standard_io reap contract is broken"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    // OTP's `io_server` calls `erlang:halt(1)` on `{Port, eof}`.
    assert_eq!(
        status.code(),
        Some(1),
        "peer child must halt with code 1 (erlang:halt(1)) on origin-death EOF"
    );
}

#[test]
fn daemon_check_malformed_dream_toml_is_a_usage_error() {
    let toml = dream_toml_file("nonsense_key = true\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("dream.toml parse error"));
}

#[test]
fn daemon_check_seeds_sys_config_without_error() {
    // The daemon drives B2's seed_sys_config at boot. With --check the node is
    // not started, but seeding still happens (it precedes the run/idle split).
    // A valid sys.config must resolve + seed cleanly (exit 0); a malformed one
    // is a loud usage error.
    let sys = support::tempfile("cli-sys", ".config", b"[{myapp, [{port, 8080}]}].");
    // Note: seeding runs in the node-boot path, which --check skips. To exercise
    // the seeders we do a real (signal-driven) boot below; here we only assert
    // the flag is accepted and config resolves.
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_seed@127.0.0.1",
            "--sys-config",
            sys.to_str().unwrap(),
        ])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_multiple_sys_config_flags() {
    // Two --sys-config flags are accepted by clap (Vec<PathBuf> / append) and
    // both must resolve cleanly. The CLI exits 0 -- proving the multi-flag path
    // wires through without error.
    //
    // OTP ref: erlexec.c accumulates -config flags in config_scripts[] and
    // passes each as a separate -config init arg (erts/etc/common/erlexec.c
    // line ~673).
    let first = support::tempfile("cli-multi-a", ".config", b"[{myapp, [{port, 1234}]}].");
    let second = support::tempfile("cli-multi-b", ".config", b"[{myapp, [{debug, true}]}].");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_multi_cfg@127.0.0.1",
            "--sys-config",
            first.to_str().unwrap(),
            "--sys-config",
            second.to_str().unwrap(),
        ])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// Phase 6.0: `daemon --start <app>` auto-starts the OTP application tree.
//
// The test is skipped (returns green) when the acceptance fixtures are not
// present (mis-installed OTP, Elixir, or the Phoenix `_build/` tree). This
// mirrors the skip pattern in `phase5_phoenix_boot.rs`. The test spawns the
// daemon in non-distributed mode (no `--name`) so no EPMD dependency; it writes
// a temp `dream.toml` whose `[code] paths` point at the OTP, Elixir, and
// Phoenix ebin dirs, then passes `--start dream_acceptance` on the CLI.
// ---------------------------------------------------------------------------

/// Collect all `*/ebin` dirs under `root/lib/` (OTP/Elixir layout).
fn collect_ebins_from_root(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let lib = root.join("lib");
    let read_root = if lib.is_dir() { &lib } else { root };
    let Ok(rd) = std::fs::read_dir(read_root) else {
        return Vec::new();
    };
    let mut out: Vec<std::path::PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

/// Locate the OTP install selected by this workspace's mise configuration.
fn mise_otp_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("erlang")).clone()
}

/// Locate the Elixir install selected by this workspace's mise configuration.
fn mise_elixir_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("elixir")).clone()
}

/// Locate the Gleam install selected by this workspace's mise configuration.
fn mise_gleam_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("gleam")).clone()
}

fn mise_tool_root(tool: &str) -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("mise")
        .args(["where", tool])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = std::path::PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    root.is_dir().then_some(root)
}

/// Locate the acceptance Phoenix app's `_build/prod/lib/` tree.
fn phoenix_build_lib_dir() -> Option<std::path::PathBuf> {
    // CLI crate is at crates/dreamvm-cli/; the acceptance app is two levels up.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../acceptance/phoenix_app/_build/prod/lib");
    let resolved = root.canonicalize().ok()?;
    resolved.is_dir().then_some(resolved)
}

/// Write a `dream.toml` to a temp file and return its path. The `[code] paths`
/// entry lists all OTP, Elixir, and Phoenix ebin directories so the daemon can
/// load them on demand.
fn write_phase60_toml(ebins: &[std::path::PathBuf]) -> support::TempFile {
    let paths_toml = ebins
        .iter()
        .map(|p| format!("{:?}", p.to_str().unwrap()))
        .collect::<Vec<_>>()
        .join(", ");
    let contents = format!("[code]\npaths = [{paths_toml}]\n");
    support::tempfile("cli-phase60", ".toml", contents.as_bytes())
}

/// Phase 6.0: daemon with `--start dream_acceptance` boots the Phoenix app tree
/// via `application:ensure_all_started/1` and exits cleanly on SIGTERM.
///
/// Chain A #36 keystone: the daemon's `--start` path now drives the real
/// OTP `application_controller.beam` gen_server via the synthesized
/// `kernelProcess(application_controller, start, [PackedKernel])` directive
/// (per `kernel/src/application_controller.erl:198`). The Rust-AC intercept
/// in `dreamvm-interp` is retired; `application_controller:*` calls fall
/// through to the real OTP gen_server.
///
/// Skipped when the acceptance fixtures (mise OTP 29.0.5, Elixir 1.20.2-otp-29,
/// or the Phoenix `_build/` tree) are not present. Unix-only.
#[cfg(unix)]
#[test]
#[ignore = "daemon-spawn OTP-oracle subprocess; flakes under full-workspace parallel load (verified pass 3/3 isolated 2026-06-24); run via `cargo test -- --ignored` / `just acceptance`. Root fix = inter-test resource cleanup, see backlog Test-infrastructure."]
fn daemon_start_flag_boots_acceptance_app_and_exits_cleanly() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping phase6.0 integration: mise OTP 29.0.5 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root_dir() else {
        eprintln!("skipping phase6.0 integration: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };
    let Some(phoenix_lib) = phoenix_build_lib_dir() else {
        eprintln!(
            "skipping phase6.0 integration: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    // Build the ebin list: OTP + Elixir from their root `lib/` dirs, Phoenix
    // directly from `_build/prod/lib/*/ebin`.
    let mut ebins = collect_ebins_from_root(&otp_root);
    ebins.extend(collect_ebins_from_root(&elixir_root));
    for entry in std::fs::read_dir(&phoenix_lib)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
    {
        let ebin = entry.path().join("ebin");
        if ebin.is_dir() {
            ebins.push(ebin);
        }
    }

    let toml_path = write_phase60_toml(&ebins);
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");

    // Non-distributed mode: no --name so no EPMD dependency.
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--config",
            toml_path.to_str().unwrap(),
            "--start",
            "dream_acceptance",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Drain stdout into a shared buffer on a background thread so the test can
    // poll for the readiness banner while the boot is still in progress. The
    // earlier fixed 15s sleep was too short on debug builds where a full
    // Phoenix boot takes 30+ seconds, and was a worse test design anyway: we
    // want to react to the actual readiness signal, not a guessed deadline.
    use std::sync::{Arc, Mutex};
    let stdout_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let stderr_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_drain = {
        let buf = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut pipe = stdout_pipe;
            let mut chunk = [0u8; 4096];
            while let Ok(n) = std::io::Read::read(&mut pipe, &mut chunk)
                && n > 0
            {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
            }
        })
    };
    let stderr_drain = {
        let buf = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut pipe = stderr_pipe;
            let mut chunk = [0u8; 4096];
            while let Ok(n) = std::io::Read::read(&mut pipe, &mut chunk)
                && n > 0
            {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
            }
        })
    };

    // Wait for the readiness banner. 90s ceiling is generous enough for a
    // debug-build Phoenix boot on a loaded test machine; on release builds or
    // CI the loop exits in a couple of seconds.
    let boot_deadline = Instant::now() + Duration::from_secs(90);
    let ready_marker = "started application dream_acceptance";
    loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            // Daemon exited before readiness -- boot failed.
            let _ = stdout_drain.join();
            let _ = stderr_drain.join();
            let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
            panic!(
                "daemon exited before readiness banner; boot failed with {s:?}.\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        if let Ok(g) = stdout_buf.lock()
            && g.contains(ready_marker)
        {
            break;
        }
        if Instant::now() > boot_deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_drain.join();
            let _ = stderr_drain.join();
            let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
            panic!(
                "daemon did not log {ready_marker:?} within 90s.\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let pid = child.id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not exit within 5s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Daemon exited; join the drain threads before reading the buffers so we
    // get the full final stdout/stderr (including "shutdown complete").
    let _ = stdout_drain.join();
    let _ = stderr_drain.join();
    let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        status.success(),
        "daemon must exit 0 after SIGTERM, got {status:?}.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(ready_marker),
        "expected {ready_marker:?} in stdout.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("shutdown complete"),
        "expected orderly shutdown banner.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Spawn the daemon as a real long-lived process, let it come up, send SIGTERM,
/// and assert it exits cleanly (orderly shutdown). Unix-only (uses /bin/kill).
#[cfg(unix)]
#[test]
fn daemon_boots_then_shuts_down_cleanly_on_sigterm() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    // No node name -> non-distributed mode: boots the substrate and idles until
    // signalled, with no EPMD dependency (keeps the test hermetic). The seeders
    // and config resolution still run on this path.
    let mut child = Command::new(&bin)
        .arg("daemon")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Give it a moment to boot and reach the idle wait.
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "daemon must still be running before the signal"
    );

    // Send SIGTERM via /bin/kill (no extra crate dependency).
    let pid = child.id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    // It must exit (cleanly) within a short window.
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("daemon did not exit within 5s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.success(),
        "orderly shutdown must exit 0, got {status:?}"
    );

    // The shutdown line confirms the orderly path ran.
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(
        out.contains("shutdown complete"),
        "expected orderly shutdown banner, got stdout: {out:?}"
    );
}

// ---------------------------------------------------------------------------
// `-shutdown_time` enforcement (v0.6)
// ---------------------------------------------------------------------------

/// `--check` with `--shutdown-time` accepts the flag without error.
///
/// Validates that the parsed value round-trips through config resolution and
/// exits 0 -- a regression guard against future CLI refactors dropping the
/// flag or changing its name.
#[test]
fn daemon_check_shutdown_time_flag_is_accepted() {
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "shutdown_check@127.0.0.1",
            "--shutdown-time",
            "500",
        ])
        .assert()
        .success();
}

/// Daemon with no applications and `--shutdown-time 100` exits promptly after
/// SIGTERM (graceful drain completes immediately; timer never fires).
///
/// The non-distributed daemon (no `--name`) enters the teardown drain after
/// SIGTERM.  With no running application masters the pool is empty and the
/// drain returns on the first `Drained`, well within the 100ms window.
/// We measure the wall-clock time from signal to exit and require it is under
/// 1s (generous: avoids CI-timer sensitivity but catches hangs).
///
/// OTP reference: `init.erl:shutdown_timer/1` -- when `-shutdown_time N` is
/// set, teardown must complete within N ms; a clean drain exits before the
/// timer fires.
#[cfg(unix)]
#[test]
fn daemon_shutdown_time_flag_exits_within_deadline() {
    use std::io::Read;
    use std::os::unix::net::UnixDatagram;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let readiness_dir = tempfile::Builder::new()
        .prefix("sd-")
        .tempdir()
        .expect("create readiness socket directory");
    let readiness_path = readiness_dir.path().join("ready");
    let readiness = UnixDatagram::bind(&readiness_path).expect("bind readiness socket");
    readiness
        .set_nonblocking(true)
        .expect("make readiness observation nonblocking");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args(["daemon", "--shutdown-time", "100"])
        .env("NOTIFY_SOCKET", &readiness_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // A startup sleep does not establish readiness. Before READY=1,
    // SIGTERM cancels boot without entering the orderly shutdown drain.
    // Reuse the daemon startup bound, then measure only post-ready shutdown.
    let boot_deadline = Instant::now() + Duration::from_secs(90);
    let mut notification = [0_u8; 64];
    loop {
        match readiness.recv(&mut notification) {
            Ok(length) => {
                assert_eq!(&notification[..length], b"READY=1\n");
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("read daemon readiness: {error}"),
        }
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "daemon must remain running until readiness"
        );
        if Instant::now() >= boot_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not publish READY=1 within its startup budget");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let pid = child.id().to_string();
    let t0 = Instant::now();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    // Must exit within 1s (no apps: drain is immediate, well inside 100ms).
    let exit_budget = Duration::from_secs(1);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if t0.elapsed() > exit_budget {
            let _ = child.kill();
            panic!("daemon did not exit within 1s of SIGTERM (shutdown_time=100)");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(
        status.success(),
        "daemon with --shutdown-time 100 must exit 0 after SIGTERM, got {status:?}"
    );

    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(
        out.contains("shutdown complete"),
        "expected orderly shutdown banner, got stdout: {out:?}"
    );
}

// ---------------------------------------------------------------------------
// `cluster` subcommand (v0.5 Z1)
// ---------------------------------------------------------------------------

#[test]
fn cluster_ping_unreachable_peer_reports_pang() {
    // No peer is listening, so the dial fails: `cluster ping` prints `pang`
    // (the net_adm:ping value) and uses the unreachable exit class, never a
    // panic. Self-contained: it does not require EPMD to be running because the
    // EPMD lookup itself failing is a connect failure -> pang.
    dreamvm_cli()
        .args([
            "cluster",
            "ping",
            "definitely_not_running@127.0.0.1",
            "--cookie",
            "x",
        ])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("pang"));
}

#[test]
fn cluster_probes_validate_epmd_address() {
    for subcommand in ["ping", "nodes", "status"] {
        dreamvm_cli()
            .args([
                "cluster",
                subcommand,
                "peer@127.0.0.1",
                "--cookie",
                "x",
                "--epmd-address",
                "not-a-socket-address",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("--epmd-address must be"));
    }
}

// ---------------------------------------------------------------------------
// erl OTP-compat dispatch (#erl-1 / #erl-3)
// ---------------------------------------------------------------------------

/// Verify that invoking the binary as `erl` (via a symlink) routes to the
/// OTP-compat flag parser instead of clap subcommands.
///
/// The observable invariant: OTP-style flags like `+B` and `-noshell` must
/// NOT produce a clap "unrecognized argument" exit-2 error. The binary starts
/// in non-distributed daemon mode (no node name configured -> no EPMD) and
/// idles until signalled. We send SIGTERM and assert a clean exit.
///
/// This is the #erl-3 smoke test: it would have caught the regression before
/// the argv[0]-aware dispatch landed (the binary would have exited 2 with
/// clap's error for the unknown `+B` argument).
/// Spawn the `dreamvm-cli` binary symlinked as `name` with `args`, let it boot,
/// send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
///
/// Retries the whole spawn-and-SIGTERM when the child was terminated BY the
/// SIGTERM signal (`code() == None`) rather than exiting via its own handler.
/// Under full-workspace parallel load the daemon can still be installing its
/// boot SIGTERM handler at the 500ms mark, so a signal-kill is the boot race --
/// NOT the property under test -- and is retried. A clean exit with ANY code is
/// authoritative and returned: a non-zero code (e.g. clap rejecting a flag with
/// exit 2) is a real wiring failure the caller asserts on, never masked by a
/// retry. Premature exit before SIGTERM panics immediately.
#[cfg(unix)]
fn symlink_dispatch_then_sigterm(
    name: &str,
    args: &[&str],
) -> (std::process::ExitStatus, String, String) {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    const SIGTERM: i32 = 15;
    const MAX_ATTEMPTS: u32 = 6;

    for attempt in 1..=MAX_ATTEMPTS {
        let tmp = TempDir::new().expect("create tempdir");
        let link = tmp.path().join(name);
        let bin = assert_cmd::cargo::cargo_bin("dreamvm");
        symlink(&bin, &link).expect("create symlink");

        let mut child = Command::new(&link)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));

        // Scale the pre-SIGTERM boot wait UP with each attempt: a heavy boot
        // path (e.g. elixir `-S mix`) under full-workspace parallel load can take
        // longer than a fixed window to install its SIGTERM handler, so a
        // signal-kill (the boot race) on attempt N gets a longer window on N+1.
        std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));

        // Exited before SIGTERM -> a clap usage error (exit 2) or boot crash.
        // That is a real wiring failure, never the boot race; surface it loud.
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "{name} {args:?} exited prematurely with {status:?} -- expected it to be \
                 running. Likely cause: clap rejected a flag (exit 2 = usage error).\n\
                 stderr: {stderr}"
            );
        }

        let pid = child.id().to_string();
        let killed = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("send SIGTERM");
        assert!(killed.success(), "kill -TERM must succeed");

        // 30s, not 5s: under full-workspace parallel load the OTP-stack boot +
        // graceful SIGTERM drain can exceed a tight deadline. The assertion is
        // correctness (exit-0-on-SIGTERM), not speed.
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(s) = child.try_wait().expect("try_wait") {
                break s;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("{name} did not exit within 30s of SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        let mut stdout = String::new();
        let mut stderr = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();

        // Killed BY the signal (no exit code) -> the boot SIGTERM handler had
        // not installed yet: the boot race, not the property under test. Retry.
        if status.code().is_none() && status.signal() == Some(SIGTERM) && attempt < MAX_ATTEMPTS {
            eprintln!(
                "{name}: SIGTERM raced boot (attempt {attempt}/{MAX_ATTEMPTS}, signal-killed) -- retrying"
            );
            continue;
        }
        return (status, stdout, stderr);
    }
    unreachable!("loop body returns or panics on the final attempt")
}

/// Boot an already-configured `Command` (the caller decides its argv/env/PATH),
/// let it come up, send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
///
/// This is the `symlink_dispatch_then_sigterm` retry pattern factored to accept a
/// pre-built command, for callers that exercise a custom PATH / env (e.g. the
/// compat-PATH symlink discovery smoke). `make_command` is a closure because each
/// retry attempt must respawn a fresh child.
///
/// Same race contract: a signal-kill (`code() == None`, `signal() == SIGTERM`) is
/// the boot window -- the process had not installed its SIGTERM handler yet under
/// parallel load -- so it is retried with a scaled-up pre-SIGTERM wait, NOT the
/// property under test. A clean exit with ANY code is authoritative and returned;
/// the caller asserts on it. Premature exit before SIGTERM panics immediately.
#[cfg(unix)]
fn boot_then_sigterm(
    name: &str,
    mut make_command: impl FnMut() -> std::process::Command,
) -> (std::process::ExitStatus, String, String) {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const SIGTERM: i32 = 15;
    const MAX_ATTEMPTS: u32 = 6;

    for attempt in 1..=MAX_ATTEMPTS {
        let mut child = make_command()
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));

        // Scale the pre-SIGTERM boot wait UP with each attempt: a heavy boot path
        // under full-workspace parallel load can take longer than a fixed window
        // to install its SIGTERM handler, so a signal-kill (the boot race) on
        // attempt N gets a longer window on N+1.
        std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));

        // Exited before SIGTERM -> a usage error or boot crash, never the boot
        // race; surface it loud.
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut stdout = String::new();
            let mut stderr = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut stdout)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "{name} exited prematurely with {status:?} -- expected it to be \
                 running.\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }

        let pid = child.id().to_string();
        let killed = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("send SIGTERM");
        assert!(killed.success(), "kill -TERM must succeed");

        // 30s, not 5s: under full-workspace parallel load the OTP-stack boot +
        // graceful SIGTERM drain can exceed a tight deadline. The assertion is
        // correctness (exit-0-on-SIGTERM), not speed.
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(s) = child.try_wait().expect("try_wait") {
                break s;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("{name} did not exit within 30s of SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        let mut stdout = String::new();
        let mut stderr = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();

        // Killed BY the signal (no exit code) -> the SIGTERM handler had not
        // installed yet: the boot race, not the property under test. Retry.
        if status.code().is_none() && status.signal() == Some(SIGTERM) && attempt < MAX_ATTEMPTS {
            eprintln!(
                "{name}: SIGTERM raced boot (attempt {attempt}/{MAX_ATTEMPTS}, signal-killed) -- retrying"
            );
            continue;
        }
        return (status, stdout, stderr);
    }
    unreachable!("loop body returns or panics on the final attempt")
}

#[cfg(all(unix, feature = "test-observability"))]
#[test]
fn non_distributed_daemon_writes_merged_runtime_observation() {
    let temp = tempfile::tempdir().expect("create output directory");
    let output = temp.path().join("runtime-observation.json");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let (status, stdout, stderr) = boot_then_sigterm("observed daemon", || {
        let mut command = std::process::Command::new(&bin);
        command
            .args(["daemon", "--", "+S", "2"])
            .env("DREAMVM_PERF_RUNTIME_JSON", &output);
        command
    });

    assert!(
        status.success(),
        "observed daemon must stop cleanly, got {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&output).expect("daemon must write the requested report"),
    )
    .expect("report must be JSON");
    assert_eq!(report["schema"], "dreamvm-runtime-observation-v1");
    assert_eq!(report["scheduler_count"], 2);
    let schedulers = report["schedulers"].as_array().unwrap();
    assert_eq!(schedulers.len(), 2);
    for (expected_index, scheduler) in schedulers.iter().enumerate() {
        assert_eq!(scheduler["scheduler_index"], expected_index);
        assert!(scheduler["scheduler_work"].is_object());
        assert!(scheduler["message_path"].is_object());
        assert!(scheduler["garbage_collection"].is_object());
        assert!(scheduler["running_process_gc_roots"].is_object());
    }
    let scheduler_work = &report["scheduler_work"];
    assert_eq!(
        scheduler_work["useful_process_slots"].as_u64().unwrap(),
        scheduler_work["normal_process_slots"].as_u64().unwrap()
    );
    let message_path = &report["message_path"];
    assert_eq!(
        message_path["local_delivery_attempts"].as_u64().unwrap(),
        message_path["resident_admissions"].as_u64().unwrap()
            + message_path["transfer_handoffs"].as_u64().unwrap()
            + message_path["dead_target_drops"].as_u64().unwrap()
    );
    assert_eq!(
        message_path["mailbox_target_states"]
            .as_object()
            .unwrap()
            .len(),
        dreamvm_process::message_observation::MailboxTargetState::ALL.len()
    );
    let garbage_collection = &report["garbage_collection"];
    assert_eq!(
        garbage_collection["minor_requests"].as_u64().unwrap(),
        garbage_collection["minor_passes"].as_u64().unwrap()
            + garbage_collection["minor_escalations"].as_u64().unwrap()
    );
    assert_eq!(
        garbage_collection["major_full_sweep_passes"]
            .as_u64()
            .unwrap(),
        garbage_collection["major_requests"].as_u64().unwrap()
            + garbage_collection["hibernate_requests"].as_u64().unwrap()
            + garbage_collection["minor_escalations"].as_u64().unwrap()
    );
    let running_process_gc_roots = &report["running_process_gc_roots"];
    assert_eq!(
        running_process_gc_roots["running_process_root_slots"]
            .as_u64()
            .unwrap(),
        running_process_gc_roots["x_register_root_slots"]
            .as_u64()
            .unwrap()
            + running_process_gc_roots["y_stack_root_slots"]
                .as_u64()
                .unwrap()
            + running_process_gc_roots["other_root_slots"]
                .as_u64()
                .unwrap()
    );
    assert!(
        running_process_gc_roots["running_process_root_slots"]
            .as_u64()
            .unwrap()
            <= garbage_collection["root_slots_presented"].as_u64().unwrap()
    );
}

#[cfg(unix)]
#[test]
fn erl_symlink_otp_compat_dispatch_accepts_plus_b_noshell() {
    // Invoke as `erl +B -noshell` -- Gleam's compile-phase prefix flags. No node
    // name -> non-distributed; no EPMD dependency; hermetic.
    let (status, stdout, _stderr) = symlink_dispatch_then_sigterm("erl", &["+B", "-noshell"]);
    assert!(
        status.success(),
        "erl +B -noshell must exit 0 on SIGTERM, got {status:?}.\nstdout: {stdout}"
    );
    // OTP-faithful contract: a compat-tool launcher (`erl`/`escript`/...) is a
    // QUIET_LAUNCHER -- its stdout belongs to the program, so the daemon's
    // `dreamvm daemon: ...` progress/shutdown notes must NOT leak there (OTP's
    // own `erl` emits none of them). The clean exit-0 above already proves the
    // orderly shutdown; this asserts the boot did not pollute stdout. (The
    // notes remain recoverable on the operator's terms via `DREAM_LOG=info`.)
    assert!(
        !stdout.contains("dreamvm daemon"),
        "erl +B -noshell stdout must carry no daemon chatter (OTP-faithful \
         quiet launcher).\nstdout: {stdout}"
    );
}

/// `-env NAME VALUE` is consumed by erlexec before boot. DREAM applies it to
/// the VM-owned environment without leaking it into the host process.
#[cfg(unix)]
#[test]
fn erl_symlink_env_flag_is_visible_to_beam() {
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("create tempdir");
    let erl_path = tmp.path().join("erl");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    symlink(&bin, &erl_path).expect("create erl symlink");

    let out = Command::new(&erl_path)
        .args([
            "-env",
            "DREAM_ENV_PROBE",
            "from-erl-flag",
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [os:getenv(\"DREAM_ENV_PROBE\")]), halt(0).",
        ])
        .env_remove("DREAM_ENV_PROBE")
        .env("HOME", tmp.path())
        .output()
        .expect("spawn erl");

    assert!(
        out.status.success(),
        "erl -env failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "from-erl-flag\n");
}

/// Both public launcher forms implement Elixir's detached `run_erl` contract
/// without invoking host Elixir or OTP executables. This speaks the small
/// `to_erl` wire protocol directly: attach, negotiate version 1, evaluate one
/// IEx expression, and halt the VM. The output must be visible both live and in
/// `erlang.log.1`, and VM exit removes the FIFO pair.
#[cfg(unix)]
#[test]
fn iex_pipe_to_works_for_namespaced_and_basename_launchers() {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn write_all(fd: &OwnedFd, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match rustix::io::write(fd, bytes) {
                Ok(count) => bytes = &bytes[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => panic!("write detached IEx pipe: {error}"),
            }
        }
    }

    fn read_until(fd: &OwnedFd, needle: &[u8]) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut received = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            match rustix::io::read(fd, &mut buffer) {
                Ok(0) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                Ok(count) => {
                    received.extend_from_slice(&buffer[..count]);
                    if received
                        .windows(needle.len())
                        .any(|window| window == needle)
                    {
                        return received;
                    }
                }
                Err(error) => panic!("read detached IEx pipe: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "detached IEx output did not contain {:?}:\n{}",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(&received)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for(path: &std::path::Path, exists: bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while path.exists() != exists {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {} to {}",
                path.display(),
                if exists { "exist" } else { "be removed" }
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_text(path: &std::path::Path, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let contents = std::fs::read_to_string(path).unwrap_or_default();
            if contents.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {} to contain {needle:?}:\n{contents}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct ShutdownGuard {
        input: Option<OwnedFd>,
    }

    impl ShutdownGuard {
        fn input(&self) -> &OwnedFd {
            self.input.as_ref().unwrap()
        }

        fn halt(&mut self) {
            if let Some(input) = self.input.take() {
                write_all(&input, b"System.halt(0)\n");
            }
        }
    }

    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            self.halt();
        }
    }

    let tmp = TempDir::new().expect("create pipe-to tempdir");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let iex_path = tmp.path().join("iex");
    symlink(&bin, &iex_path).expect("create iex symlink");

    for (case, namespaced) in [("namespaced", true), ("basename", false)] {
        let root = tmp.path().join(case);
        let pipe_dir = root.join("pipe");
        let log_dir = root.join("log");
        let dot_iex = root.join("empty.exs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&dot_iex, "").unwrap();

        let mut command = if namespaced {
            let mut command = std::process::Command::new(&bin);
            command.arg("iex");
            command
        } else {
            std::process::Command::new(&iex_path)
        };
        let launch = command
            .arg("--pipe-to")
            .arg(&pipe_dir)
            .arg(&log_dir)
            .arg("--dot-iex")
            .arg(&dot_iex)
            .env("HOME", &root)
            .output()
            .expect("launch detached IEx");
        assert!(
            launch.status.success(),
            "{case} --pipe-to failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&launch.stdout),
            String::from_utf8_lossy(&launch.stderr)
        );

        let output_pipe = pipe_dir.join("erlang.pipe.1.r");
        let input_pipe = pipe_dir.join("erlang.pipe.1.w");
        wait_for(&output_pipe, true);
        wait_for(&input_pipe, true);

        // `to_erl` opens the server-output side first, then its input side.
        let mut output = open(
            &output_pipe,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open detached IEx output pipe");
        let input = open(
            &input_pipe,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open detached IEx input pipe");
        let mut shutdown = ShutdownGuard { input: Some(input) };
        write_all(shutdown.input(), b"\x1bl");
        assert_eq!(
            read_until(&output, b"[run_erl v1-0]\n"),
            b"[run_erl v1-0]\n"
        );
        write_all(shutdown.input(), b"\x1b_version=1\x1b\\");

        let marker = format!("DREAM_PIPE_TO_{case}");
        write_all(
            shutdown.input(),
            format!("IO.puts(\"{marker}\")\n").as_bytes(),
        );
        let live = read_until(&output, marker.as_bytes());
        assert!(
            live.windows(marker.len())
                .any(|window| window == marker.as_bytes())
        );

        // A client can otherwise retain arbitrary memory by beginning an APC
        // control frame and never terminating it. Exercise the hard bound on
        // one launcher form, including the diagnostic, detach, and fresh
        // handshake required before any later bytes may reach the PTY.
        if namespaced {
            let mut malformed = b"\x1b_".to_vec();
            malformed.resize(9000, b'x');
            write_all(shutdown.input(), &malformed);
            wait_for_text(
                &log_dir.join("run_erl.log"),
                "detaching pipe client: control frame exceeded 8192 bytes",
            );
            drop(output);
            output = open(
                &output_pipe,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .expect("reopen detached IEx output pipe");
            write_all(shutdown.input(), b"discarded shell input\n\x1bl");
            assert_eq!(
                read_until(&output, b"[run_erl v1-0]\n"),
                b"[run_erl v1-0]\n"
            );
        }
        shutdown.halt();
        drop(output);

        wait_for(&output_pipe, false);
        wait_for(&input_pipe, false);
        let log = std::fs::read(log_dir.join("erlang.log.1")).expect("read detached IEx log");
        assert!(
            log.windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "{case} detached log did not contain marker:\n{}",
            String::from_utf8_lossy(&log)
        );
    }
}

/// Standalone `to_erl` owns a real terminal while attached. This exercises the
/// exact OTP termios profile, the v1 initial and post-attach resize frames,
/// SIGINT-to-break translation, and RAII restoration after Ctrl-D.
#[cfg(unix)]
#[test]
fn to_erl_pty_mode_resize_interrupt_and_restore_match_otp() {
    use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
    use rustix::process::{Pid, Signal, kill_process};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{
        InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize, tcgetattr, tcsetwinsize,
    };
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn write_all(fd: &OwnedFd, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match rustix::io::write(fd, bytes) {
                Ok(0) => panic!("FIFO write made no progress"),
                Ok(count) => bytes = &bytes[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => panic!("write test endpoint: {error}"),
            }
        }
    }

    fn read_until(fd: &OwnedFd, needle: &[u8], context: &str) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut received = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            match rustix::io::read(fd, &mut buffer) {
                Ok(0) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                Ok(count) => {
                    received.extend_from_slice(&buffer[..count]);
                    if received.windows(needle.len()).any(|bytes| bytes == needle) {
                        return received;
                    }
                }
                Err(error) => panic!("read {context}: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {context} {needle:?}; got {received:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let temp = tempfile::TempDir::new().unwrap();
    let base = temp.path().join("erlang.pipe.1");
    let output_path = temp.path().join("erlang.pipe.1.r");
    let input_path = temp.path().join("erlang.pipe.1.w");
    mkfifoat(CWD, &output_path, Mode::RUSR | Mode::WUSR).unwrap();
    mkfifoat(CWD, &input_path, Mode::RUSR | Mode::WUSR).unwrap();
    let server_input = open(
        &input_path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();

    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave_name = ptsname(&master, Vec::new()).unwrap();
    let slave = open(&slave_name, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).unwrap();
    let original = tcgetattr(&slave).unwrap();
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();

    let compat = compat_path_symlink_dir();
    let mut child = std::process::Command::new(compat.path().join("to_erl"))
        .arg(&base)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let server_output = loop {
        match open(
            &output_path,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => break fd,
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("open fake run_erl output: {error}"),
        }
        assert!(Instant::now() < deadline, "to_erl did not open output FIFO");
        std::thread::sleep(Duration::from_millis(10));
    };

    read_until(&server_input, b"\x1bl", "attach frame");
    write_all(&server_output, b"[run_erl v1-0]\n");
    let negotiation = read_until(
        &server_input,
        b"\x1b_winsize=80,24\x1b\\",
        "initial window-size frame",
    );
    assert!(
        negotiation
            .windows(b"\x1b_version=1\x1b\\".len())
            .any(|bytes| bytes == b"\x1b_version=1\x1b\\"),
        "missing protocol-v1 selection: {negotiation:?}"
    );

    let attached = tcgetattr(&slave).unwrap();
    assert_eq!(
        attached.input_modes,
        InputModes::BRKINT | InputModes::IGNPAR
    );
    let mut expected_output = OutputModes::OPOST;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    expected_output.insert(OutputModes::XTABS);
    assert_eq!(attached.output_modes, expected_output);
    assert_eq!(attached.control_modes, original.control_modes);
    assert_eq!(attached.local_modes, LocalModes::empty());
    assert_eq!(attached.special_codes[SpecialCodeIndex::VMIN], 0);
    assert_eq!(attached.special_codes[SpecialCodeIndex::VTIME], 0);
    assert_eq!(attached.special_codes[SpecialCodeIndex::VINTR], 3);

    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 43,
            ws_col: 132,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let child_pid = Pid::from_raw(child.id() as i32).unwrap();
    kill_process(child_pid, Signal::WINCH).unwrap();
    read_until(
        &server_input,
        b"\x1b_winsize=132,43\x1b\\",
        "resized window frame",
    );

    kill_process(child_pid, Signal::INT).unwrap();
    read_until(&server_input, b"\x03", "SIGINT break byte");

    write_all(&master, b"\x04");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "to_erl did not detach on Ctrl-D");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "to_erl exited with {status}");
    let restored = tcgetattr(&slave).unwrap();
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.output_modes, original.output_modes);
    assert_eq!(restored.control_modes, original.control_modes);
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_speed(), original.input_speed());
    assert_eq!(restored.output_speed(), original.output_speed());
    for index in [
        SpecialCodeIndex::VMIN,
        SpecialCodeIndex::VTIME,
        SpecialCodeIndex::VINTR,
    ] {
        assert_eq!(restored.special_codes[index], original.special_codes[index]);
    }

    drop(server_output);
    drop(server_input);
    let output = stdout_reader.join().unwrap();
    let diagnostic = stderr_reader.join().unwrap();
    assert!(output.is_empty(), "unexpected terminal output: {output:?}");
    assert!(
        diagnostic
            .windows(b"[Break]".len())
            .any(|bytes| bytes == b"[Break]"),
        "SIGINT diagnostic missing: {}",
        String::from_utf8_lossy(&diagnostic)
    );
    assert!(
        diagnostic
            .windows(b"[Quit]".len())
            .any(|bytes| bytes == b"[Quit]"),
        "detach diagnostic missing: {}",
        String::from_utf8_lossy(&diagnostic)
    );
}

/// Drive the standalone OTP command-line shape on both pinned OTP and DREAM:
/// `run_erl -daemon DIR/ LOG/ COMMAND`, followed by `to_erl DIR/`. Both clients
/// must negotiate protocol v1 internally, hide the handshake banner, forward
/// live child output, and detach on Ctrl-D without stopping the child.
#[cfg(unix)]
#[test]
#[ignore = "requires pinned OTP run_erl/to_erl; run as a strict compatibility check"]
fn compatibility_standalone_run_erl_to_erl_matches_otp() {
    use std::io::Write;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Observation {
        output: String,
        diagnostic: String,
    }

    fn drive(run_erl: &std::path::Path, to_erl: &std::path::Path, label: &str) -> Observation {
        let temp = tempfile::TempDir::new().expect("create standalone pipe tempdir");
        let pipe = temp.path().join("pipe");
        let log = temp.path().join("log");
        std::fs::create_dir(&pipe).unwrap();
        std::fs::create_dir(&log).unwrap();
        let pipe_arg = format!("{}/", pipe.display());
        let log_arg = format!("{}/", log.display());

        let launch = std::process::Command::new(run_erl)
            .args([
                "-daemon",
                &pipe_arg,
                &log_arg,
                "sleep 1; printf 'STANDALONE_READY\\n'; sleep 3",
            ])
            .output()
            .unwrap_or_else(|error| panic!("spawn {label} run_erl: {error}"));
        assert!(
            launch.status.success(),
            "{label} run_erl failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&launch.stdout),
            String::from_utf8_lossy(&launch.stderr)
        );

        let output_pipe = pipe.join("erlang.pipe.1.r");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !output_pipe.exists() {
            assert!(
                Instant::now() < deadline,
                "{label} did not create its FIFO pair"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut client = std::process::Command::new(to_erl)
            .arg(&pipe_arg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {label} to_erl: {error}"));
        let mut input = client.stdin.take().expect("piped to_erl stdin");
        let detach = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            input.write_all(b"\x04").expect("send Ctrl-D to to_erl");
        });
        let attached = client
            .wait_with_output()
            .unwrap_or_else(|error| panic!("wait for {label} to_erl: {error}"));
        detach.join().expect("join detach writer");
        assert!(
            attached.status.success(),
            "{label} to_erl did not exit cleanly"
        );

        let output = String::from_utf8_lossy(&attached.stdout).into_owned();
        let diagnostic = String::from_utf8_lossy(&attached.stderr).into_owned();
        assert!(
            output.contains("STANDALONE_READY"),
            "{label} to_erl did not forward live output:\n{output}\n{diagnostic}"
        );
        assert!(
            !output.contains("[run_erl v1-0]"),
            "{label} to_erl leaked the protocol handshake to the terminal: {output:?}"
        );
        assert!(
            diagnostic.contains("Attaching to") && diagnostic.contains("^D to exit"),
            "{label} to_erl attach diagnostic diverged: {diagnostic:?}"
        );
        Observation { output, diagnostic }
    }

    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let compat = compat_path_symlink_dir();
    let otp = drive(
        &otp_root.join("bin/run_erl"),
        &otp_root.join("bin/to_erl"),
        "OTP",
    );
    let dream = drive(
        &compat.path().join("run_erl"),
        &compat.path().join("to_erl"),
        "DREAM",
    );

    assert_eq!(
        dream.output.contains("STANDALONE_READY"),
        otp.output.contains("STANDALONE_READY")
    );
    assert_eq!(
        dream.diagnostic.contains("[Quit]"),
        otp.diagnostic.contains("[Quit]")
    );
}

#[test]
fn pipe_to_requires_both_directories() {
    dreamvm_cli()
        .args(["iex", "--pipe-to", "only-one"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "--pipe-to requires PIPEDIR and LOGDIR",
        ));
}

#[cfg(unix)]
#[test]
fn pipe_to_rejects_invalid_log_rotation_bounds_before_starting_the_vm() {
    let temp = tempfile::tempdir().unwrap();
    let pipe_dir = temp.path().join("pipe");
    let log_dir = temp.path().join("log");
    dreamvm_cli()
        .arg("iex")
        .arg("--pipe-to")
        .arg(&pipe_dir)
        .arg(&log_dir)
        .env("RUN_ERL_LOG_MAXSIZE", "999")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "RUN_ERL_LOG_MAXSIZE must be between 1000 and 1073741824",
        ));
    assert!(!pipe_dir.join("erlang.pipe.1.r").exists());
    assert!(!pipe_dir.join("erlang.pipe.1.w").exists());
}

/// Differential: DREAM's detached launcher must timestamp its rotating log the
/// way OTP's own `run_erl` does when the `RUN_ERL_LOG_ALIVE_*` environment is
/// set. Both write the alive-format timestamp into the `LOGGING STARTED` banner
/// (run_erl.c:870-885) and an `===== ALIVE <ts>` line once the log has sat idle
/// for `RUN_ERL_LOG_ALIVE_MINUTES` (run_erl.c:592-614). We drive the pinned
/// `run_erl` and DREAM side by side under an identical format
/// (`%Y-%Z` in UTC, where gmtime renders the timezone field as the
/// deterministic `GMT`) and compare the two logs with the instant masked out.
///
/// The alive cadence bottoms out at one minute in OTP, so this waits ~70s; it
/// is `#[ignore]` and runs in the strict compatibility lane.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP run_erl and waits a full alive minute; run as a strict compatibility check"]
fn compatibility_detached_launcher_heartbeat_matches_run_erl() {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::process::{Pid, Signal, kill_process_group};
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let otp_root = mise_otp_root_dir().expect("mise-selected OTP install is required");
    let run_erl = otp_root.join("bin").join("run_erl");
    assert!(run_erl.is_file(), "pinned run_erl missing: {run_erl:?}");

    // A literal `-` between two specifiers proves the format string is threaded
    // verbatim; `%Z` under UTC is the stable `UTC` abbreviation, and `%Y` is the
    // only digit run, so masking `[0-9]+` leaves an identical shape either side.
    let alive_env = [
        ("RUN_ERL_LOG_ALIVE_MINUTES", "1"),
        ("RUN_ERL_LOG_ALIVE_FORMAT", "%Y-%Z"),
        ("RUN_ERL_LOG_ALIVE_IN_UTC", "1"),
    ];

    fn mask_digits(line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut in_digits = false;
        for ch in line.chars() {
            if ch.is_ascii_digit() {
                if !in_digits {
                    out.push('N');
                    in_digits = true;
                }
            } else {
                out.push(ch);
                in_digits = false;
            }
        }
        out
    }

    fn marker_line(log: &std::path::Path, needle: &str) -> Option<String> {
        let text = std::fs::read_to_string(log).ok()?;
        text.lines()
            .find(|line| line.contains(needle))
            .map(|line| line.trim_end().to_string())
    }

    let tmp = tempfile::TempDir::new().expect("create heartbeat tempdir");

    // --- OTP run_erl side, supervising a quiet child in its own process group.
    let otp_pipe = tmp.path().join("otp/pipe");
    let otp_log = tmp.path().join("otp/log");
    std::fs::create_dir_all(&otp_pipe).unwrap();
    std::fs::create_dir_all(&otp_log).unwrap();
    let mut otp_command = std::process::Command::new(&run_erl);
    otp_command
        .arg(format!("{}/", otp_pipe.display()))
        .arg(&otp_log)
        .arg("sleep 120")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (name, value) in alive_env {
        otp_command.env(name, value);
    }
    let otp_child = otp_command.spawn().expect("spawn OTP run_erl");
    let otp_pgid = Pid::from_raw(otp_child.id() as i32).expect("run_erl pid");
    struct GroupKill(Option<Pid>);
    impl Drop for GroupKill {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take() {
                let _ = kill_process_group(pid, Signal::TERM);
            }
        }
    }
    let mut otp_child = otp_child;
    let _otp_guard = GroupKill(Some(otp_pgid));

    // --- DREAM detached launcher side.
    let dream_root = tmp.path().join("dream");
    let dream_pipe = dream_root.join("pipe");
    let dream_log = dream_root.join("log");
    let dot_iex = dream_root.join("empty.exs");
    std::fs::create_dir_all(&dream_root).unwrap();
    std::fs::write(&dot_iex, "").unwrap();
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream_command = std::process::Command::new(&bin);
    dream_command
        .arg("iex")
        .arg("--pipe-to")
        .arg(&dream_pipe)
        .arg(&dream_log)
        .arg("--dot-iex")
        .arg(&dot_iex)
        .env("HOME", &dream_root);
    for (name, value) in alive_env {
        dream_command.env(name, value);
    }
    let dream_launch = dream_command.output().expect("launch detached DREAM iex");
    assert!(
        dream_launch.status.success(),
        "DREAM --pipe-to failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&dream_launch.stdout),
        String::from_utf8_lossy(&dream_launch.stderr)
    );

    // Halt the detached DREAM VM on the way out: plain bytes on the input FIFO
    // are forwarded to the PTY, so `System.halt/1` reaches IEx with no attach.
    struct HaltDream(std::path::PathBuf);
    impl Drop for HaltDream {
        fn drop(&mut self) {
            if let Ok(input) = open(
                &self.0,
                OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                let _ = rustix::io::write(&input, b"System.halt(0)\n");
            }
        }
    }
    let _dream_guard = HaltDream(dream_pipe.join("erlang.pipe.1.w"));

    let otp_log_file = otp_log.join("erlang.log.1");
    let dream_log_file = dream_log.join("erlang.log.1");

    // The LOGGING STARTED banner is written the instant each log opens, so the
    // format + UTC differential resolves without waiting for the alive period.
    let header_deadline = Instant::now() + Duration::from_secs(30);
    let (otp_header, dream_header) = loop {
        if let (Some(otp), Some(dream)) = (
            marker_line(&otp_log_file, "LOGGING STARTED"),
            marker_line(&dream_log_file, "LOGGING STARTED"),
        ) {
            break (otp, dream);
        }
        assert!(
            Instant::now() < header_deadline,
            "LOGGING STARTED banner did not appear in both logs"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let otp_header = mask_digits(&otp_header);
    let dream_header = mask_digits(&dream_header);
    assert_eq!(
        dream_header, otp_header,
        "header timestamp shape diverged from run_erl"
    );
    assert!(
        otp_header.ends_with("-GMT"),
        "expected the %Y-%Z gmtime format in the banner, got {otp_header:?}"
    );

    // The ALIVE line needs a full idle minute (the OTP floor for the cadence).
    let alive_deadline = Instant::now() + Duration::from_secs(110);
    let (otp_alive, dream_alive) = loop {
        if let (Some(otp), Some(dream)) = (
            marker_line(&otp_log_file, "===== ALIVE "),
            marker_line(&dream_log_file, "===== ALIVE "),
        ) {
            break (otp, dream);
        }
        assert!(
            Instant::now() < alive_deadline,
            "ALIVE heartbeat did not appear in both logs within the idle window\n\
             OTP:\n{}\nDREAM:\n{}",
            std::fs::read_to_string(&otp_log_file).unwrap_or_default(),
            std::fs::read_to_string(&dream_log_file).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let otp_alive = mask_digits(&otp_alive);
    let dream_alive = mask_digits(&dream_alive);
    assert_eq!(
        dream_alive, otp_alive,
        "ALIVE line shape diverged from run_erl"
    );
    assert_eq!(
        otp_alive, "===== ALIVE N-GMT",
        "unexpected run_erl ALIVE line shape"
    );

    let _ = otp_child.kill();
    let _ = otp_child.wait();
}

/// Pin the OTP semantics DREAM's RUN_ERL_DISABLE_FLOWCNTRL handling matches.
/// run_erl (run_erl.c:1096-1113) clears `IXON`/`IXOFF` on the child's terminal
/// when the variable is set; we prove it against the pinned `run_erl` by having
/// it supervise `stty -a`, whose flag dump lands in `erlang.log.1`. DREAM's own
/// launcher child is always the VM, so `stty` cannot be routed through its side
/// -- the DREAM half of this parity is the real-PTY `disable_flow_control` unit
/// test in `pipe_to.rs`, which drives the identical rustix `tcsetattr` calls.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP run_erl; run as a strict compatibility check"]
fn compatibility_run_erl_disable_flowcntrl_clears_xon_xoff() {
    use std::time::{Duration, Instant};

    let otp_root = mise_otp_root_dir().expect("mise-selected OTP install is required");
    let run_erl = otp_root.join("bin").join("run_erl");
    assert!(run_erl.is_file(), "pinned run_erl missing: {run_erl:?}");

    // stty -a prints "-flag" when a flag is off and "flag" when on, as a token
    // delimited by whitespace or ';'. Returns Some(true) when disabled.
    fn flag_disabled(log_text: &str, flag: &str) -> Option<bool> {
        let off = format!("-{flag}");
        for token in log_text.split(|c: char| c.is_whitespace() || c == ';') {
            let token = token.trim();
            if token == flag {
                return Some(false);
            }
            if token == off {
                return Some(true);
            }
        }
        None
    }

    // Drive run_erl with `stty -a` and return whether ixon/ixoff read disabled.
    fn run_and_read(run_erl: &std::path::Path, disable: bool) -> (bool, bool) {
        let tmp = tempfile::TempDir::new().expect("create flowcntrl tempdir");
        let pipe = tmp.path().join("pipe");
        let log = tmp.path().join("log");
        std::fs::create_dir_all(&pipe).unwrap();
        std::fs::create_dir_all(&log).unwrap();
        let mut command = std::process::Command::new(run_erl);
        command
            .arg(format!("{}/", pipe.display()))
            .arg(&log)
            // A short sleep keeps the log open long enough to flush stty's dump.
            .arg("stty -a; sleep 1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if disable {
            command.env("RUN_ERL_DISABLE_FLOWCNTRL", "1");
        } else {
            command.env_remove("RUN_ERL_DISABLE_FLOWCNTRL");
        }
        let mut child = command.spawn().expect("spawn OTP run_erl");

        let log_file = log.join("erlang.log.1");
        let deadline = Instant::now() + Duration::from_secs(30);
        let (ixon, ixoff) = loop {
            let text = std::fs::read_to_string(&log_file).unwrap_or_default();
            if let (Some(ixon), Some(ixoff)) =
                (flag_disabled(&text, "ixon"), flag_disabled(&text, "ixoff"))
            {
                break (ixon, ixoff);
            }
            assert!(
                Instant::now() < deadline,
                "stty flag dump did not appear (disable={disable}):\n{text}"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        let _ = child.kill();
        let _ = child.wait();
        (ixon, ixoff)
    }

    // With the variable set, run_erl clears both flow-control bits.
    let (ixon_off, ixoff_off) = run_and_read(&run_erl, true);
    assert!(ixon_off, "RUN_ERL_DISABLE_FLOWCNTRL must clear IXON");
    assert!(ixoff_off, "RUN_ERL_DISABLE_FLOWCNTRL must clear IXOFF");

    // Without it, the terminal keeps its default XON output flow control.
    let (ixon_off_default, _) = run_and_read(&run_erl, false);
    assert!(
        !ixon_off_default,
        "IXON should stay enabled without RUN_ERL_DISABLE_FLOWCNTRL"
    );
}

/// CB-4f (Elixir follow-up): a recognised + accepted Elixir CLI flag set must
/// NOT raise -- the classifier only fails loud for the genuinely-unimplemented
/// surface. `-e` (passthrough to the `:elixir` CLI) plus `-S` (which ends the
/// Elixir-level scan, handing the task tail to the CLI) must reach the daemon's
/// boot path, not a usage error. SIGTERM-clean proves the wiring.
#[cfg(unix)]
#[test]
fn elixir_symlink_accepted_cli_flags_do_not_raise() {
    // `-S mix` ends the Elixir-level classification at `-S`; a flag-looking
    // token in the task tail must not trip the classifier.
    let (status, _stdout, stderr) =
        symlink_dispatch_then_sigterm("elixir", &["-S", "mix", "--pipe-to"]);
    assert!(
        status.success(),
        "accepted Elixir CLI flags must boot + exit 0 on SIGTERM, got {status:?}\n\
         stderr: {stderr}"
    );
    assert!(
        !stderr.contains("not yet supported"),
        "the -S task tail must not raise the compat gap, got:\n{stderr}"
    );
}

/// `iex` symlink routes through the same OTP-compat path as `erl`.
///
/// Elixir's `iex` invokes `erl -noshell -s elixir start_iex -extra ...`.
/// When the binary is symlinked as `iex`, it must use the same dispatch.
/// Minimal check: `iex -noshell` starts and accepts SIGTERM cleanly.
#[cfg(unix)]
#[test]
fn iex_symlink_otp_compat_dispatch_accepts_noshell() {
    let (status, _stdout, _stderr) = symlink_dispatch_then_sigterm("iex", &["-noshell"]);
    assert!(
        status.success(),
        "iex -noshell must exit 0 on SIGTERM, got {status:?}"
    );
}

/// The `mix` symlink dispatches through `mix_erl_flags`, not clap.
///
/// When the binary is symlinked as `mix`, argv[0]-aware dispatch must route
/// to `mix_erl_flags` -- i.e. direct `Mix.CLI.main()` evaluation -- rather
/// than handing argv to clap (which would reject `-noshell` as an unrecognised
/// argument and exit 2). It proves that `-noshell` reaches the OTP flag parser,
/// the daemon starts, and exits cleanly on SIGTERM.
#[cfg(unix)]
#[test]
fn mix_symlink_otp_compat_dispatch_accepts_noshell() {
    let (status, _stdout, _stderr) = symlink_dispatch_then_sigterm("mix", &["-noshell"]);
    assert!(
        status.success(),
        "mix -noshell must exit 0 on SIGTERM, got {status:?}"
    );
}

/// CB-4c: a user's shell must resolve `erl` to DREAM's compat symlink when the
/// DREAM bin dir is first on PATH.
#[cfg(unix)]
#[test]
fn compat_path_resolves_erl_to_temp_dream_symlink() {
    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    let mut command = std::process::Command::new("sh");
    command.args(["-c", "command -v erl"]).env("PATH", &path);
    let out = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(5),
        "command -v erl with compat PATH",
    );

    assert!(
        out.status.success(),
        "command -v erl failed: {}",
        out.stderr
    );
    assert_eq!(
        out.stdout.trim(),
        symlinks.path().join("erl").to_str().unwrap(),
        "PATH lookup must choose DREAM's erl symlink first"
    );
}

/// CB-4c: the Erlang-family basenames must run through PATH symlinks, while
/// OTP root discovery skips those symlinks and finds the real pinned OTP.
#[cfg(unix)]
#[test]
fn compat_path_erlang_frontends_match_pinned_otp_smokes() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping CB-4c PATH smoke: mise OTP 29.0.5 not installed");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    let real_erlc = otp_root.join("bin/erlc");
    let real_escript = otp_root.join("bin/escript");
    if !(real_erl.is_file() && real_erlc.is_file() && real_escript.is_file()) {
        eprintln!("skipping CB-4c PATH smoke: pinned OTP frontends are incomplete");
        return;
    }

    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());
    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. Eight legs run sequentially -- four frontends on
    // each engine -- so what has to fit under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: 6.0s for the whole test, so under a second a leg.
    // These are smoke calls: `erl -eval halt()`, `erlc --version`, `escript -h`,
    // and one small compile. One shared 30s constant across all eight summed to
    // 240s against the 180s cap, so no leg's diagnostic could fire.
    //
    // The C BEAM legs shell out to the pinned OTP frontends, which DREAM's build
    // profile does not touch, so a flat constant is the honest description. The
    // DREAM legs run the same four frontends on DREAM's own launcher and do pay
    // the debug penalty, so they take `scaled`. That lands at 80s in a debug
    // build and 44s in a release one.
    let c_beam_smoke_timeout = std::time::Duration::from_secs(10);
    let dream_smoke_timeout = support::scaled(std::time::Duration::from_secs(1));
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), "halt().".into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(c_erl, c_beam_smoke_timeout, "C BEAM erl -eval halt");

    let mut dream_erl = dream_path_command("erl", &path);
    dream_erl.args(&eval_args);
    let dream_erl =
        command_output_with_timeout(dream_erl, dream_smoke_timeout, "DREAM erl -eval halt");
    assert_eq!(dream_erl.status.code(), c_erl.status.code());
    assert_eq!(dream_erl.stdout, c_erl.stdout);
    assert_eq!(dream_erl.stderr, c_erl.stderr);

    let mut c_erlc_version = std::process::Command::new(&real_erlc);
    c_erlc_version.arg("--version");
    let c_erlc_version = command_output_with_timeout(
        c_erlc_version,
        c_beam_smoke_timeout,
        "C BEAM erlc --version",
    );

    let mut dream_erlc_version = dream_path_command("erlc", &path);
    dream_erlc_version.arg("--version");
    let dream_erlc_version = command_output_with_timeout(
        dream_erlc_version,
        dream_smoke_timeout,
        "DREAM erlc --version",
    );
    assert_eq!(
        dream_erlc_version.status.code(),
        c_erlc_version.status.code()
    );
    assert_eq!(dream_erlc_version.stdout, c_erlc_version.stdout);
    assert_eq!(dream_erlc_version.stderr, c_erlc_version.stderr);

    let mut c_escript_help = std::process::Command::new(&real_escript);
    c_escript_help.arg("-h");
    let c_escript_help =
        command_output_with_timeout(c_escript_help, c_beam_smoke_timeout, "C BEAM escript -h");

    let mut dream_escript_help = dream_path_command("escript", &path);
    dream_escript_help.arg("-h");
    let dream_escript_help =
        command_output_with_timeout(dream_escript_help, dream_smoke_timeout, "DREAM escript -h");
    assert_eq!(
        dream_escript_help.status.code(),
        c_escript_help.status.code()
    );
    assert_eq!(dream_escript_help.stdout, c_escript_help.stdout);
    assert_eq!(dream_escript_help.stderr, c_escript_help.stderr);

    let compile_dir = tempfile::TempDir::new().expect("create erlc compile tempdir");
    let source = compile_dir.path().join("cb4c_path_probe.erl");
    std::fs::write(
        &source,
        "-module(cb4c_path_probe).\n-export([main/0]).\nmain() -> ok.\n",
    )
    .expect("write erlc source");
    let c_out = compile_dir.path().join("c_beam");
    let dream_out = compile_dir.path().join("dream");
    std::fs::create_dir_all(&c_out).expect("create C BEAM output dir");
    std::fs::create_dir_all(&dream_out).expect("create DREAM output dir");

    let mut c_compile = std::process::Command::new(&real_erlc);
    c_compile.arg("-o").arg(&c_out).arg(&source);
    let c_compile =
        command_output_with_timeout(c_compile, c_beam_smoke_timeout, "C BEAM erlc compile");

    let mut dream_compile = dream_path_command("erlc", &path);
    dream_compile.arg("-o").arg(&dream_out).arg(&source);
    let dream_compile =
        command_output_with_timeout(dream_compile, dream_smoke_timeout, "DREAM erlc compile");
    assert_eq!(dream_compile.status.code(), c_compile.status.code());
    assert_eq!(dream_compile.stdout, c_compile.stdout);
    assert_eq!(dream_compile.stderr, c_compile.stderr);
    assert!(
        dream_out.join("cb4c_path_probe.beam").is_file(),
        "DREAM erlc through PATH must write the compiled beam"
    );
}

#[cfg(unix)]
fn find_file_named(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    find_path_named(root, name, false)
}

#[cfg(unix)]
fn find_dir_ending_with(root: &std::path::Path, suffix: &str) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(suffix))
            {
                return Some(path);
            }
            stack.push(path);
        }
    }
    None
}

#[cfg(unix)]
fn find_path_named(
    root: &std::path::Path,
    name: &str,
    want_dir: bool,
) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let is_dir = path.is_dir();
            if path.file_name().and_then(|n| n.to_str()) == Some(name) && is_dir == want_dir {
                return Some(path);
            }
            if is_dir {
                stack.push(path);
            }
        }
    }
    None
}

/// DT-CT-2: run OTP's Common Test runner against a prebuilt suite through
/// DREAM and assert the captured C BEAM oracle shape: two passing cases, two
/// failing cases, no skips, and ct_run's failed-testcase exit status.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_prebuilt_trivial_suite_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping DT-CT-2 acceptance: mise OTP 29.0.5 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("trivial_SUITE.beam"),
        dreamvm_test_fixtures::fixture_bytes("trivial_SUITE"),
    )
    .expect("write prebuilt trivial_SUITE.beam");

    let node = format!(
        "ctdt2{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("trivial_SUITE")
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        "DREAM ct_run DT-CT-2 trivial_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    assert!(
        combined.contains("2 ok, 2 failed of 4 test cases"),
        "ct_run summary must match the captured C BEAM oracle\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    assert!(
        log_dir.path().join("index.html").is_file(),
        "CT logdir must contain index.html under {}",
        log_dir.path().display()
    );
    assert!(
        log_dir.path().join("all_runs.html").is_file(),
        "CT logdir must contain all_runs.html under {}",
        log_dir.path().display()
    );
    assert!(
        find_file_named(log_dir.path(), "totals.info").is_some(),
        "CT logdir must contain a timestamped run totals.info under {}",
        log_dir.path().display()
    );
    assert!(
        find_dir_ending_with(log_dir.path(), "trivial_SUITE.logs").is_some(),
        "CT logdir must contain a per-suite trivial_SUITE.logs tree under {}",
        log_dir.path().display()
    );
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    assert!(
        suite_log_text.contains("fail_one") && suite_log_text.contains("fail_two"),
        "suite.log must record the failing testcase names. suite.log:\n{suite_log_text}"
    );
}

/// DT-CT-2 (deep surface): run OTP's Common Test runner against a prebuilt
/// suite that exercises the *full* per-case surface -- a passing case, a
/// crashing failure, a `ct:fail/1` failure, an explicit `{skip, _}` return,
/// `ct:comment/1`, `ct:get_config`, `ct:pal`/`ct:log`, init/end suite-,
/// group-, and testcase-callbacks (asserted in-band so a wrong Config thread
/// or a wrong callback order fails the case), and a test group via
/// `groups/0` + `{group, _}` in `all/0`.
///
/// The captured C BEAM oracle (OTP 29.0.5, `ct:run_test/1` on the same
/// `deep_SUITE.beam`) is `{5, 2, {1, 0}}` -- 5 ok, 2 failed, 1 user-skip,
/// 0 auto-skip of 8 test cases -> `EXIT_STATUS_TEST_CASE_FAILED` (1). DREAM
/// must match the summary tally, the exit code, and the per-case results in
/// the suite.log.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_deep_suite_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping DT-CT-2 deep acceptance: mise OTP 29.0.5 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("deep_SUITE.beam"),
        dreamvm_test_fixtures::fixture_bytes("deep_SUITE"),
    )
    .expect("write prebuilt deep_SUITE.beam");
    // `ct:get_config(deep_key)` requires the config file; tc_config asserts it.
    let cfg_path = suite_dir.path().join("deep_SUITE.cfg");
    std::fs::write(&cfg_path, dreamvm_test_fixtures::deep_suite_cfg_bytes())
        .expect("write deep_SUITE.cfg");

    let node = format!(
        "ctdeep{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("deep_SUITE")
        .arg("-config")
        .arg(&cfg_path)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        "DREAM ct_run DT-CT-2 deep_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    assert!(
        combined.contains("5 ok, 2 failed, 1 skipped of 8 test cases"),
        "ct_run summary must match the captured C BEAM oracle {{5,2,{{1,0}}}}\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    // Per-case results must match OTP: the crash and ct:fail cases failed, the
    // {skip,_} return skipped, and the group + comment + config cases passed.
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    for needle in [
        "deep_SUITE:tc_crash",
        "deep_SUITE:tc_ctfail",
        "deep_SUITE:tc_skip_return",
        "deep_SUITE:grp_a",
        "deep_SUITE:grp_b",
    ] {
        assert!(
            suite_log_text.contains(needle),
            "suite.log must record {needle}. suite.log:\n{suite_log_text}"
        );
    }
    assert!(
        suite_log_text.contains("skipped: \"deliberately skipped\""),
        "suite.log must record the {{skip,_}} return reason. suite.log:\n{suite_log_text}"
    );
    assert!(
        suite_log_text.contains("test_case_failed"),
        "suite.log must record the ct:fail reason. suite.log:\n{suite_log_text}"
    );
}

/// DT-CT: discovery suite -- the broadest single-suite CT acceptance test.
/// Covers: all/0 + suite/0 + groups/0; init/end_per_{suite,group,testcase};
/// a require'd config (ct:get_config); ct:pal + ct:log output routing;
/// ct:comment; ct:fail (counted Failed); erlang:error crash (counted Failed);
/// explicit {skip,_} return (counted UserSkip); a two-case group via groups/0;
/// per-testcase timetrap override + the over-budget case (B-CT-TSSPIN guard).
///
/// The captured C BEAM oracle (OTP 29.0.5, `ct:run_test/1` on the same
/// `discovery_SUITE.beam`) is `{5, 3, {1, 0}}` -- 5 ok, 3 failed, 1 user-skip,
/// 0 auto-skip of 9 test cases -> `EXIT_STATUS_TEST_CASE_FAILED` (1). DREAM
/// must match the summary tally, the exit code, and the per-case names in the
/// suite.log.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_discovery_suite_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping DT-CT discovery acceptance: mise OTP 29.0.5 not installed");
        return;
    };

    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join("discovery_SUITE.beam"),
        dreamvm_test_fixtures::fixture_bytes("discovery_SUITE"),
    )
    .expect("write prebuilt discovery_SUITE.beam");
    // The require in suite/0 makes ct:get_config(discovery_key) return
    // discovery_val; tc_config_require asserts this.
    let cfg_path = suite_dir.path().join("discovery_SUITE.cfg");
    std::fs::write(
        &cfg_path,
        dreamvm_test_fixtures::discovery_suite_cfg_bytes(),
    )
    .expect("write discovery_SUITE.cfg");

    let node = format!(
        "ctdisc{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg("discovery_SUITE")
        .arg("-config")
        .arg(&cfg_path)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    // Allow 300 s: the timetrap case adds ~2 s; leave headroom for slow CI.
    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(300),
        "DREAM ct_run DT-CT discovery_SUITE",
    );
    let combined = format!("{}{}", out.stdout, out.stderr);

    // --- oracle: exit 1 (test_case_failed) ---
    assert_eq!(
        out.status.code(),
        Some(1),
        "ct_run must use EXIT_STATUS_TEST_CASE_FAILED for failed cases\n\
         stdout:\n{}\nstderr:\n{}",
        out.stdout,
        out.stderr
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    // oracle {5,3,{1,0}}: 5 ok, 3 failed, 1 user-skip of 9 test cases.
    assert!(
        combined.contains("5 ok, 3 failed, 1 skipped of 9 test cases"),
        "ct_run summary must match the captured C BEAM oracle {{5,3,{{1,0}}}}\n{combined}"
    );
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );

    // --- per-case names must appear in the suite.log ---
    let suite_log = find_file_named(log_dir.path(), "suite.log")
        .expect("CT logdir must contain a per-suite suite.log");
    let suite_log_text = std::fs::read_to_string(&suite_log)
        .unwrap_or_else(|e| panic!("read {}: {e}", suite_log.display()));
    for needle in [
        "discovery_SUITE:tc_pass",
        "discovery_SUITE:tc_comment",
        "discovery_SUITE:tc_ctfail",
        "discovery_SUITE:tc_crash",
        "discovery_SUITE:tc_skip_return",
        "discovery_SUITE:tc_config_require",
        "discovery_SUITE:grp_simple",
        "discovery_SUITE:grp_nested",
        "discovery_SUITE:tc_timetrap_exceeds",
    ] {
        assert!(
            suite_log_text.contains(needle),
            "suite.log must record {needle}. suite.log:\n{suite_log_text}"
        );
    }
    assert!(
        suite_log_text.contains("skipped: \"deliberately skipped\""),
        "suite.log must record the {{skip,_}} return reason. suite.log:\n{suite_log_text}"
    );
    assert!(
        suite_log_text.contains("test_case_failed"),
        "suite.log must record the ct:fail reason. suite.log:\n{suite_log_text}"
    );
}

/// Shared driver for the ct/eunit framework-feature suites: write the prebuilt
/// suite `.beam` (plus any extra fixtures) into a tempdir, run `dreamvm ct_run`,
/// and return the combined stdout+stderr plus the exit code. Keeps the three
/// framework-feature suite tests below to their distinctive assertions.
#[cfg(unix)]
fn run_ct_suite(
    otp_root: &std::path::Path,
    suite: &str,
    extra_fixtures: &[(&str, &[u8])],
    node_prefix: &str,
) -> (Option<i32>, String) {
    let suite_dir = tempfile::TempDir::new().expect("create CT suite tempdir");
    let log_dir = tempfile::TempDir::new().expect("create CT log tempdir");
    std::fs::write(
        suite_dir.path().join(format!("{suite}.beam")),
        dreamvm_test_fixtures::fixture_bytes(suite),
    )
    .unwrap_or_else(|e| panic!("write {suite}.beam: {e}"));
    for (name, bytes) in extra_fixtures {
        std::fs::write(suite_dir.path().join(format!("{name}.beam")), bytes)
            .unwrap_or_else(|e| panic!("write {name}.beam: {e}"));
    }

    let node = format!(
        "{node_prefix}{}{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(&bin);
    command
        .arg("ct_run")
        .arg("-sname")
        .arg(&node)
        .arg("-no_auto_compile")
        .arg("-dir")
        .arg(suite_dir.path())
        .arg("-suite")
        .arg(suite)
        .arg("-logdir")
        .arg(log_dir.path())
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "warn")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERLC_EMULATOR");

    let out = command_output_with_timeout_drained(
        command,
        std::time::Duration::from_secs(240),
        node_prefix,
    );
    let combined = format!("{}{}", out.stdout, out.stderr);
    assert!(
        !combined.contains("exceeded slot budget"),
        "ct_run must not regress to the boot-driver budget spin\n{combined}"
    );
    assert!(
        combined.contains("TEST COMPLETE"),
        "ct_run must reach the final Common Test summary\n{combined}"
    );
    (out.status.code(), combined)
}

/// ct/eunit framework sweep -- CT hooks (`ct_hooks`): `hooks_SUITE` declares a
/// `{ct_hooks, [ct_hooks_cth]}` in `suite/0`. The CTH records its callback
/// sequence (init -> pre/post_init_per_suite -> per-testcase pre/post around a
/// flat case and a grouped case -> on_tc_fail for the crashing case ->
/// pre/post_end_per_suite -> terminate). The OTP 29.0.5 oracle is the 23-step
/// callback order printed to stdout (`CTH <callback> <arg>`) and the result
/// `{2, 1, {0, 0}}` -- 2 ok, 1 failed of 3 cases -> exit 1.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_hooks_suite_callback_sequence_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping ct hooks acceptance: mise OTP 29.0.5 not installed");
        return;
    };
    let cth = dreamvm_test_fixtures::fixture_bytes("ct_hooks_cth");
    let (code, combined) = run_ct_suite(
        &otp_root,
        "hooks_SUITE",
        &[("ct_hooks_cth", cth)],
        "cthooks",
    );

    assert_eq!(
        code,
        Some(1),
        "ct_run hooks suite must exit 1 (one failed case)\n{combined}"
    );
    assert!(
        combined.contains("2 ok, 1 failed of 3 test cases"),
        "ct_run hooks summary must match the C BEAM oracle {{2,1,{{0,0}}}}\n{combined}"
    );

    // The CTH callback sequence must match OTP exactly, in order. We assert the
    // ordered subsequence rather than the raw text so interleaved CT log lines
    // do not make the test brittle.
    let expected_sequence = [
        "CTH init ct_hooks_cth",
        "CTH pre_init_per_suite hooks_SUITE",
        "CTH post_init_per_suite hooks_SUITE",
        "CTH pre_init_per_testcase tc_one",
        "CTH post_init_per_testcase tc_one",
        "CTH pre_end_per_testcase tc_one",
        "CTH post_end_per_testcase tc_one",
        "CTH pre_init_per_group g1",
        "CTH post_init_per_group g1",
        "CTH pre_init_per_testcase tc_two",
        "CTH post_init_per_testcase tc_two",
        "CTH pre_end_per_testcase tc_two",
        "CTH post_end_per_testcase tc_two",
        "CTH pre_end_per_group g1",
        "CTH post_end_per_group g1",
        "CTH pre_init_per_testcase tc_fail",
        "CTH post_init_per_testcase tc_fail",
        "CTH pre_end_per_testcase tc_fail",
        "CTH post_end_per_testcase tc_fail",
        "CTH on_tc_fail tc_fail",
        "CTH pre_end_per_suite hooks_SUITE",
        "CTH post_end_per_suite hooks_SUITE",
        "CTH terminate",
    ];
    let mut search_from = 0usize;
    for step in expected_sequence {
        match combined[search_from..].find(step) {
            Some(rel) => search_from += rel + step.len(),
            None => panic!(
                "CT hook callback sequence diverges from OTP: expected {step:?} \
                 after position {search_from}.\nFull output:\n{combined}"
            ),
        }
    }
}

/// ct/eunit framework sweep -- nested groups, a `[parallel]` inner group, and
/// `{save_config, _}`/`saved_config` Config threading. `groups_SUITE` nests an
/// `inner` `[parallel]` group inside `outer`, and a `sv` case saves a token
/// that a following `consume` case reads back from `saved_config`. The OTP
/// 29.0.5 oracle is `{7, 0, {0, 0}}` -- all 7 cases pass -> exit 0.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_groups_suite_nested_parallel_save_config_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping ct groups acceptance: mise OTP 29.0.5 not installed");
        return;
    };
    let (code, combined) = run_ct_suite(&otp_root, "groups_SUITE", &[], "ctgroups");

    assert_eq!(
        code,
        Some(0),
        "ct_run groups suite must exit 0 (all cases pass)\n{combined}"
    );
    assert!(
        combined.contains("7 ok, 0 failed of 7 test cases"),
        "ct_run groups summary must match the C BEAM oracle {{7,0,{{0,0}}}}\n{combined}"
    );
}

/// ct/eunit framework sweep -- the UserSkip-vs-AutoSkip split in the
/// `{Ok, Failed, {UserSkip, AutoSkip}}` result tuple, and its effect on the
/// `ct_run` exit code. `skip_split_SUITE` runs a passing case, a group whose
/// `init_per_group` crashes (every case in it auto-skips), and a group whose
/// `init_per_group` returns `{skip, _}` (every case user-skips). The OTP
/// 29.0.5 oracle is `{1, 0, {1, 1}}` -- 1 ok, 1 user-skip, 1 auto-skip; the
/// summary line collapses both skip kinds into "2 skipped".
///
/// Exit code: OTP's own `ct_run:analyze_test_result/2`
/// (`lib/common_test/src/ct_run.erl:177-193`) maps `{_,0,{_,AutoSkip}}` with
/// `AutoSkip > 0` and no `-exit_status ignore_config` flag to
/// `?EXIT_STATUS_TEST_CASE_FAILED` (1) -- an auto-skip is treated as a failure
/// for the exit contract unless explicitly told to ignore it. DREAM forwards to
/// OTP's `ct_run.beam`, so it must reproduce that exit-code derivation: a
/// nonzero auto-skip with no override yields exit 1 even though zero cases
/// "failed". (The race-prone manual `ct_run` binary halts before the async run
/// completes, so it is NOT a valid oracle here; `analyze_test_result/2` is.)
///
/// The CLI summary does not surface the `{UserSkip, AutoSkip}` split itself; the
/// in-process `eunit_framework_probe`/`ct_util_probe` siblings cover the exact
/// tuple shapes.
#[cfg(unix)]
#[test]
#[ignore = "spawns CT daemons; flakes under parallel cargo test --workspace load -- run via just acceptance"]
fn ct_run_skip_split_suite_auto_vs_user_skip_matches_c_beam_oracle() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping ct skip-split acceptance: mise OTP 29.0.5 not installed");
        return;
    };
    let (code, combined) = run_ct_suite(&otp_root, "skip_split_SUITE", &[], "ctskip");

    // AutoSkipped > 0 with no `-exit_status ignore_config` -> exit 1 per OTP's
    // analyze_test_result/2.
    assert_eq!(
        code,
        Some(1),
        "ct_run skip-split suite must exit 1 (nonzero auto-skip, no exit_status \
         override) per OTP analyze_test_result/2\n{combined}"
    );
    assert!(
        combined.contains("1 ok, 0 failed, 2 skipped of 3 test cases"),
        "ct_run skip-split summary must match the C BEAM oracle {{1,0,{{1,1}}}} \
         (1 user-skip + 1 auto-skip collapse to \"2 skipped\")\n{combined}"
    );
}

/// CB-4c: with DREAM's `elixir`, `iex`, and `mix` symlinks first on PATH, the
/// launchers still find the real Elixir install behind those compat entries.
#[cfg(unix)]
#[test]
fn compat_path_elixir_basenames_skip_self_symlinks_for_root_discovery() {
    let Some(_elixir_root) = mise_elixir_root_dir() else {
        eprintln!("skipping CB-4c Elixir PATH smoke: mise Elixir not installed");
        return;
    };

    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    let mut elixir = dream_path_command("elixir", &path);
    elixir.args(["-e", ":erlang.halt(0)"]);
    let elixir = command_output_with_timeout(
        elixir,
        std::time::Duration::from_secs(45),
        "DREAM elixir -e through compat PATH",
    );
    assert!(
        elixir.status.success(),
        "elixir through compat PATH must halt cleanly\nstdout:\n{}\nstderr:\n{}",
        elixir.stdout,
        elixir.stderr
    );
    assert!(
        !elixir.stderr.contains("no Elixir installation found"),
        "Elixir discovery must skip DREAM's PATH symlink and find the real install"
    );

    // `iex`/`mix -noshell` boot the full OTP stack, then idle until signalled.
    // Under full-workspace parallel load the SIGTERM handler can still be
    // installing past a fixed pre-SIGTERM window, so reuse the proven
    // retry-on-boot-race + scaled-wait helper. A signal-kill is the boot race
    // (retried); a non-zero exit is a real wiring failure (asserted on, never
    // masked). The property under test -- compat-PATH discovery skipping the
    // self-symlink -- is proven by the `elixir -e` check above.
    for name in ["iex", "mix"] {
        let (status, _stdout, _stderr) = boot_then_sigterm(name, || {
            let mut command = dream_path_command(name, &path);
            command.arg("-noshell");
            command
        });
        assert!(
            status.success(),
            "{name} -noshell through compat PATH must exit 0 on SIGTERM, got {status:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// `daemon --check` with [security] cookie_mode (#69)
//
// These are --check (dry-run, no socket bound) tests: they resolve config and
// exit 0 without needing a cookie file. The cookie-mode is wired only at the
// distributed-node startup path (past the --check gate), so these tests prove
// config resolution + parse-error surfacing only.
// ---------------------------------------------------------------------------

#[test]
fn daemon_check_accepts_security_cookie_mode_auto_mint() {
    let toml = dream_toml_file("[security]\ncookie_mode = \"auto_mint\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_security_cookie_mode_warn_if_missing() {
    let toml = dream_toml_file("[security]\ncookie_mode = \"warn_if_missing\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_security_cookie_mode_fail_if_missing() {
    let toml = dream_toml_file("[security]\ncookie_mode = \"fail_if_missing\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_rejects_unknown_cookie_mode() {
    // An unrecognised cookie_mode is a loud parse-time error (exit 2 / usage).
    let toml = dream_toml_file("[security]\ncookie_mode = \"launch_missiles\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cookie_mode"));
}

// ---------------------------------------------------------------------------
// Release-directory auto-discovery (`--release-root` / `DREAM_RELEASE_ROOT`)
//
// These tests verify that `dreamvm daemon` discovers `sys.config` + `vm.args`
// from a standard OTP release layout (mix release / rebar3 release) when
// `--release-root` is given or when `DREAM_RELEASE_ROOT` is set.
//
// OTP reference:
// - `erts/etc/common/erlexec.c::get_start_erl_data` -- reads
//   `$RELDIR/start_erl.data` to find the active release version, then sets
//   the boot script and sys.config paths to `$RELDIR/<vsn>/start` and
//   `$RELDIR/<vsn>/sys` respectively.
// - `lib/sasl/src/release_handler.erl` -- creates/manages `releases/RELEASES`.
// ---------------------------------------------------------------------------

/// Build a minimal OTP-shaped release tree under `base`:
///
/// ```text
/// <base>/
///   lib/
///   releases/
///     start_erl.data    -> "<erts_vsn> <release_vsn>"
///     <release_vsn>/
///       sys.config
///       vm.args
/// ```
fn make_release_tree(
    base: &std::path::Path,
    erts_vsn: &str,
    release_vsn: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let releases = base.join("releases");
    let vsn_dir = releases.join(release_vsn);
    std::fs::create_dir_all(&vsn_dir).unwrap();
    std::fs::create_dir_all(base.join("lib")).unwrap();
    std::fs::write(
        releases.join("start_erl.data"),
        format!("{erts_vsn} {release_vsn}\n"),
    )
    .unwrap();
    let sys_config = vsn_dir.join("sys.config");
    let vm_args = vsn_dir.join("vm.args");
    std::fs::write(&sys_config, b"[{myapp, [{port, 9090}]}].").unwrap();
    std::fs::write(&vm_args, b"-name release_node@127.0.0.1\n").unwrap();
    (sys_config, vm_args)
}

/// `--release-root` explicit flag: daemon discovers the release layout and
/// reports the release root + version in its startup output.
#[test]
fn daemon_check_release_root_flag_discovers_layout() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        // The daemon announces the release root and version at startup.
        .stdout(predicate::str::contains("release layout"))
        .stdout(predicate::str::contains("1.0.0"));
}

/// `--release-root` with a valid layout: the discovered `vm.args` is used
/// to set the node name, proving the vm.args content is picked up.
///
/// The `vm.args` file in the release tree contains:
///   `-name release_node@127.0.0.1`
/// which should appear in the banner as the node identity.
#[test]
fn daemon_check_release_root_uses_discovered_vm_args_for_node_name() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        // The vm.args sets the node name; it must appear in the banner.
        .stdout(predicate::str::contains("release_node@127.0.0.1"));
}

/// Explicit `--name` still wins over the node name from the release vm.args
/// (CLI rung beats the vm.args projection, with or without release layout).
#[test]
fn daemon_check_explicit_name_wins_over_release_vm_args() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");
    // vm.args sets `-name release_node@127.0.0.1`, but --name wins.

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
            "--name",
            "explicit_winner@127.0.0.1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("explicit_winner@127.0.0.1"))
        .stdout(predicate::str::contains("release_node@127.0.0.1").not());
}

/// Explicit `--sys-config` overrides the release-discovered sys.config
/// (discovery is skipped entirely when --sys-config is given).
#[test]
fn daemon_check_explicit_sys_config_beats_release_default() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    // Write a separate sys.config; the operator explicitly supplies it.
    let explicit_cfg =
        support::tempfile("release-test", ".config", b"[{otherapp, [{key, value}]}].");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
            "--sys-config",
            explicit_cfg.to_str().unwrap(),
        ])
        .assert()
        // With an explicit --sys-config the release default is skipped; the
        // daemon must start cleanly (the explicit config is valid).
        .success();
}

/// Missing `releases/start_erl.data` -> graceful fall-through (no crash).
/// The daemon starts in config-only mode without error.
#[test]
fn daemon_check_release_root_missing_start_erl_data_falls_through() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    // Create the releases/ dir but NOT start_erl.data.
    std::fs::create_dir_all(tmp.path().join("releases")).unwrap();
    std::fs::create_dir_all(tmp.path().join("lib")).unwrap();

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        // No crash; banner still prints; the missing layout is just a warning.
        .success()
        .stdout(predicate::str::contains("config OK"));
}

/// `DREAM_RELEASE_ROOT` env var: daemon discovers the release layout.
#[test]
fn daemon_check_dream_release_root_env_var_discovers_layout() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "2.0.0");

    dreamvm_cli()
        .args(["daemon", "--check"])
        .env("DREAM_RELEASE_ROOT", tmp.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("release layout"))
        .stdout(predicate::str::contains("2.0.0"));
}

/// `--release-root` takes precedence over `DREAM_RELEASE_ROOT` when both
/// are present (autodetect is not reached when the explicit flag is set).
///
/// We verify this by setting DREAM_RELEASE_ROOT to a non-existent path
/// and `--release-root` to a valid release tree; the daemon must succeed,
/// not fail on the bad env var.
#[test]
fn daemon_check_release_root_flag_beats_env_var() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "3.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        // Set DREAM_RELEASE_ROOT to something that does NOT exist -- if it
        // were consulted first, discovery would fail or fall through.
        .env("DREAM_RELEASE_ROOT", "/nonexistent/release/root")
        .assert()
        .success()
        .stdout(predicate::str::contains("3.0.0"));
}

// ---------------------------------------------------------------------------
// sync_nodes boot-path wiring (#co-3)
// ---------------------------------------------------------------------------
//
// OTP reference: `lib/kernel/src/kernel_config.erl::sync_nodes/0` and
// `wait_nodes/2` (OTP 27, lines 96-158).
//
// These tests exercise the distributed daemon path (requires `--name` +
// EPMD). The node name includes the test process ID to avoid EPMD
// collisions across parallel test runs.

/// A daemon configured with `sync_nodes_optional = [opt@nohost]` and a
/// short timeout starts cleanly even though `opt@nohost` does not exist.
///
/// Optional-node failures are tolerated by OTP
/// (`kernel_config.erl::rec_nodes/2`, timeout arm when `Mandatory =:= []`
/// returns `ok`). DREAM must mirror this: the daemon enters the serve loop,
/// prints the "optional peers not connected" notice, then responds to SIGTERM.
///
/// The test spawns a real daemon, waits up to 8 s for it to boot past the
/// sync_nodes phase (timeout is 400 ms, plus startup overhead), then signals
/// it. A non-zero exit or absence of the optional-notice line is a failure.
#[cfg(unix)]
#[test]
fn daemon_sync_nodes_optional_unreachable_boots_cleanly() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Write a sys.config with sync_nodes_optional = ['opt@nohost'] and a
    // 400 ms timeout so the test completes quickly.
    let sys_cfg = support::tempfile(
        "cli-sync-opt",
        ".config",
        b"[{kernel, [{sync_nodes_optional, ['opt@nohost']}, {sync_nodes_timeout, 400}]}].",
    );

    let node_name = format!("dream_syncopt{}@127.0.0.1", std::process::id());
    let probe = format!("127.0.0.1:{}", dreamvm_test_toolchain::free_port());
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--name",
            &node_name,
            "--cookie",
            "testcookie",
            "--healthz-addr",
            &probe,
            "--sys-config",
            sys_cfg.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Wait up to 8 s for the daemon to boot past the sync_nodes phase and
    // enter the serve loop. The optional timeout is 400 ms; the rest is
    // EPMD registration + distribution listener startup.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut ready = false;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            // The daemon exited early -- collect output for diagnostics.
            let mut stdout = String::new();
            let mut stderr = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut stdout)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "daemon exited before SIGTERM (optional sync_nodes must not abort boot). \
                 status={status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        if let Ok(mut stream) =
            TcpStream::connect_timeout(&probe.parse().unwrap(), Duration::from_millis(100))
        {
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            if stream
                .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .is_ok()
            {
                let mut response = String::new();
                if stream.read_to_string(&mut response).is_ok()
                    && response.starts_with("HTTP/1.1 200")
                {
                    ready = true;
                    break;
                }
            }
        }
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    // Signal the daemon to shut down cleanly.
    let pid = child.id().to_string();
    let _ = Command::new("kill").args(["-TERM", &pid]).status();

    let status = {
        // Give it a generous window to handle SIGTERM: the serve loop must
        // observe the signal and call `stop_listening` + `shutdown complete`.
        // Under CI the scheduler loop may need a few seconds to drain.
        let deadline2 = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(s) = child.try_wait().expect("try_wait") {
                break s;
            }
            if Instant::now() > deadline2 {
                let _ = child.kill();
                break child.wait().expect("wait");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    // Accept both a clean exit (0) and a signal-killed exit. The key assertion
    // is that the daemon reached readiness after the optional finite wait.
    // Whether SIGTERM is handled before the test deadline is a timing concern
    // separate from sync_nodes correctness; we only hard-fail if the daemon
    // exited non-zero on its own (not due to our SIGKILL fallback).
    let self_exit_nonzero = status.code().map(|c| c != 0).unwrap_or(false); // signal-killed: code() returns None
    assert!(
        !self_exit_nonzero,
        "daemon with optional-only sync_nodes must not self-exit non-zero; \
         optional failures must be tolerated. got {status:?}.\nstdout:\n{stdout}"
    );
    assert!(
        ready,
        "daemon never published readiness after optional timeout: {stdout}"
    );
}

/// A daemon configured with `sync_nodes_mandatory = [mand@nohost]` and a
/// short timeout exits non-zero when the mandatory peer is unreachable.
///
/// OTP reference: `kernel_config.erl::rec_nodes/2`, timeout arm when
/// `Mandatory =/= []` returns `{error, {mandatory_nodes_down, Mandatory}}`,
/// which the kernel application controller propagates as a boot failure.
///
/// The structured child cause is covered by the kernel child differential.
#[cfg(unix)]
#[test]
fn daemon_sync_nodes_mandatory_timeout_aborts_boot() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Write a sys.config with sync_nodes_mandatory = ['mand@nohost'] and a
    // 300 ms timeout so the test completes quickly.
    let sys_cfg = support::tempfile(
        "cli-sync-mand",
        ".config",
        b"[{kernel, [{sync_nodes_mandatory, ['mand@nohost']}, {sync_nodes_timeout, 300}]}].",
    );

    let node_name = format!("dream_syncmand{}@127.0.0.1", std::process::id());
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--name",
            &node_name,
            "--cookie",
            "testcookie",
            "--sys-config",
            sys_cfg.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Wait for the daemon to exit (mandatory timeout is 300 ms; add 8 s for
    // startup overhead and EPMD registration).
    let deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not exit within 12 s after mandatory sync_nodes timeout");
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "daemon must exit non-zero when mandatory sync_nodes peers are missing, \
         got {status:?}.\nstderr:\n{stderr}"
    );
    // The separate original-kernel child differential checks the structured
    // mandatory_nodes_down reason independently of boot diagnostic rendering.
}

// ---------------------------------------------------------------------------
// erl-compat invocation modes: -noshell, -s, -run, -eval (compat-binary tree)
//
// OTP semantics (verified against OTP 29, citing init.erl run_args_to_mfa):
//
// - `-noshell`: suppress the interactive shell. Node still runs.
// - `-s M F A...`: apply M:F([[A1atoms,...]]) during boot (bs2as converter).
//   `-s M F` = M:F([]) (empty atom-list arg); `-s M` = M:start([]).
// - `-run M F A...`: apply M:F(["A1","A2",...]) during boot (bs2ss converter).
//   `-run M F` = M:F() (no args); `-run M` = M:start() (no args).
// - `-eval Expr`: evaluate the Erlang expression string during boot, after the
//   system is up. Dispatched as Apply(erl_eval, eval_str, [ExprBin]); requires
//   erl_eval on the code path (stdlib). Does NOT halt automatically; the expr
//   must call halt() or the node stays up.
//
// The hang regression: `-noshell -eval '..., halt().'` previously warned
// and skipped the -eval, so halt() never ran and the daemon idled until
// SIGTERM. These tests pin the contract: the process must EXIT within a
// bounded timeout.
//
// The tests use `-s init stop` / `-run init stop` since those don't require
// stdlib on the path (init is a preloaded DREAM module). The `-eval` test
// requires mise OTP 29.0.5 for erl_eval on the auto-load path.
// ---------------------------------------------------------------------------

/// `-noshell -s init stop` must exit 0 within a bounded timeout (no hang).
///
/// OTP-confirmed: `erl -noshell -s init stop` exits 0.
/// DREAM: same expected behaviour. The hang was because -s was warned-and-
/// skipped; this test detects regression to that state.
///
/// Does not require OTP stdlib: `init:stop/1` is intercepted in DREAM's
/// interpreter as a preloaded-module BIF.
#[cfg(unix)]
#[test]
fn erl_noshell_s_init_stop_exits_0() {
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    // Pin DREAM_OTP_ROOT to the disk OTP: this test asserts -s DISPATCH
    // behavior, not embedded-OTP boot speed. The embedded default boots in
    // ~12s (a separately-tracked startup-perf bug), which would trip the 10s
    // dispatch deadline below. The disk path boots in ~1s.
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping erl_noshell_s_init_stop_exits_0: mise OTP 29.0.5 not installed");
        return;
    };

    let tmp = TempDir::new().expect("create tempdir");
    let erl_path = tmp.path().join("erl");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    symlink(&bin, &erl_path).expect("create erl symlink");

    // File-backed capture cannot block boot when its output exceeds a pipe.
    use std::io::{Read, Seek};
    let mut stdout = tempfile::tempfile().expect("stdout capture");
    let mut stderr = tempfile::tempfile().expect("stderr capture");
    let mut child = Command::new(&erl_path)
        .args(["-noshell", "-s", "init", "stop"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::from(
            stdout.try_clone().expect("clone stdout capture"),
        ))
        .stderr(Stdio::from(
            stderr.try_clone().expect("clone stderr capture"),
        ))
        .spawn()
        .expect("spawn erl -noshell -s init stop");

    // Must exit on its own within 10s. A hang means -s was not dispatched.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Kill if still running (avoid leaving the child dangling).
    let _ = child.kill();
    let _ = child.wait();
    stdout.rewind().expect("rewind stdout");
    stderr.rewind().expect("rewind stderr");
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    stdout.read_to_end(&mut stdout_bytes).expect("read stdout");
    stderr.read_to_end(&mut stderr_bytes).expect("read stderr");
    let captured = format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );

    let status = status.unwrap_or_else(|| {
        panic!("erl_noshell_s_init_stop_exits_0 did not exit within 10s\n{captured}")
    });
    assert!(
        status.success(),
        "`erl -noshell -s init stop` must exit 0, got {status:?}\n{captured}"
    );
}

/// `dreamvm erl -- -noshell -run init stop` must exit 0 within a bounded timeout.
///
/// OTP-confirmed: `erl -noshell -run init stop` exits 0.
/// `-run` uses bs2ss (string args) and calls M:F() for the M-F case.
#[cfg(unix)]
#[test]
fn dream_erl_noshell_run_init_stop_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Pin DREAM_OTP_ROOT to the disk OTP (see erl_noshell_s_init_stop_exits_0):
    // tests -run dispatch, not embedded boot speed (~12s, tracked separately).
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skipping dream_erl_noshell_run_init_stop_exits_0: mise OTP 29.0.5 not installed"
        );
        return;
    };

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    // File-backed capture cannot block boot when its output exceeds a pipe.
    use std::io::{Read, Seek};
    let mut stdout = tempfile::tempfile().expect("stdout capture");
    let mut stderr = tempfile::tempfile().expect("stderr capture");
    let mut child = Command::new(&bin)
        .args(["erl", "--", "-noshell", "-run", "init", "stop"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::from(
            stdout.try_clone().expect("clone stdout capture"),
        ))
        .stderr(Stdio::from(
            stderr.try_clone().expect("clone stderr capture"),
        ))
        .spawn()
        .expect("spawn dreamvm erl -noshell -run init stop");

    // Must exit on its own within 10s.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();
    stdout.rewind().expect("rewind stdout");
    stderr.rewind().expect("rewind stderr");
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    stdout.read_to_end(&mut stdout_bytes).expect("read stdout");
    stderr.read_to_end(&mut stderr_bytes).expect("read stderr");
    let captured = format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );

    let status = status.unwrap_or_else(|| {
        panic!("dream_erl_noshell_run_init_stop_exits_0 did not exit within 10s\n{captured}")
    });
    assert!(
        status.success(),
        "`dreamvm erl -- -noshell -run init stop` must exit 0, got {status:?}\n{captured}"
    );
}

/// `init:stop/1` badarg from `-eval` must report `init:stop/1` as the top
/// stack frame.
///
/// OTP-confirmed: `catch init:stop(not_integer)` returns
/// `{'EXIT',{badarg,[{init,stop,1,[]} | _]}}`.
#[cfg(unix)]
#[test]
fn dream_erl_eval_init_stop_badarg_reports_init_frame() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_init_stop_badarg_reports_init_frame requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"io:format("~p~n", [catch init:stop(not_integer)]), halt(0)."#;
    let needle = "{'EXIT',{badarg,[{init,stop,1,[]}";

    let eval_args: Vec<std::ffi::OsString> = vec!["-noshell".into(), "-eval".into(), expr.into()];

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl init stop badarg eval",
    );
    assert!(
        c_erl.stdout.contains(needle),
        "C BEAM oracle did not expose the expected top frame. stdout:\n{}",
        c_erl.stdout
    );

    let mut dream_args: Vec<std::ffi::OsString> = vec!["erl".into(), "--".into()];
    dream_args.extend(eval_args);
    for ebin in collect_ebins_from_root(&otp_root) {
        dream_args.push("-pa".into());
        dream_args.push(ebin.as_os_str().to_owned());
    }

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.args(&dream_args).env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl init stop badarg eval",
    );

    assert_eq!(dream.status.code(), c_erl.status.code());
    assert!(
        dream.stdout.contains(needle),
        "expected DREAM stacktrace to expose init:stop/1 first. stdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        !dream.stdout.contains("{erl_eval,do_eval_str,1"),
        "synthetic init frame should cap the internal eval frame out of the \
         default-depth stacktrace. stdout:\n{}",
        dream.stdout
    );
}

/// `dreamvm erl -- -noshell -eval 'halt().'` must exit 0.
///
/// OTP-confirmed: `erl -noshell -eval 'halt().'` exits 0.
/// Requires mise OTP 29.0.5: erl_eval must be auto-loadable from stdlib.
/// The test skips when OTP is not installed.
#[cfg(unix)]
#[test]
fn dream_erl_noshell_eval_halt_exits_0() {
    // Require mise OTP install for erl_eval.
    let home = std::env::var_os("HOME").expect("HOME must be set");
    let otp_root = std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    if !otp_root.is_dir() {
        eprintln!(
            "skip: dream_erl_noshell_eval_halt_exits_0 requires mise-pinned OTP 29.0.5 \
             (run `mise install` to provision it)"
        );
        return;
    }

    // Collect stdlib ebin dirs so erl_eval can be auto-loaded.
    let ebins: Vec<std::path::PathBuf> = std::fs::read_dir(otp_root.join("lib"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Build the args: `dreamvm erl -- -noshell -eval 'halt().' -pa <each ebin>`
    let mut args: Vec<std::ffi::OsString> = vec![
        "erl".into(),
        "--".into(),
        "-noshell".into(),
        "-eval".into(),
        "halt().".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let mut child = Command::new(&bin)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -noshell -eval halt()");

    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -noshell -eval 'halt().'` did not exit within 30s \
         (hang detected -- -eval was likely warned-and-skipped)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -noshell -eval 'halt().'` must exit 0, got {status:?}"
    );
}

/// `-eval` must preserve Erlang string literals exactly as the user's argv
/// supplied them. The argv-to-vm.args bridge used to treat embedded double
/// quotes as vm.args quoting syntax and stripped them before `erl_eval` saw the
/// expression.
#[cfg(unix)]
#[test]
fn dream_erl_eval_preserves_string_literals() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_erl_eval_preserves_string_literals requires mise-pinned OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"io:format("ok~n"), halt()."#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl string-literal eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl string-literal eval",
    );

    assert_eq!(dream.status.code(), c_erl.status.code());
    assert_eq!(dream.stdout, c_erl.stdout);
    assert_eq!(dream.stderr, c_erl.stderr);
    assert_eq!(dream.stdout, "ok\n");
}

/// `-eval Expr` must accept an expression sequence with NO trailing period,
/// matching OTP. `erl -noshell -eval 'io:format("ok~n"), halt(0)'` (note: no
/// `.` after `halt(0)`) prints `ok` and exits 0 on C BEAM.
///
/// OTP's `init:start_it({eval,Bin})` scans the expression and appends a `dot`
/// token when the token stream does not already end in one (init.erl
/// `start_it/1`), so a complete-form terminator is optional. DREAM dispatched
/// `-eval` straight through `erl_eval:eval_str/1`, which requires the form to
/// already terminate in a dot and otherwise raises `*** Incomplete form
/// (missing .<cr>?)`. This pins the OTP-faithful optional-terminator contract.
#[cfg(unix)]
#[test]
fn dream_erl_eval_without_trailing_period_matches_c_beam() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_without_trailing_period_matches_c_beam requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // No `.` after `halt(0)`: a period-less expression sequence.
    let expr = r#"io:format("ok~n"), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl period-less eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl period-less eval",
    );

    assert_eq!(
        c_erl.stdout, "ok\n",
        "C BEAM oracle for the period-less expr should print `ok`"
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "period-less `-eval` must evaluate (no `*** Incomplete form`). \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// Boot-tail fidelity: a stacktrace captured by a `-noshell -eval` expression
/// bottoms out in OTP's preloaded `init` boot chain -- `{init,start_it,1,[]}`,
/// `{init,start_em,1,[]}`, `{init,do_boot,3,[]}` -- NOT in DREAM's internal
/// boot driver.
///
/// OTP's `init:start_it({eval,Bin})` scans/parses the expression and calls
/// `erl_eval:exprs/6` directly, so a trace bottoms out
/// `{erl_eval,exprs,6,_}` then the three `init` frames. DREAM walks the boot
/// script through `dreamvm_boot_driver` and evaluates the `-eval` string via
/// `erl_eval:do_eval_str/1`, so an untreated trace leaked
/// `{erl_eval,do_eval_str,1,_}`, `{dreamvm_boot_driver,handle_apply,3,_}`,
/// `{dreamvm_boot_driver,eval_script,1,_}` instead. The stacktrace-materialiser
/// drops the DREAM-only `do_eval_str` helper frame and substitutes the `init`
/// tail (`erts/preloaded/src/init.erl`), so the FULL caught trace -- captured
/// here by `catch erlang:error(boom)` and printed with `~p` -- must be
/// byte-identical to C BEAM's. Because DREAM runs OTP's own `erl_eval.beam`,
/// the user-level frames above the tail already match; this pins the boot tail.
#[cfg(unix)]
#[test]
fn dream_erl_eval_boot_tail_stacktrace_matches_c_beam() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_boot_tail_stacktrace_matches_c_beam requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // `catch erlang:error(boom)` yields `{'EXIT', {boom, Stacktrace}}`; print
    // the whole term so the boot tail (init chain, empty `Loc`) is in the diff.
    let expr = r#"X = (catch erlang:error(boom)), io:format("~p~n", [X]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl boot-tail eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl boot-tail eval",
    );

    assert!(
        c_erl.stdout.contains("{init,start_it,1,[]}"),
        "C BEAM oracle should show the init boot tail; got:\n{}",
        c_erl.stdout
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "`-eval` caught-stacktrace boot tail must match C BEAM (init chain, no \
         dreamvm_boot_driver / erl_eval:do_eval_str leak). DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `lists:foldl/3` (and any module fn whose name+arity collides with an ETS
/// BIF) evaluated via the shell / `-eval` path must NOT be mis-dispatched into
/// the ETS table. `erl_eval` lowers `lists:foldl(Fun, Acc, List)` to
/// `apply(lists, foldl, [Fun, Acc, List])`; the `apply/3` interceptor looked up
/// the ETS BIF table by `(function, arity)` WITHOUT first confirming the module
/// was `ets`, so `foldl/3` collided with `ets:foldl/3` (HO registry) and was
/// dispatched through the non-HO ETS table as `ets:new` -- a VM panic
/// (`shim_new_2` asserts 2 args, got 3). This pins the OTP result and, more
/// importantly, that the VM does not crash.
#[cfg(unix)]
#[test]
fn dream_erl_eval_lists_foldl_does_not_collide_with_ets_bif() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_lists_foldl_does_not_collide_with_ets_bif requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // foldl AND foldr both collide with the ETS HO BIFs of the same name/arity.
    let expr = r#"io:format("~p ~p~n", [lists:foldl(fun(X,A)->X+A end,0,lists:seq(1,10)), lists:foldr(fun(X,A)->[X|A] end,[],[1,2,3])]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl foldl/ets collision",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl foldl/ets collision",
    );

    assert_eq!(
        c_erl.stdout, "55 [1,2,3]\n",
        "C BEAM oracle for the foldl/foldr expr"
    );
    assert!(
        !dream.stderr.contains("PANIC"),
        "lists:foldl via apply/3 must not panic the VM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "lists:foldl/foldr via apply/3 must match C BEAM, not the ETS table. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// The `!` send operator must work in interpreted (`erl_eval` / shell / `-eval`)
/// code. `erl_eval` evaluates `A ! B` by applying `erlang:'!'/2`
/// (`erl_eval.erl::eval_op/7` -> `do_apply(erlang, '!', [A, B])`), so the
/// function form of the operator must be a registered BIF. DREAM only
/// registered `erlang:send/2` (used for `Instruction::Send` in compiled code),
/// so every interpreted `A ! B` raised `*** eval failed: undefined` -- breaking
/// shell / `-eval` message passing and any spawned `fun () -> Pid ! Msg end`
/// (the spawned fun crashed on `!`, so the message never arrived and the
/// receiver deadlocked).
#[cfg(unix)]
#[test]
fn dream_erl_eval_bang_operator_sends_and_receives() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_bang_operator_sends_and_receives requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // A spawned fun sends `pong` back via the `!` operator; the eval process
    // receives it. Exercises `!` both in the spawned interpreted fun and the
    // (implicit) self-targeted delivery, plus the interpreted `receive`.
    let expr = r#"Self = self(), spawn(fun() -> Self ! pong end), receive M -> io:format("~p~n", [M]) end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl bang-operator send/receive",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl bang-operator send/receive",
    );

    assert_eq!(
        c_erl.stdout, "pong\n",
        "C BEAM oracle: the spawned fun's `Self ! pong` must be received"
    );
    assert!(
        !dream.stderr.contains("eval failed: undefined"),
        "the `!` operator must be a registered BIF (erlang:'!'/2). \
         DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "interpreted `A ! B` must send + be received like C BEAM. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `spawn(M, F, A)` of a module that is NOT yet loaded (but present on the code
/// path) must autoload `M` and run the child -- matching OTP, where the child
/// runs `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`, and an unloaded
/// `M` triggers `error_handler:undefined_function/3` -> `code:ensure_loaded(M)`
/// before the call. DREAM resolves the spawn entry IP eagerly in
/// `drain_spawn_intents`, which only consulted already-loaded modules, so the
/// child was created then died `undef`. The bug bit the shell / `-eval` case
/// (the spawned module was never referenced, so never lazily loaded), but was
/// general (a compiled `spawn` of an unloaded module failed too).
#[cfg(unix)]
#[test]
fn dream_erl_eval_spawn3_autoloads_unloaded_module() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_spawn3_autoloads_unloaded_module requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    let real_erlc = otp_root.join("bin/erlc");
    if !real_erl.is_file() || !real_erlc.is_file() {
        eprintln!(
            "skip: pinned OTP erl/erlc missing under {}",
            otp_root.display()
        );
        return;
    }

    // A tiny module whose `relay/2` sends a message back. It is NEVER called
    // directly in the expression below -- only used as a `spawn/3` target -- so
    // it is not loaded until the spawn autoloads it.
    let scratch = tempfile::TempDir::new().unwrap();
    std::fs::write(
        scratch.path().join("relaymod.erl"),
        b"-module(relaymod).\n-export([relay/2]).\nrelay(P, M) -> P ! M.\n",
    )
    .unwrap();
    let compile = std::process::Command::new(&real_erlc)
        .arg("relaymod.erl")
        .current_dir(scratch.path())
        .output()
        .expect("compile relaymod.erl");
    assert!(
        compile.status.success() && scratch.path().join("relaymod.beam").is_file(),
        "failed to compile relaymod fixture: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let expr = r#"spawn(relaymod, relay, [self(), hi]), receive M -> io:format("~p~n", [M]) after 2000 -> io:format("timedout~n") end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> = vec![
        "-noshell".into(),
        "-pa".into(),
        scratch.path().as_os_str().to_owned(),
        "-eval".into(),
        expr.into(),
    ];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl spawn/3 autoload",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl spawn/3 autoload",
    );

    assert_eq!(
        c_erl.stdout, "hi\n",
        "C BEAM oracle: the autoloaded spawn child must relay `hi`"
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "spawn(M,F,A) of an unloaded module must autoload + run the child. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `monitor/3` with the OTP 24+ `{tag, T}` option must deliver the DOWN message
/// with `T` as its first element (`{T, Ref, process, Pid, Reason}`) instead of
/// the default `'DOWN'` atom. A bare `monitor/2` still uses `'DOWN'`. This pins
/// `element(1)` of the DOWN (the ref/pid identity terms differ across VMs, so the
/// tag element is the stable contract).
#[cfg(unix)]
#[test]
fn dream_monitor_custom_tag_drives_down_first_element() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_monitor_custom_tag_drives_down_first_element requires mise OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // Three cases on one line: custom atom tag, custom tuple tag, and the
    // default (no tag) -> 'DOWN'. Print the first element of each DOWN.
    let expr = r#"F = fun(Opts) -> P = spawn(fun() -> ok end), _ = monitor(process, P, Opts), receive M -> element(1, M) after 1000 -> timeout end end, G = fun() -> P = spawn(fun() -> ok end), _ = monitor(process, P), receive M -> element(1, M) after 1000 -> timeout end end, io:format("~p ~p ~p~n", [F([{tag, my_tag}]), F([{tag, {c, 1}}]), G()]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM monitor custom tag",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM monitor custom tag",
    );

    assert_eq!(
        c_erl.stdout, "my_tag {c,1} 'DOWN'\n",
        "C BEAM oracle: custom tags drive the DOWN first element; bare monitor uses 'DOWN'"
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "monitor/3 {{tag, T}} must drive the DOWN first element. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// An ETS table's heir `Data` (`ets:new(_, [{heir, Pid, Data}])`) is retained
/// in the table config and read into the `{'ETS-TRANSFER', Tid, From, Data}`
/// message on owner exit. It must be retained as an owned graph, not stored via a
/// borrow of the caller's resident storage: collection or owner exit must not
/// invalidate the retained data. This drives the full path: an owner spawns, sets a fresh-list
/// heir Data, GCs (reclaiming the un-detached cells), then exits; the heir must
/// receive the Data intact.
#[cfg(unix)]
#[test]
fn dream_ets_heir_data_survives_owner_gc_and_exit() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_ets_heir_data_survives_owner_gc_and_exit requires mise OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"Parent = self(), Owner = spawn(fun () -> _T = ets:new(t, [public, {heir, Parent, lists:seq(1, 500)}]), erlang:garbage_collect(), Parent ! ready, receive die -> ok end end), receive ready -> ok end, Owner ! die, receive {'ETS-TRANSFER', _Tid, Owner, Data} -> io:format("~p~n", [lists:sum(Data)]) after 3000 -> io:format("timeout~n") end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM ets heir transfer",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM ets heir transfer",
    );

    assert_eq!(
        c_erl.stdout, "125250\n",
        "C BEAM oracle: heir receives the intact 1..500 list (sum 125250)"
    );
    assert!(
        dream.status.success(),
        "ETS heir transfer after owner GC+exit must not crash (owned graph capture). \
         DREAM exit {:?} stderr:\n{}",
        dream.status.code(),
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "the heir Data must survive the owner's GC + exit intact. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `ets:update_element` (and `update_counter`/`select_replace`) must store the
/// new value into the table-owned graph. The retained row must remain valid
/// after collection of the updating process, without borrowing its resident
/// storage. This pins the scenario: update a row to a freshly-built list, force
/// the caller's GC, churn the heap to reuse the freed cells, then read it back.
#[cfg(unix)]
#[test]
fn dream_ets_update_element_survives_caller_gc() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_ets_update_element_survives_caller_gc requires mise OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // Insert a row, update_element its 2nd field to a fresh 1..500 list, GC the
    // caller (reclaiming the young arena the new list was built in), churn the
    // heap to overwrite any freed cells, then sum the stored list back. A
    // shared (un-detached) store dangles after the GC -> wrong sum or a crash.
    let expr = r#"T = ets:new(t, [set]), ets:insert(T, {k, placeholder}), ets:update_element(T, k, {2, lists:seq(1, 500)}), erlang:garbage_collect(), _ = [lists:seq(1, 100) || _ <- lists:seq(1, 50)], erlang:garbage_collect(), [{k, V}] = ets:lookup(T, k), io:format("~p~n", [lists:sum(V)]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM ets:update_element + gc",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM ets:update_element + gc",
    );

    assert_eq!(c_erl.stdout, "125250\n", "C BEAM oracle: sum(1..500)");
    assert!(
        dream.status.success(),
        "ets:update_element + caller GC must not crash the VM (owned graph capture). \
         DREAM exit {:?} stderr:\n{}",
        dream.status.code(),
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "the ETS-stored list must survive the caller's GC intact. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// The same argv-preservation bug hit Elixir's post-`-extra` plain arguments:
/// `IO.puts("ok")` reached Elixir as `IO.puts(ok)`.
#[cfg(unix)]
#[test]
fn dream_elixir_e_preserves_string_literals() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_e_preserves_string_literals requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_elixir = elixir_root.join("bin/elixir");
    if !real_elixir.is_file() {
        eprintln!(
            "skip: pinned Elixir frontend missing at {}",
            real_elixir.display()
        );
        return;
    }

    let expr = r#"IO.puts("ok")"#;
    let mut c_elixir = std::process::Command::new(&real_elixir);
    c_elixir.args(["-e", expr]);
    let c_elixir = command_output_with_timeout(
        c_elixir,
        std::time::Duration::from_secs(30),
        "C BEAM elixir string-literal eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["elixir", "-e", expr])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir string-literal eval",
    );

    // System Elixir emits a locale-dependent latin1 native-encoding warning
    // to stderr when the shell locale is not UTF-8; DREAM's launcher does not.
    // That warning is environment noise outside this test's contract (a string
    // literal in `-e` survives to stdout), so normalize it out before the
    // stderr differential -- a genuine DREAM error on stderr still fails here.
    let strip_encoding_warning = |s: &str| {
        s.lines()
            .filter(|l| !l.contains("native name encoding of latin1"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(dream.status.code(), c_elixir.status.code());
    assert_eq!(dream.stdout, c_elixir.stdout);
    assert_eq!(
        strip_encoding_warning(&dream.stderr),
        strip_encoding_warning(&c_elixir.stderr)
    );
    assert_eq!(dream.stdout, "ok\n");
}

/// A compat-tool launcher (`elixir`/`iex`/`mix`/`escript`) must keep stdout
/// pristine BY DEFAULT -- without a `DREAM_LOG` override. `dreamvm elixir -e
/// 'IO.puts(:ok)'` must print exactly `ok\n` on stdout, never the daemon's
/// `INFO dreamvm_cli::daemon_cmd: ...` boot lines.
///
/// Regression: the daemon's operator notes demote to `tracing::info!` in
/// launcher mode (`QUIET_LAUNCHER`), but the default tracing level was raised
/// to `warn` ONLY for the interactive shell (`args.shell`); launchers fell
/// through to the config default (`info`), so the demoted notes were emitted
/// -- onto stdout, the program's output contract. The other elixir `-e` tests
/// set `DREAM_LOG=warn`, which masked this; this test deliberately does NOT.
#[cfg(unix)]
#[test]
fn dream_elixir_launcher_keeps_stdout_clean_without_dream_log() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_launcher_keeps_stdout_clean_without_dream_log requires \
             mise OTP 29.0.5 and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    // Deliberately NO `DREAM_LOG` env: this pins the default launcher contract.
    dream
        .args(["elixir", "-e", "IO.puts(:ok)"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env_remove("DREAM_LOG");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir default-launcher stdout cleanliness",
    );

    assert_eq!(
        dream.stdout, "ok\n",
        "default `dreamvm elixir -e` stdout must be exactly the program output, \
         with no daemon log lines. Got stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
    assert!(
        !dream.stdout.contains("dreamvm_cli::daemon_cmd"),
        "daemon tracing lines must never reach a launcher's stdout. stdout:\n{}",
        dream.stdout
    );
}

#[cfg(unix)]
#[test]
fn dream_elixir_runs_exs_file_through_parallel_checker() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_runs_exs_file_through_parallel_checker requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let tmp = tempfile::TempDir::new().expect("create Elixir script tempdir");
    let script = tmp.path().join("hello.exs");
    std::fs::write(&script, "IO.puts(\"hi\")\n").expect("write Elixir script");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .arg("elixir")
        .arg(script.as_os_str())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir .exs file eval",
    );

    assert!(
        dream.status.success(),
        "DREAM elixir .exs must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(dream.stdout, "hi\n");
    assert_eq!(dream.stderr, "");
}

#[cfg(unix)]
#[test]
fn dream_elixir_file_touch_creates_file() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_file_touch_creates_file requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let tmp = tempfile::TempDir::new().expect("create Elixir touch tempdir");
    let path = tmp.path().join("touch-target");
    let path_literal = format!("{:?}", path.to_str().unwrap());
    let expr = format!("File.touch!({path_literal}); IO.puts(File.exists?({path_literal}))");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["elixir", "-e", &expr])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir File.touch eval",
    );

    assert!(
        dream.status.success(),
        "DREAM elixir File.touch must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(dream.stdout, "true\n");
    assert_eq!(dream.stderr, "");
    assert!(path.is_file(), "File.touch must create the target path");
}

#[cfg(unix)]
#[test]
fn dream_mix_compile_fresh_project_succeeds() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_mix_compile_fresh_project_succeeds requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_mix = elixir_root.join("bin/mix");
    if !real_mix.is_file() {
        eprintln!(
            "skip: pinned Mix frontend missing at {}",
            real_mix.display()
        );
        return;
    }

    let tmp = tempfile::TempDir::new().expect("create Mix compile tempdir");
    let project_dir = tmp.path().join("sample");

    let mut mix_new = std::process::Command::new(&real_mix);
    mix_new.arg("new").arg(project_dir.as_os_str());
    let mix_new = command_output_with_timeout(
        mix_new,
        std::time::Duration::from_secs(30),
        "C BEAM mix new sample",
    );
    assert!(
        mix_new.status.success(),
        "system mix new must succeed\nstdout:\n{}\nstderr:\n{}",
        mix_new.stdout,
        mix_new.stderr
    );

    let mix_exs = project_dir.join("mix.exs");
    let contents = std::fs::read_to_string(&mix_exs).expect("read generated mix.exs");
    let contents = contents.replace("elixir: \"~> 1.20\"", "elixir: \">= 1.20.0-rc.0\"");
    std::fs::write(&mix_exs, contents).expect("write generated mix.exs");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .arg("mix")
        .arg("compile")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    // Scaled for the same reason the cold `mix test` below is: this is the same
    // Mix compile pipeline on the same interpreter, measured at 3.0s release
    // against 31.8s debug, and it stretched to 85s inside a saturated
    // whole-workspace sweep. A bare 60s constant described only the idle debug
    // host. The `mix new` leg above is stock OTP and is unaffected by DREAM's
    // build profile, so it keeps its plain constant; the two together stay
    // inside this test's nextest slow-timeout.
    let dream = command_output_with_timeout(
        dream,
        support::scaled(std::time::Duration::from_secs(15)),
        "DREAM mix compile fresh project",
    );

    assert!(
        dream.status.success(),
        "DREAM mix compile must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("Compiling 1 file (.ex)"),
        "DREAM mix compile must compile the fresh project\nstdout:\n{}",
        dream.stdout
    );
    assert!(
        dream.stdout.contains("Generated sample app"),
        "DREAM mix compile must generate the app file\nstdout:\n{}",
        dream.stdout
    );
    assert_eq!(dream.stderr, "");
    assert!(
        project_dir
            .join("_build/dev/lib/sample/ebin/Elixir.Sample.beam")
            .is_file()
    );
}

/// The public `mix` symlink must survive a cold `mix test` compile and require
/// `test/test_helper.exs` with the file bytes intact.
///
/// Regression: the launcher used `elixir -S mix`, whose PATH lookup found the
/// running `mix -> dreamvm` shim itself. Elixir then read the DREAM executable
/// as source and failed in `Code.require_file/2` with `UnicodeConversionError`.
/// Keep the launcher basename, shim-first PATH shape, cwd, and cold isolated
/// Mix state in the test: together they prove the executable is not recursively
/// selected as Mix's source script.
///
/// The budget is a hang bound, not a performance assertion. It is written for a
/// release build on an idle host and scaled by [`timeout_scale`], because what
/// this one `mix test` costs is dominated by the build and the host rather than
/// by anything the test controls: 3.1s release, 32-35s debug alone, 85s debug
/// inside a saturated whole-workspace sweep. Warming `_build` first does NOT
/// help -- a warm run measured 32.3s against a cold 32.3s -- because the cost
/// is Mix's compile pipeline booting on the interpreter once per invocation,
/// not the 82 lines of Elixir it then compiles. So there is no cold build here
/// to stop paying, and the deadline has to cover the spread instead.
#[cfg(unix)]
#[test]
fn dream_mix_symlink_cold_test_requires_test_helper_bytes_intact() {
    /// Release-build, idle-host budget for one cold `mix test` through the
    /// public symlink. Multiplied by [`timeout_scale`]; the debug default
    /// takes it to 150s, inside this test's nextest slow-timeout so this
    /// deadline fires first and reports the child's output.
    const COLD_MIX_TEST_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

    let tmp = tempfile::TempDir::new().expect("create cold Mix test tempdir");
    let shim_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&shim_dir).expect("create shim directory");
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cold_mix_helper");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(project.join("lib")).expect("create copied lib directory");
    std::fs::create_dir_all(project.join("test")).expect("create copied test directory");
    for relative in ["mix.exs", "lib/cold_mix_helper.ex", "test/test_helper.exs"] {
        std::fs::copy(fixture.join(relative), project.join(relative))
            .unwrap_or_else(|error| panic!("copy cold Mix helper fixture {relative}: {error}"));
    }

    let dreamvm = assert_cmd::cargo::cargo_bin("dreamvm");
    std::os::unix::fs::symlink(&dreamvm, shim_dir.join("mix"))
        .expect("create mix -> dreamvm symlink");
    let path = std::env::join_paths(
        std::iter::once(shim_dir.clone()).chain(
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>()),
        ),
    )
    .expect("prepend DREAM shim directory to PATH");

    let mut command = std::process::Command::new(shim_dir.join("mix"));
    command
        // Requiring only the helper keeps this focused on the recursive
        // File.read -> Code.require_file path selection. The lifecycle test
        // itself is covered by the full Mix ExUnit differential below.
        .args(["test", "--no-start", "test/test_helper.exs"])
        .current_dir(&project)
        // Exercise the stock CLI's embedded-runtime shim shape: no host OTP or
        // Elixir roots, with the compat directory first on PATH. A generated
        // binary assembly is covered by the separate application tests.
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT")
        .env("DREAM_LOG", "warn")
        .env("PATH", path)
        .env("MIX_HOME", tmp.path().join("mix-home"))
        .env("HEX_HOME", tmp.path().join("hex-home"));
    let output = command_output_with_timeout(
        command,
        support::scaled(COLD_MIX_TEST_BUDGET),
        "DREAM public mix symlink cold test",
    );

    assert!(
        output.status.success(),
        "public `mix -> dreamvm` cold test must preserve test-helper bytes and pass ExUnit\n\
         stdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("Result: 0 tests"),
        "stdout:\n{}",
        output.stdout
    );
}

/// The real-world Elixir-developer flow: a tiny `mix new` project with a
/// doctest plus `assert` / `refute` / `assert_raise` ExUnit cases must run
/// its suite ON DREAM and produce the SAME results OTP does.
///
/// This is the broadest single VM-path exerciser DREAM has for the Elixir
/// stack: `mix test` boots mix, compiles `lib/` AND `test/` with the Elixir
/// compiler (running on DREAM's VM), starts the ExUnit application, spawns a
/// test process per case, extracts and runs the doctest, evaluates every
/// assertion macro, matches the `assert_raise` exception, and prints the
/// `N passed (M doctests, K tests)` summary. A divergence anywhere in that
/// chain shows up as a differing ExUnit summary or a differing failure block.
///
/// Two passes:
///   1. all-green -- the summary line must equal OTP's oracle exactly.
///   2. one deliberately-failing `assert` added -- the whole failure block
///      (the `code:`/`left:`/`right:` diff AND the
///      `{file, line}` stacktrace, directory component intact) must match
///      OTP's, and the exit status must be the ExUnit failure code.
///
/// The Elixir compiler is heavy, so this is `#[ignore]` by default; run with
/// `cargo test -p dreamvm-cli -- --ignored dream_mix_test_exunit`.
#[cfg(unix)]
#[test]
fn dream_mix_test_exunit_suite_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_mix_test_exunit_suite_matches_otp requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_mix = elixir_root.join("bin/mix");
    if !real_mix.is_file() {
        eprintln!(
            "skip: pinned Mix frontend missing at {}",
            real_mix.display()
        );
        return;
    }

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The five legs are sequential, so what has to fit
    // under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: `mix new` 0.35s, C BEAM green 0.75s, DREAM green
    // 12.5s, C BEAM failing 0.50s, DREAM failing 14.9s, 29.0s for the whole test.
    // The previous 30/60/240/60/240 budgets summed to 630s, three and a half
    // times the cap, so no leg's diagnostic could ever fire.
    //
    // The three C BEAM legs shell out to the pinned Mix, which DREAM's build
    // profile does not touch, so flat constants are the honest description. The
    // two DREAM legs run the same suite on DREAM's interpreter and do pay the
    // debug penalty, so they take `scaled`, sized from the debug measurements
    // rather than from release ones. That lands at 145s in a debug build and 55s
    // in a release one.
    let c_beam_timeout = std::time::Duration::from_secs(15);
    let dream_timeout = support::scaled(std::time::Duration::from_secs(5));

    // `mix new` the skeleton with the pinned toolchain, then overwrite lib +
    // test with a calculator that exercises a doctest, `assert`, `refute`, and
    // `assert_raise`. The point is the RUN on DREAM, so the skeleton itself is
    // generated by the reference Elixir to keep the project shape canonical.
    let tmp = tempfile::TempDir::new().expect("create mix-test tempdir");
    let project_dir = tmp.path().join("my_calc");

    let mut mix_new = std::process::Command::new(&real_mix);
    mix_new.arg("new").arg(project_dir.as_os_str());
    let mix_new = command_output_with_timeout(mix_new, c_beam_timeout, "C BEAM mix new my_calc");
    assert!(
        mix_new.status.success(),
        "system mix new must succeed\nstdout:\n{}\nstderr:\n{}",
        mix_new.stdout,
        mix_new.stderr
    );

    std::fs::write(
        project_dir.join("lib/my_calc.ex"),
        "defmodule MyCalc do\n\
         \x20 @moduledoc \"Tiny calculator exercising the Elixir/mix flow on DREAM.\"\n\
         \n\
         \x20 @doc \"\"\"\n\
         \x20 Adds two numbers.\n\
         \n\
         \x20     iex> MyCalc.add(2, 3)\n\
         \x20     5\n\
         \n\
         \x20     iex> MyCalc.add(-1, 1)\n\
         \x20     0\n\
         \x20 \"\"\"\n\
         \x20 def add(a, b), do: a + b\n\
         \n\
         \x20 @doc \"Divides; raises on a zero divisor.\"\n\
         \x20 def divide(_a, 0), do: raise(ArgumentError, \"cannot divide by zero\")\n\
         \x20 def divide(a, b), do: a / b\n\
         \n\
         \x20 @doc \"True when n is even.\"\n\
         \x20 def even?(n), do: rem(n, 2) == 0\n\
         end\n",
    )
    .expect("write lib/my_calc.ex");

    std::fs::write(
        project_dir.join("test/my_calc_test.exs"),
        "defmodule MyCalcTest do\n\
         \x20 use ExUnit.Case\n\
         \x20 doctest MyCalc\n\
         \n\
         \x20 test \"add sums two integers\" do\n\
         \x20   assert MyCalc.add(2, 2) == 4\n\
         \x20 end\n\
         \n\
         \x20 test \"even? rejects odd numbers\" do\n\
         \x20   refute MyCalc.even?(3)\n\
         \x20 end\n\
         \n\
         \x20 test \"even? accepts even numbers\" do\n\
         \x20   assert MyCalc.even?(4)\n\
         \x20 end\n\
         \n\
         \x20 test \"divide by zero raises ArgumentError\" do\n\
         \x20   assert_raise ArgumentError, \"cannot divide by zero\", fn ->\n\
         \x20     MyCalc.divide(1, 0)\n\
         \x20   end\n\
         \x20 end\n\
         end\n",
    )
    .expect("write test/my_calc_test.exs");

    // The ExUnit summary line is the per-VM observable that must match: it
    // names the doctest count, the test count, and the pass tally. Both VMs
    // run with a fixed seed so the output is otherwise deterministic.
    let summary_line = |out: &str| -> String {
        out.lines()
            .find(|l| l.starts_with("Result:") || l.contains(" doctests, "))
            .unwrap_or("<no summary line>")
            .to_string()
    };

    // -- Pass 1: all-green -- the summary must match OTP's oracle. --
    let mut otp_mix = std::process::Command::new(&real_mix);
    otp_mix
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir);
    let otp = command_output_with_timeout(otp_mix, c_beam_timeout, "C BEAM mix test (green)");
    assert!(
        otp.status.success(),
        "OTP mix test oracle must pass\nstdout:\n{}\nstderr:\n{}",
        otp.stdout,
        otp.stderr
    );
    let otp_summary = summary_line(&otp.stdout);
    assert_eq!(
        otp_summary, "Result: 6 passed (2 doctests, 4 tests)",
        "OTP oracle summary changed; update the expectation\nstdout:\n{}",
        otp.stdout
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream_mix = std::process::Command::new(&bin);
    dream_mix
        .arg("mix")
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(dream_mix, dream_timeout, "DREAM mix test (green)");
    assert!(
        dream.status.success(),
        "DREAM mix test must pass the whole ExUnit suite\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        summary_line(&dream.stdout),
        otp_summary,
        "DREAM ExUnit summary must match OTP's exactly\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("6 passed"),
        "DREAM must run the full suite (doctest + assert + refute + assert_raise)\nstdout:\n{}",
        dream.stdout
    );

    // -- Pass 2: one deliberately-failing assert -- the failure block and the
    // exit code must match OTP's. A failing ExUnit run exits non-zero. --
    std::fs::write(
        project_dir.join("test/fail_test.exs"),
        "defmodule FailTest do\n\
         \x20 use ExUnit.Case\n\
         \x20 test \"this deliberately fails\" do\n\
         \x20   assert MyCalc.add(2, 2) == 5\n\
         \x20 end\n\
         end\n",
    )
    .expect("write test/fail_test.exs");

    // The failure block (between the test title and the trailing summary)
    // carries the assertion diff and the `{file, line}` stacktrace. DREAM must
    // reproduce it verbatim -- including the `test/` directory component, which
    // a basename-truncating loader would drop. The non-deterministic timing
    // line ("Finished in ...") is excluded by stopping at the dotted run line.
    let failure_block = |out: &str| -> String {
        let mut lines = out
            .lines()
            .skip_while(|l| !l.contains("this deliberately fails"));
        let mut block = Vec::new();
        for l in lines.by_ref() {
            if l.trim_start().starts_with("Finished in")
                || l.chars().all(|c| c == '.') && !l.is_empty()
            {
                break;
            }
            block.push(l);
        }
        block.join("\n")
    };

    let mut otp_fail = std::process::Command::new(&real_mix);
    otp_fail
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir);
    let otp_fail =
        command_output_with_timeout(otp_fail, c_beam_timeout, "C BEAM mix test (failing)");
    assert!(
        !otp_fail.status.success(),
        "OTP mix test with a failing case must exit non-zero\nstdout:\n{}",
        otp_fail.stdout
    );
    let otp_fail_block = failure_block(&otp_fail.stdout);
    assert!(
        otp_fail_block.contains("test/fail_test.exs"),
        "OTP failure block must carry the test path\nblock:\n{otp_fail_block}"
    );

    let mut dream_fail = std::process::Command::new(&bin);
    dream_fail
        .arg("mix")
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream_fail =
        command_output_with_timeout(dream_fail, dream_timeout, "DREAM mix test (failing)");
    assert!(
        !dream_fail.status.success(),
        "DREAM mix test with a failing case must exit non-zero (ExUnit failure code)\nstdout:\n{}\nstderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
    assert_eq!(
        dream_fail.status.code(),
        otp_fail.status.code(),
        "DREAM mix test failure exit code must match OTP's"
    );
    assert_eq!(
        failure_block(&dream_fail.stdout),
        otp_fail_block,
        "DREAM ExUnit failure block (assertion diff + stacktrace path) must match OTP's\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
}

#[cfg(unix)]
#[test]
fn dream_iex_version_exits_and_prints_banner() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_iex_version_exits_and_prints_banner requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_iex = elixir_root.join("bin/iex");
    if !real_iex.is_file() {
        eprintln!(
            "skip: pinned IEx frontend missing at {}",
            real_iex.display()
        );
        return;
    }

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["iex", "--version"])
        .stdin(std::process::Stdio::null())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM iex --version",
    );

    assert!(
        dream.status.success(),
        "DREAM iex --version must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("IEx "),
        "DREAM iex --version stdout must include the IEx banner\nstdout:\n{}",
        dream.stdout
    );
}

// ---------------------------------------------------------------------------
// -args_file expansion: inline command-line and nested chaining
//
// OTP semantics (verified against OTP 29, citing erlexec.c::initial_argv_massage
// and erlexec.c::read_args_file):
//
// - A command-line `-args_file <path>` token is expanded *before* any flag
//   interpretation: the file's flags are spliced at the token's position.
//   A `-noshell` inside the file therefore suppresses the interactive shell
//   just as if it appeared directly on the command line.
//
// - Nested `-args_file` inside the referenced file is followed recursively
//   (erlexec.c::read_args_file calls itself on each `-args_file` it finds).
//
// - The `-args_file <path>` pair itself is consumed by erlexec and does NOT
//   appear in `init:get_argument/1` (verified: OTP returns `error` for
//   `init:get_argument(args_file)`).
//
// The tests use `-s init stop` (no stdlib required) as the action so the
// process exits on its own within a bounded timeout -- a hang means the
// `-noshell` was invisible and the daemon booted an interactive shell that
// blocks indefinitely.
// ---------------------------------------------------------------------------

/// A `-noshell` inside a command-line `-args_file` file must suppress the
/// interactive shell. The combined effect (`-args_file <file>  -s init stop`)
/// must exit 0 within a bounded timeout.
///
/// OTP reference: `erlexec.c::initial_argv_massage` -- the command-line
/// `-args_file` token is replaced by the file's flags before any other
/// processing, so a `-noshell` in the file is as effective as one on the
/// command line itself.
///
/// This is the end-to-end regression pin for the gap surfaced in the
/// 2026-06-11 erl-shim review: before the fix, `-args_file` was recorded
/// as an inert init flag and the `-noshell` inside the file was invisible.
#[cfg(unix)]
#[test]
fn dream_erl_args_file_noshell_in_file_suppresses_shell_and_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    // Pin DREAM_OTP_ROOT to the disk OTP (see erl_noshell_s_init_stop_exits_0):
    // tests -args_file -noshell visibility + dispatch, not embedded boot speed
    // (~12s, tracked separately) which would trip the 10s deadline.
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skipping dream_erl_args_file_noshell_in_file_suppresses_shell_and_exits_0: \
             mise OTP 29.0.5 not installed"
        );
        return;
    };

    let tmp = TempDir::new().expect("create tempdir");
    let args_file = tmp.path().join("suppress.args");
    // The file contains -noshell; the test adds -s init stop on the command line.
    std::fs::write(&args_file, "-noshell\n").expect("write args_file");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "erl",
            "--",
            "-args_file",
            args_file.to_str().unwrap(),
            "-s",
            "init",
            "stop",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -- -args_file <noshell> -s init stop");

    // Must exit on its own within 10s. A hang means -noshell inside the
    // args_file was invisible (shell was started, which blocks indefinitely).
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -args_file <noshell> -s init stop` did not exit within 10s \
         (hang detected -- -noshell in the args_file was likely invisible)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -args_file <noshell> -s init stop` must exit 0, got {status:?}"
    );
}

/// A nested `-args_file` inside the first `-args_file` is followed recursively.
/// The action (`-s init stop`) lives in the nested file; the outer file only
/// chains to it. The whole invocation must exit 0 within a bounded timeout.
///
/// OTP reference: `erlexec.c::read_args_file` calls itself when it finds a
/// `-args_file` directive, so nesting is arbitrarily deep (bounded here to
/// two levels: command-line -> outer.args -> inner.args).
#[cfg(unix)]
#[test]
fn dream_erl_nested_args_file_is_followed_and_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("create tempdir");
    let inner = tmp.path().join("inner.args");
    let outer = tmp.path().join("outer.args");
    // The innermost file carries -noshell and the stop action.
    std::fs::write(&inner, "-noshell\n-s init stop\n").expect("write inner.args");
    // The outer file only chains to the inner.
    std::fs::write(&outer, format!("-args_file {}\n", inner.to_str().unwrap()))
        .expect("write outer.args");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args(["erl", "--", "-args_file", outer.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -- -args_file outer (nested chain)");

    // Must exit on its own within 10s.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -args_file outer` (nested chain) did not exit within 10s \
         (hang detected -- nested -args_file chaining was not followed)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -args_file outer` (nested chain) must exit 0, got {status:?}"
    );
}

/// An unrecognised `+` flag must not cause the node startup to fail in normal
/// mode. `dreamvm daemon --check` resolves config and exits 0; an unknown `+`
/// flag in the erl_flags must produce a warning at boot, not a hard error.
///
/// OTP: `erlexec.c` emits `fprintf(stderr, ...)` on unknown `+` flags but
/// does not abort the node -- DREAM mirrors this with `tracing::warn!`.
///
/// DREAM_STRICT_VM_FLAGS=1 flips this to a hard error (covered by the unit-
/// level `report_unrecognized_vm_flags_inner` tests); this test uses the
/// default lenient mode.
#[cfg(unix)]
#[test]
fn dream_daemon_unknown_plus_flag_warns_and_boots() {
    // Use `--check` so the test exits quickly without needing a full node up.
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+ZZunknownflag99", "bogus_value"])
        .assert()
        .success();
}

/// Locate the pinned OTP-29 `rebar3` escript that ships with the mise Elixir
/// install. rebar3 is the Erlang-side equivalent of mix: an escript that boots
/// the OTP compiler + eunit/CT on the host VM.
#[cfg(unix)]
fn pinned_rebar3() -> Result<Option<std::path::PathBuf>, String> {
    let Some(elixir_root) = mise_elixir_root_dir() else {
        return Ok(None);
    };
    let archive_dir = elixir_root.join(".mix/elixir");
    let entries = std::fs::read_dir(&archive_dir).map_err(|error| {
        format!(
            "could not inspect pinned Elixir rebar3 directory {}: {error}",
            archive_dir.display()
        )
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not inspect pinned Elixir rebar3 directory {}: {error}",
                archive_dir.display()
            )
        })?;
        let candidate = entry.path().join("rebar3");
        if candidate.is_file() {
            candidates.push(candidate);
        }
    }
    candidates.sort();
    if candidates.len() != 1 {
        return Err(format!(
            "expected exactly one rebar3 escript in {}, found {candidates:?}",
            archive_dir.display()
        ));
    }
    Ok(candidates.pop())
}

/// The real-world Erlang-developer flow: a tiny hand-written rebar3 project
/// (`rebar.config` + `.app.src` + a module + an eunit suite) must `rebar3
/// compile` AND `rebar3 eunit` ON DREAM and produce the SAME results OTP does.
///
/// This is the broadest single VM-path exerciser DREAM has for the Erlang
/// toolchain: running the rebar3 escript boots the escript archive, the rebar3
/// provider graph, the OTP compiler (`compile:file/2` over `src/` and `test/`),
/// and the eunit test runner -- all on DREAM's interpreter. eunit spawns a
/// process per test, evaluates `?assert` / `?assertEqual` / `?assertError`, and
/// prints the `N tests, M failures` summary. A divergence anywhere in that
/// chain shows up as a differing summary or a differing failure block.
///
/// Two passes:
///   1. all-green -- the eunit summary must equal OTP's oracle exactly
///      (`3 tests, 0 failures`).
///   2. one deliberately-failing `?assertEqual` -- the failure block (the
///      `expected:`/`got:` diff AND the `{file, line}` location with the
///      `test/` directory component intact) must match OTP's, and the exit
///      status must be rebar3's non-zero test-failure code.
///
/// This pins the fix for the `re:run` trailing-non-participating-group
/// truncation divergence: pre-fix, `rebar_utils:version_tuple/1` crashed with
/// `badarg` (a spurious trailing `[]` from `re:run` flowed into
/// `list_to_integer/1`) and `rebar3 eunit` never reached the test run.
///
/// This test runs by default. Run it directly with `cargo test -p dreamvm-cli
/// --test integration dream_rebar3_compile_and_eunit_matches_otp -- --nocapture
/// --test-threads=1`.
#[cfg(unix)]
#[test]
fn dream_rebar3_compile_and_eunit_matches_otp() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_rebar3_compile_and_eunit_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!(
                "skip: dream_rebar3_compile_and_eunit_matches_otp requires the pinned Elixir rebar3 escript"
            );
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The four legs are sequential, so what has to
    // fit under the 180s cap is their SUM, not the largest one.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on
    // a host under parallel load: C BEAM 351ms and 300ms, DREAM 2.81s and
    // 2.96s, 6.46s for the whole test. The previous 120/300/120/300 budgets
    // summed to 840s, more than four times the cap, so no leg's diagnostic
    // could ever fire.
    //
    // The two kinds of leg are sized differently on purpose. The C BEAM legs
    // shell out to the pinned OTP escript, so DREAM's build profile does not
    // touch them and a flat constant is the honest description. The DREAM legs
    // run rebar3 on DREAM's interpreter and do pay the debug penalty, so they
    // take `scaled`. That lands at 140s in a debug build and 68s in a release
    // one, leaving the cap a real bound with room for process startup.
    let otp_eunit_timeout = std::time::Duration::from_secs(30);
    let dream_eunit_timeout = support::scaled(std::time::Duration::from_secs(4));

    // Hand-write the tiniest viable rebar3 project. We do NOT `rebar3 new` --
    // that pulls bbmustache templates and is slower; a literal project is
    // canonical and keeps the build tiny.
    let tmp = tempfile::TempDir::new().expect("create rebar3-test tempdir");
    let project = tmp.path().join("myapp");
    std::fs::create_dir_all(project.join("src")).expect("mkdir src");
    std::fs::create_dir_all(project.join("test")).expect("mkdir test");

    std::fs::write(
        project.join("rebar.config"),
        "{erl_opts, [debug_info]}.\n{deps, []}.\n",
    )
    .expect("write rebar.config");
    std::fs::write(
        project.join("src/myapp.app.src"),
        "{application, myapp,\n\
         \x20[{description, \"Tiny rebar3 probe app\"},\n\
         \x20 {vsn, \"0.1.0\"},\n\
         \x20 {registered, []},\n\
         \x20 {applications, [kernel, stdlib]},\n\
         \x20 {env, []},\n\
         \x20 {modules, []}\n\
         \x20]}.\n",
    )
    .expect("write app.src");
    std::fs::write(
        project.join("src/my_mod.erl"),
        "-module(my_mod).\n\
         -export([add/2, double/1, boom/0]).\n\
         \n\
         add(A, B) -> A + B.\n\
         double(X) -> X * 2.\n\
         boom() -> error(kaboom).\n",
    )
    .expect("write my_mod.erl");
    std::fs::write(
        project.join("test/my_mod_tests.erl"),
        "-module(my_mod_tests).\n\
         -include_lib(\"eunit/include/eunit.hrl\").\n\
         \n\
         add_test() -> ?assert(my_mod:add(2, 3) =:= 5).\n\
         double_test() -> ?assertEqual(10, my_mod:double(5)).\n\
         boom_test() -> ?assertError(kaboom, my_mod:boom()).\n",
    )
    .expect("write my_mod_tests.erl");

    // rebar3 shells out to `erlc`/`escript`; put DREAM's compat symlinks first
    // on PATH so those subprocesses are DREAM too (mirrors the mix-test flow).
    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    // The eunit summary line is the per-VM observable that must match.
    let summary_line = |out: &str| -> String {
        out.lines()
            .find(|l| l.contains(" tests, ") && l.contains("failures"))
            .unwrap_or("<no eunit summary line>")
            .trim()
            // Strip the trailing ANSI reset rebar3 colourises the line with so
            // the comparison is on the textual summary, identical on both VMs.
            .trim_end_matches(|c: char| {
                c == '\u{1b}' || c == '[' || c == 'm' || c.is_numeric() || c == ';'
            })
            .to_string()
    };

    // -- OTP oracle: rebar3 compile + eunit, all green. --
    let mut otp_eunit = std::process::Command::new(&otp_escript);
    otp_eunit
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("REBAR_OFFLINE", "1")
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()));
    let otp = command_output_with_timeout_drained(
        otp_eunit,
        otp_eunit_timeout,
        "C BEAM rebar3 eunit (green)",
    );
    assert!(
        otp.status.success(),
        "OTP rebar3 eunit oracle must pass\nstdout:\n{}\nstderr:\n{}",
        otp.stdout,
        otp.stderr
    );
    let otp_summary = summary_line(&otp.stdout);
    assert!(
        otp_summary.contains("3 tests, 0 failures"),
        "OTP oracle summary changed; update the expectation\nsummary:{otp_summary}\nstdout:\n{}",
        otp.stdout
    );

    // -- DREAM: same project, same commands. --
    let mut dream_eunit = std::process::Command::new(&dream_bin);
    dream_eunit
        .arg("escript")
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("PATH", &dream_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream = command_output_with_timeout_drained(
        dream_eunit,
        dream_eunit_timeout,
        "DREAM rebar3 eunit (green)",
    );
    assert!(
        dream.status.success(),
        "DREAM rebar3 eunit must run the whole suite to a clean pass\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        summary_line(&dream.stdout),
        otp_summary,
        "DREAM eunit summary must match OTP's exactly\nDREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout,
        dream.stderr
    );

    // -- Pass 2: a deliberately-failing assertion. Both VMs must report the
    // same failure block (the expected/got diff + the {file, line} with the
    // `test/` path component) and the same non-zero exit code. --
    std::fs::write(
        project.join("test/fail_tests.erl"),
        "-module(fail_tests).\n\
         -include_lib(\"eunit/include/eunit.hrl\").\n\
         \n\
         deliberate_fail_test() -> ?assertEqual(5, my_mod:add(2, 2)).\n",
    )
    .expect("write fail_tests.erl");

    // The failure block carries the assertion diff and the source location.
    // Stop at the "Finished in ..." line (non-deterministic timing).
    let failure_block = |out: &str| -> String {
        let mut block = Vec::new();
        let mut in_block = false;
        for l in out.lines() {
            if l.contains("Failures:") {
                in_block = true;
            }
            if in_block {
                if l.contains("Finished in") {
                    break;
                }
                block.push(l);
            }
        }
        block.join("\n")
    };

    let mut otp_fail = std::process::Command::new(&otp_escript);
    otp_fail
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("REBAR_OFFLINE", "1")
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()));
    let otp_fail = command_output_with_timeout_drained(
        otp_fail,
        otp_eunit_timeout,
        "C BEAM rebar3 eunit (failing)",
    );
    assert!(
        !otp_fail.status.success(),
        "OTP rebar3 eunit with a failing test must exit non-zero\nstdout:\n{}",
        otp_fail.stdout
    );
    let otp_fail_block = failure_block(&otp_fail.stdout);
    assert!(
        otp_fail_block.contains("test/fail_tests.erl")
            && otp_fail_block.contains("expected: 5")
            && otp_fail_block.contains("got: 4"),
        "OTP failure block must carry the assertion diff + path\nblock:\n{otp_fail_block}"
    );

    let mut dream_fail = std::process::Command::new(&dream_bin);
    dream_fail
        .arg("escript")
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("PATH", &dream_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_fail = command_output_with_timeout_drained(
        dream_fail,
        dream_eunit_timeout,
        "DREAM rebar3 eunit (failing)",
    );
    assert!(
        !dream_fail.status.success(),
        "DREAM rebar3 eunit with a failing test must exit non-zero\nstdout:\n{}\nstderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
    assert_eq!(
        dream_fail.status.code(),
        otp_fail.status.code(),
        "DREAM rebar3 eunit failure exit code must match OTP's"
    );
    assert_eq!(
        failure_block(&dream_fail.stdout),
        otp_fail_block,
        "DREAM eunit failure block (assertion diff + source path) must match OTP's\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
}
