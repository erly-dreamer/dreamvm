//! Differential coverage for delete-and-reload ordering within one scheduler
//! slot.
//!
//! One escript process stages generation 1 of `delete_reload_target`, loads it,
//! overwrites the code-path file with generation 2, deletes the current code,
//! and calls the module again without an intervening yield. This checks that
//! load/delete reconciliation preserves operation order: the last operation in
//! the slot wins, and the next call loads generation 2. The pinned OTP release
//! runs the same probe as the reference.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod support;

use support::{dream_bin, mise_otp_root, otp_bin};

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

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
    }
}

/// Load generation 1 from the code directory, overwrite it with generation 2,
/// delete the loaded code, and call again in the same escript process.
const PROBE: &str = r#"#!/usr/bin/env escript
main(_) ->
    Dir = "code",
    true = code:add_patha(Dir),
    {ok, B1} = file:read_file("v1.beam"),
    {ok, B2} = file:read_file("v2.beam"),
    ok = file:write_file(Dir ++ "/delete_reload_target.beam", B1),
    {module, delete_reload_target} = code:ensure_loaded(delete_reload_target),
    Before = delete_reload_target:version(),
    ok = file:write_file(Dir ++ "/delete_reload_target.beam", B2),
    true = code:delete(delete_reload_target),
    After = delete_reload_target:version(),
    io:format("RESULT: before=~p after=~p~n", [Before, After]),
    ok.
"#;

fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

#[test]
fn code_delete_same_slot_reload_dispatches_new_version_like_otp() {
    let otp_root = mise_otp_root()
        .expect("the pinned OTP release is required; run `mise install` or set DREAM_OTP_ROOT");

    let scratch = tempfile::tempdir().expect("create same-slot reload scratch directory");
    std::fs::create_dir_all(scratch.path().join("code")).expect("create code directory");
    std::fs::write(
        scratch.path().join("v1.beam"),
        dreamvm_test_fixtures::fixture_bytes("delete_reload_target"),
    )
    .expect("stage generation 1");
    std::fs::write(
        scratch.path().join("v2.beam"),
        dreamvm_test_fixtures::fixture_bytes("delete_reload_target_v2"),
    )
    .expect("stage generation 2");
    std::fs::write(scratch.path().join("probe.escript"), PROBE).expect("write probe");

    // Reference: pinned OTP. The post-delete call reloads v2 from the path.
    let mut sys = Command::new(otp_bin(&otp_root, "escript"));
    sys.arg("probe.escript").current_dir(scratch.path());
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP escript timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(
        reference.code, 0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );
    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });
    assert_eq!(
        ref_line, "RESULT: before=1 after=2",
        "unexpected OTP delete+same-slot-reload sequence"
    );

    // DREAM.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("escript")
        .arg("probe.escript")
        .current_dir(scratch.path())
        .env("DREAM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "DREAM escript timed out; stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm escript stderr:\n{}", actual.stderr);
    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });

    assert_eq!(
        dream_line, ref_line,
        "DREAM same-slot code:delete + auto-reload diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
