//! Differential coverage for `code:purge/1` after `code:delete/1`.
//!
//! `code:delete/1` moves current code to the old generation. A subsequent
//! `code:purge/1` frees it and reports whether a lingering process had to be
//! killed. This test loads the committed `arith` fixture, runs the same
//! expression on the pinned OTP release and DREAM, and checks both the result
//! and the fact that the call returns.
//!
//! The probe is run via `erl -eval`, so the `code:purge/1` call reaches the
//! interpreter through `erl_eval` and `erlang:apply/3`, rather than a compiled
//! `call_ext`. That distinction matters because the apply continuation resumes
//! at a different instruction after the purge scan completes.

use std::path::Path;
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

/// Load `arith`, delete it, then purge it. Emits one `RESULT:` line
/// carrying the `code:purge/1` return value. The bounded process also verifies
/// that the call returns instead of wedging the VM.
fn probe_eval(dir: &Path) -> String {
    format!(
        "true = code:add_patha(\"{dir}\"), \
         {{module, arith}} = code:ensure_loaded(arith), \
         42 = arith:add(20, 22), \
         true = code:delete(arith), \
         Purged = code:purge(arith), \
         io:format(\"RESULT: purge=~p~n\", [Purged]), \
         halt().",
        dir = dir.to_string_lossy(),
    )
}

fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

#[test]
fn code_purge_after_delete_returns_like_otp() {
    let otp_root = mise_otp_root()
        .expect("the pinned OTP release is required; run `mise install` or set DREAM_OTP_ROOT");
    let fixture = dreamvm_test_fixtures::fixture_path("arith");
    let dir = fixture.parent().expect("arith fixture must have a parent");

    let eval = probe_eval(dir);

    // Reference: pinned OTP. `code:purge/1` after a delete on a freshly-loaded
    // module (no lingering process in the old code) returns `false`.
    let mut sys = Command::new(otp_bin(&otp_root, "erl"));
    sys.arg("-noshell").arg("-eval").arg(&eval);
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP erl timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(reference.code, 0, "OTP erl stderr:\n{}", reference.stderr);

    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });
    assert_eq!(
        ref_line, "RESULT: purge=false",
        "unexpected OTP code:purge contract"
    );

    // The bounded DREAM run also checks that the purge call does not wedge the
    // scheduler.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(&eval)
        .env("DREAM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "DREAM hung on code:purge after code:delete (the liveness defect); stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm erl stderr:\n{}", actual.stderr);

    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });
    assert_eq!(
        dream_line, ref_line,
        "DREAM code:purge-after-delete diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
