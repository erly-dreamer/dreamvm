//! Public `max_heap_size` mailbox-accounting differential.
//!
//! OTP counts an on-heap message queue once in young usage
//! (`erl_gc.c::young_gen_usage`) and then adds the prospective new heap
//! block in the max-heap check itself, so a parked receiver dies at an
//! explicit collection once roughly TWICE its queued words exceed the limit,
//! while an off-heap queue stays outside the limit entirely. The committed
//! real BEAM fixture pins that observable kill threshold against the shipped
//! `unsafe-arena` default: its middle probe (6000 queued words, 8192-word
//! limit) is killed by C BEAM and by DREAM's usage-plus-walk charge, and
//! would survive under a usage-only ("count once, charge once") model.

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "{alive,killed,alive}";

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
        .expect("spawn max-heap mailbox probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll max-heap mailbox probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let output = child
        .wait_with_output()
        .expect("collect max-heap mailbox probe");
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
            eprintln!("SKIP: max-heap mailbox differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("max-heap mailbox oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("max-heap mailbox oracle must be C BEAM");
    Some(otp)
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            "io:format(\"~0p~n\", [max_heap_size_mailbox_accounting:run()]), halt(0).",
        ]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("max_heap_size_mailbox_accounting:run/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &Run, engine: &str) {
    assert!(
        !run.timed_out,
        "{engine} max-heap mailbox probe exceeded {WALL:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
    assert!(
        run.status.success(),
        "{engine} max-heap mailbox probe failed: {:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        compact_term(&run.stdout),
        EXPECTED,
        "{engine} max-heap mailbox accounting drifted\nstderr:\n{}",
        run.stderr
    );
}

#[test]
fn dream_on_heap_mailbox_kill_threshold_matches_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("max_heap_size_mailbox_accounting");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = run_bounded(otp_command(&otp, fixture_dir));
    assert_run(&oracle, "C BEAM");

    let dream = run_bounded(dream_command(&otp, &fixture));
    assert_run(&dream, "DREAM");
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM max-heap mailbox accounting diverged from canonical C BEAM"
    );
}
