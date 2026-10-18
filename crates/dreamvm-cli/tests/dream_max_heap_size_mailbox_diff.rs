//! Public `max_heap_size` mailbox-accounting differential.
//!
//! OTP counts an on-heap message queue once in young usage
//! (`erl_gc.c::young_gen_usage`) and then adds the prospective new heap
//! block in the max-heap check itself, so a parked receiver dies at an
//! explicit collection once roughly TWICE its queued words exceed the limit,
//! while an off-heap queue stays outside the limit entirely. The committed
//! real BEAM fixture pins that observable kill threshold against the production
//! heap: its middle probe (6000 queued words, 8192-word
//! limit) is killed by C BEAM and by DREAM's usage-plus-walk charge, and
//! would survive under a usage-only ("count once, charge once") model.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "{alive,killed,alive}";

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path, entry: &str) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    let schedulers = if entry == "shared_nonliteral_cross_home" {
        "2:2"
    } else {
        "1:1"
    };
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
            "io:format(\"~0p~n\", [max_heap_size_mailbox_accounting:{entry}()]), halt(0)."
        ));
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, entry: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    if entry == "shared_nonliteral_cross_home" {
        command
            .args([
                "erl",
                "+S",
                "2:2",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-pz",
            ])
            .arg(fixture.parent().expect("fixture has a parent directory"))
            .arg("-eval")
            .arg(format!(
                "io:format(\"~0p~n\", [max_heap_size_mailbox_accounting:{entry}()]), halt(0)."
            ));
    } else {
        command
            .arg("run")
            .arg(fixture)
            .arg(format!("max_heap_size_mailbox_accounting:{entry}/0"));
    }
    command
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &support::Run, engine: &str, expected: &str) {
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
        expected,
        "{engine} max-heap mailbox accounting drifted\nstderr:\n{}",
        run.stderr
    );
}

#[test]
fn dream_on_heap_mailbox_kill_threshold_matches_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("max_heap_size_mailbox_accounting");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = support::run_bounded(otp_command(&otp, fixture_dir, "run"), WALL);
    assert_run(&oracle, "C BEAM", EXPECTED);

    let dream = support::run_bounded(dream_command(&otp, &fixture, "run"), WALL);
    assert_run(&dream, "DREAM", EXPECTED);
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM max-heap mailbox accounting diverged from canonical C BEAM"
    );
}

#[test]
fn incoming_nonliteral_shared_child_is_copied_on_every_edge() {
    compare_shared_child("shared_nonliteral");
}

#[test]
fn incoming_nonliteral_cross_home_child_is_copied_on_every_edge() {
    compare_shared_child("shared_nonliteral_cross_home");
}

fn compare_shared_child(entry: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("shared-mailbox-child");
    let fixture = directory.join("max_heap_size_mailbox_accounting.beam");
    std::fs::write(
        &fixture,
        dreamvm_test_fixtures::fixture_bytes("max_heap_size_mailbox_accounting"),
    )
    .expect("stage only the committed mailbox probe");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let expected = "{{true,43},{false,43,true,[1,2,3,4,5,6,7,8,9,10],[1,2,3,4,5,6,7,8,9,10]}}";
    let oracle = support::run_bounded(otp_command(&otp, fixture_dir, entry), WALL);
    assert_run(&oracle, "C BEAM", expected);
    let dream = support::run_bounded(dream_command(&otp, &fixture, entry), WALL);
    assert_run(&dream, "DREAM", expected);
    assert_eq!(compact_term(&dream.stdout), compact_term(&oracle.stdout));
}
