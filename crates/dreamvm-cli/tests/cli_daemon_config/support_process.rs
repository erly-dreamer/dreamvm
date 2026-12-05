//! The bounded-process runner every differential shares must behave on real
//! children: drain pipes while the child runs, reap its whole process group,
//! and report a deadline as a deadline.

use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::run_bounded;

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[test]
fn a_child_writing_more_than_a_pipe_buffer_finishes_with_every_byte() {
    // One child, both pipes over their buffers at once: stdout then stderr.
    // A runner that drains only one stream would wedge the other.
    let run = run_bounded(
        sh("head -c 1048576 /dev/zero; head -c 1048576 /dev/zero 1>&2"),
        Duration::from_secs(10),
    );

    assert!(!run.timed_out, "a chatty child is not a slow child");
    assert_eq!(run.code(), 0);
    assert_eq!(run.stdout.len(), 1 << 20);
    assert_eq!(run.stderr.len(), 1 << 20);
    // Every byte drained, not just the right number of them.
    assert!(run.stdout.bytes().all(|b| b == 0));
    assert!(run.stderr.bytes().all(|b| b == 0));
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
