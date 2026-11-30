//! `DREAMVM_LOG_FILE` routes the fmt layer's output to a file.
//!
//! `subscriber::init` installs a process-global subscriber and reads
//! process-global env vars, and the workspace forbids `unsafe` (so no
//! `std::env::set_var`). Each test therefore re-execs this test binary as a
//! child process with the env configured on the `Command`: the child runs
//! `init` + emits one event, the parent asserts on the file / captured
//! streams. Every child is a fresh process, so the global-subscriber
//! registration and the env vars are fully isolated per test.
//!
//! Child mode is selected by `DREAMVM_LOG_FILE_TEST_CHILD`; the parent runs the
//! same test function name in the child via libtest's `--exact` filter.

#![cfg(feature = "logging")]

use std::path::PathBuf;
use std::process::Command;

/// The marker line the child emits through `tracing`.
const PROBE: &str = "everybody's dead, dave";

/// Build the parent->child re-exec command for one named test.
fn child_command(test_name: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().expect("current_exe"));
    cmd.args([test_name, "--exact", "--nocapture"]);
    // Deterministic filter input: the parent environment must not leak
    // DREAMVM_LOG / RUST_LOG (or a stray DREAMVM_LOG_FILE) into the child.
    cmd.env_remove("DREAMVM_LOG");
    cmd.env_remove("RUST_LOG");
    cmd.env_remove("DREAMVM_LOG_FILE");
    cmd
}

/// Run `init` + emit one INFO event. Asserts this child process installed
/// the subscriber (it is always a fresh process, so init must win).
fn child_emit_probe() {
    let installed =
        dreamvm_host_runtime::logging::init(dreamvm_host_runtime::logging::Format::Text, "info");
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
    if std::env::var_os("DREAMVM_LOG_FILE_TEST_CHILD").is_some() {
        child_emit_probe();
        return;
    }

    let path = temp_log_path("happy");
    // Pre-seed the file: the target must APPEND (operator-friendly, matching
    // OTP logger_std_h's default [raw,append] modes), not truncate a previous
    // run's log.
    std::fs::write(&path, "pre-existing line\n").expect("seed log file");

    let output = child_command("dream_log_file_routes_fmt_output_to_the_file")
        .env("DREAMVM_LOG_FILE_TEST_CHILD", "1")
        .env("DREAMVM_LOG_FILE", &path)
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
        "emitted event must land in the DREAMVM_LOG_FILE target; got: {contents:?}"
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

/// The child for the rotation test: install a subscriber with a small byte cap
/// and a 2-file keep, then emit enough events to force at least one roll. The
/// target path is passed via env so the parent can locate the rolled files.
fn child_emit_with_rotation() {
    let path = std::env::var("DREAMVM_LOG_ROTATE_PATH").expect("rotate path env");
    let target = dreamvm_host_runtime::logging::FileTarget {
        path: PathBuf::from(&path),
        rotation: Some(dreamvm_host_runtime::logging::Rotation {
            max_no_bytes: 64,
            max_no_files: 2,
        }),
    };
    let installed = dreamvm_host_runtime::logging::init_with_target(
        dreamvm_host_runtime::logging::Format::Text,
        "info",
        Some(target),
    );
    assert!(installed, "child must install the global subscriber");
    // Each event is longer than the 64-byte cap, so every event after the
    // first forces a roll.
    for i in 0..50 {
        tracing::info!(iter = i, "{PROBE}");
    }
}

#[test]
fn file_target_rotation_rolls_at_the_byte_cap() {
    if std::env::var_os("DREAMVM_LOG_FILE_TEST_CHILD").is_some() {
        child_emit_with_rotation();
        return;
    }

    let dir = std::env::temp_dir().join(format!("dream-log-rotate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mk rotate dir");
    let path = dir.join("vm.log");

    let output = child_command("file_target_rotation_rolls_at_the_byte_cap")
        .env("DREAMVM_LOG_FILE_TEST_CHILD", "1")
        .env("DREAMVM_LOG_ROTATE_PATH", &path)
        .output()
        .expect("spawn child test process");
    assert!(
        output.status.success(),
        "child failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The active file plus exactly one archive (max_no_files = 2): vm.log.2 and
    // beyond must NOT exist.
    let active = path.clone();
    let archive1 = dir.join("vm.log.1");
    let archive2 = dir.join("vm.log.2");
    assert!(active.exists(), "active log file must exist");
    assert!(
        archive1.exists(),
        "a roll must have produced vm.log.1; dir: {:?}",
        std::fs::read_dir(&dir).map(|r| r.count())
    );
    assert!(
        !archive2.exists(),
        "max_no_files = 2 keeps only the active file + vm.log.1; vm.log.2 must not exist"
    );
    let mut retained: Vec<String> = std::fs::read_dir(&dir)
        .expect("list rotate dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    retained.sort();
    assert_eq!(
        retained,
        ["vm.log", "vm.log.1"],
        "exactly the kept files remain"
    );
    // Every record is longer than the 64-byte cap, so each write into a
    // nonempty file rolls first and each kept file holds exactly one whole
    // record: the newest in the active file, the one before it in `vm.log.1`.
    let records = |file: &std::path::Path| -> Vec<String> {
        std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()))
            .lines()
            .map(str::to_owned)
            .collect()
    };
    for (file, iter) in [(&active, 49), (&archive1, 48)] {
        let lines = records(file);
        assert!(
            lines.len() == 1
                && lines[0].len() > 64
                && lines[0].contains(PROBE)
                && lines[0].contains(&format!("iter={iter}")),
            "{} must hold only record {iter}; got {lines:?}",
            file.display()
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unwritable_dream_log_file_falls_back_to_stderr() {
    if std::env::var_os("DREAMVM_LOG_FILE_TEST_CHILD").is_some() {
        child_emit_probe();
        return;
    }

    let bad_path = std::env::temp_dir()
        .join(format!("dream-log-no-such-dir-{}", std::process::id()))
        .join("vm.log");

    let output = child_command("unwritable_dream_log_file_falls_back_to_stderr")
        .env("DREAMVM_LOG_FILE_TEST_CHILD", "1")
        .env("DREAMVM_LOG_FILE", &bad_path)
        .output()
        .expect("spawn child test process");

    // A bad operator path must degrade, never crash: the child still installs
    // a subscriber (init returns true) and the run succeeds.
    assert!(
        output.status.success(),
        "child must not crash on an unwritable DREAMVM_LOG_FILE\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The event fell back to STDERR (not stdout -- stdout is the program's
    // output contract; the default + the unwritable-path fallback both target
    // stderr, matching OTP), and the operator was told why on stderr too.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains(PROBE),
        "event must NOT leak to the program's stdout; got: {stdout:?}"
    );
    assert!(
        stderr.contains(PROBE),
        "event must fall back to stderr; got: {stderr:?}"
    );
    assert!(
        stderr.contains(&format!("log file {} is not writable", bad_path.display())),
        "fallback must warn the operator on stderr; got: {stderr:?}"
    );
    assert!(!bad_path.exists(), "no file may appear at the bad path");
}
