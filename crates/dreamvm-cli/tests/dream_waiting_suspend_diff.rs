//! Public parked-receive suspension differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture parks a worker in an unbounded receive,
//! takes two suspend holds from one process, and sends ordered messages plus a
//! monitor DOWN while the worker is held. Both engines must report
//! `suspended`, complete an owner-side system GC without running worker code,
//! and consume the mailbox only after the final matching resume. The worker
//! carries a live heap payload across the under-hold collection, so the final
//! report also proves the parked root inventory kept it intact. A second
//! suspended worker proves that an untrappable exit terminates immediately and
//! publishes its monitor DOWN without resuming BEAM code.

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "{waiting,suspended,suspended,held,true,suspended,held,suspended,held,\
                        [one,{down,killed},two,{payload,[1,2,3,4,5],[a,{b,c}]}],\
                        normal,waiting,suspended,killed,false}";

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parked-receive suspension probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll suspension probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let output = child.wait_with_output().expect("collect suspension probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: parked-receive suspension differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("parked-receive suspension oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("parked-receive suspension oracle must be C BEAM");
    Some(otp)
}

fn otp_command(
    otp: &OtpInstallation,
    fixture_dir: &Path,
    entry: &str,
    schedulers: &str,
) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args([
            "+S",
            schedulers,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-pz",
        ])
        .arg(fixture_dir)
        .arg("-eval")
        .arg(format!(
            "io:format(\"~0p~n\", [waiting_suspend:{entry}()]), halt(0)."
        ));
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, schedulers: &str, entry: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg(format!("waiting_suspend:{entry}/0"))
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", schedulers)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &Run, engine: &str, expected: &str) {
    assert!(
        !run.timed_out,
        "{engine} parked-receive suspension probe exceeded {WALL:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
    assert!(
        run.status.success(),
        "{engine} parked-receive suspension probe failed: {:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        compact_term(&run.stdout),
        expected,
        "{engine} parked-receive suspension contract drifted"
    );
}

#[test]
fn parked_receive_suspend_matches_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("waiting_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = run_bounded(otp_command(&otp, fixture_dir, "run", "1:1"));
    assert_run(&oracle, "C BEAM", EXPECTED);

    for schedulers in ["1", "2"] {
        let dream = run_bounded(dream_command(&otp, &fixture, schedulers, "run"));
        let engine = format!("DREAM with {schedulers} schedulers");
        assert_run(&dream, &engine, EXPECTED);
        assert_eq!(
            compact_term(&dream.stdout),
            compact_term(&oracle.stdout),
            "{engine} parked-receive suspension diverged from canonical C BEAM"
        );
    }
}

#[test]
fn suspended_recipient_timer_refs_match_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("waiting_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let expected = "{true,true,true,true,true,suspended,true,true,delivered,true,delivered}";
    let oracle = run_bounded(otp_command(&otp, fixture_dir, "timer_refs_run", "1:1"));
    assert_run(&oracle, "C BEAM timer refs", expected);
    for schedulers in ["1", "2"] {
        let dream = run_bounded(dream_command(&otp, &fixture, schedulers, "timer_refs_run"));
        assert_run(
            &dream,
            &format!("DREAM timer refs with {schedulers} schedulers"),
            expected,
        );
    }
}

#[test]
fn suspended_receive_remaining_duration_matches_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("waiting_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let expected =
        "{{held,suspended,continued,true,normal},{held,suspended,continued,true,normal}}";
    let oracle = run_bounded(otp_command(&otp, fixture_dir, "remaining_timer_run", "1:1"));
    assert_run(&oracle, "C BEAM remaining receive", expected);
    for schedulers in ["1", "2"] {
        let dream = run_bounded(dream_command(
            &otp,
            &fixture,
            schedulers,
            "remaining_timer_run",
        ));
        assert_run(
            &dream,
            &format!("DREAM remaining receive with {schedulers} schedulers"),
            expected,
        );
    }
}

#[test]
fn moved_recipient_timer_refs_match_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("waiting_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let expected = "{true,true,true,true,delivered,true,true}";
    let oracle = run_bounded(otp_command(&otp, fixture_dir, "moved_timer_run", "2:2"));
    assert_run(&oracle, "C BEAM moved recipient", expected);
    for schedulers in ["1", "2"] {
        let dream = run_bounded(dream_command(&otp, &fixture, schedulers, "moved_timer_run"));
        assert_run(
            &dream,
            &format!("DREAM moved recipient with {schedulers} schedulers"),
            expected,
        );
    }
}
