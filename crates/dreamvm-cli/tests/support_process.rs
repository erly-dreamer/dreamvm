//! The bounded-process runner every differential shares must behave on real
//! children: drain pipes while the child runs, reap its whole process group,
//! and report a deadline as a deadline.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
    elapsed: Duration,
}

impl Run {
    fn code(&self) -> i32 {
        self.code
    }
}

// Verbatim shape of the per-file runner the fleet copied (undrained pipes,
// direct-child kill only), kept here until the shared runner replaces it so the
// tests below can be seen failing against the defect they pin.
fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
        elapsed: start.elapsed(),
    }
}

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[test]
fn a_child_writing_more_than_a_pipe_buffer_finishes_with_every_byte() {
    let run = run_bounded(sh("head -c 1048576 /dev/zero"), Duration::from_secs(10));

    assert!(!run.timed_out, "a chatty child is not a slow child");
    assert_eq!(run.code(), 0);
    assert_eq!(run.stdout.len(), 1 << 20);
}

#[test]
fn a_background_grandchild_does_not_hold_the_runner_after_the_child_exits() {
    let run = run_bounded(sh("(sleep 30) & exit 0"), Duration::from_secs(10));

    assert_eq!(run.code(), 0);
    assert!(
        run.elapsed < Duration::from_secs(5),
        "returned after {:?}, which is the grandchild's lifetime, not the child's",
        run.elapsed
    );
}

#[test]
fn a_child_past_its_wall_is_killed_and_reported_as_timed_out() {
    let run = run_bounded(sh("sleep 60"), Duration::from_millis(200));

    assert!(run.timed_out);
    assert_eq!(run.code(), -1);
    assert!(run.stderr.is_empty());
}

#[test]
fn the_exit_code_of_a_finished_child_is_reported() {
    let run = run_bounded(sh("exit 7"), Duration::from_secs(10));

    assert!(!run.timed_out);
    assert_eq!(run.code(), 7);
}
