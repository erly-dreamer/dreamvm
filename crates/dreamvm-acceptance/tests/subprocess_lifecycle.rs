//! Lifecycle regressions for bounded acceptance-test subprocesses.

mod harness;

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use harness::run_command_with_input;

const MARKER_ENV: &str = "DREAM_ACCEPTANCE_TIMEOUT_MARKER";

#[test]
fn timed_out_child_would_write_marker_if_left_running() {
    let Some(marker) = std::env::var_os(MARKER_ENV) else {
        return;
    };
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(marker, b"child survived timeout").expect("write timeout marker");
}

#[test]
fn timed_out_command_is_killed_and_reaped_before_returning() {
    let marker = timeout_marker();
    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .args([
            "--exact",
            "timed_out_child_would_write_marker_if_left_running",
        ])
        .env(MARKER_ENV, &marker);

    assert!(
        run_command_with_input(command, &[], Duration::from_millis(50)).is_none(),
        "the deliberately slow child must hit the timeout"
    );

    std::thread::sleep(Duration::from_millis(600));
    assert!(
        !marker.exists(),
        "a timed-out child survived long enough to write its marker"
    );
}

fn timeout_marker() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "dream-acceptance-timeout-{}-{nonce}",
        std::process::id()
    ))
}
