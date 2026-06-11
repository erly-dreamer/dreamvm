//! `DREAM_LOG_FILE` routes the fmt layer's output to a file.
//!
//! `subscriber::init` installs a process-global subscriber and reads
//! process-global env vars, and the workspace forbids `unsafe` (so no
//! `std::env::set_var`). Each test therefore re-execs this test binary as a
//! child process with the env configured on the `Command`: the child runs
//! `init` + emits one event, the parent asserts on the file / captured
//! streams. Every child is a fresh process, so the global-subscriber
//! registration and the env vars are fully isolated per test.
//!
//! Child mode is selected by `DREAM_LOG_FILE_TEST_CHILD`; the parent runs the
//! same test function name in the child via libtest's `--exact` filter.

use std::path::PathBuf;
use std::process::Command;

/// The marker line the child emits through `tracing`.
const PROBE: &str = "everybody's dead, dave";

/// Build the parent->child re-exec command for one named test.
fn child_command(test_name: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().expect("current_exe"));
    cmd.args([test_name, "--exact", "--nocapture"]);
    // Deterministic filter input: the parent environment must not leak
    // DREAM_LOG / RUST_LOG (or a stray DREAM_LOG_FILE) into the child.
    cmd.env_remove("DREAM_LOG");
    cmd.env_remove("RUST_LOG");
    cmd.env_remove("DREAM_LOG_FILE");
    cmd
}

/// Run `init` + emit one INFO event. Asserts this child process installed
/// the subscriber (it is always a fresh process, so init must win).
fn child_emit_probe() {
    let installed = dreamvm_logging::init(dreamvm_logging::Format::Text, "info");
    assert!(
        installed,
        "child process must install the global subscriber"
    );
    tracing::info!("{PROBE}");
}

fn temp_log_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("dream-log-file-{tag}-{}.log", std::process::id()))
}

#[test]
fn dream_log_file_routes_fmt_output_to_the_file() {
    if std::env::var_os("DREAM_LOG_FILE_TEST_CHILD").is_some() {
        child_emit_probe();
        return;
    }

    let path = temp_log_path("happy");
    // Pre-seed the file: the target must APPEND (operator-friendly, matching
    // OTP logger_std_h's default [raw,append] modes), not truncate a previous
    // run's log.
    std::fs::write(&path, "pre-existing line\n").expect("seed log file");

    let output = child_command("dream_log_file_routes_fmt_output_to_the_file")
        .env("DREAM_LOG_FILE_TEST_CHILD", "1")
        .env("DREAM_LOG_FILE", &path)
        .output()
        .expect("spawn child test process");
    assert!(
        output.status.success(),
        "child failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let contents = std::fs::read_to_string(&path).expect("read log file");
    let _ = std::fs::remove_file(&path);
    assert!(
        contents.starts_with("pre-existing line\n"),
        "file target must append, not truncate; got: {contents:?}"
    );
    assert!(
        contents.contains(PROBE),
        "emitted event must land in the DREAM_LOG_FILE target; got: {contents:?}"
    );
    // File output is for machines and pagers: no ANSI escapes.
    assert!(
        !contents.contains('\u{1b}'),
        "file target must not contain ANSI escapes; got: {contents:?}"
    );
    // Stdout stays clean: the event went to the file, not the console.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains(PROBE),
        "event must not also appear on stdout; got: {stdout:?}"
    );
}

#[test]
fn unwritable_dream_log_file_falls_back_to_stdout() {
    if std::env::var_os("DREAM_LOG_FILE_TEST_CHILD").is_some() {
        child_emit_probe();
        return;
    }

    let bad_path = std::env::temp_dir()
        .join(format!("dream-log-no-such-dir-{}", std::process::id()))
        .join("vm.log");

    let output = child_command("unwritable_dream_log_file_falls_back_to_stdout")
        .env("DREAM_LOG_FILE_TEST_CHILD", "1")
        .env("DREAM_LOG_FILE", &bad_path)
        .output()
        .expect("spawn child test process");

    // A bad operator path must degrade, never crash: the child still installs
    // a subscriber (init returns true) and the run succeeds.
    assert!(
        output.status.success(),
        "child must not crash on an unwritable DREAM_LOG_FILE\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The event fell back to stdout...
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(PROBE),
        "event must fall back to stdout; got: {stdout:?}"
    );
    // ...and the operator was told why.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("DREAM_LOG_FILE"),
        "fallback must warn the operator on stderr; got: {stderr:?}"
    );
    assert!(!bad_path.exists(), "no file may appear at the bad path");
}
