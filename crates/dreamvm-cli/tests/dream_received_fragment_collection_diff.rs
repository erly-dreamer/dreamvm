//! A received message that outgrows the free heap is collected when the
//! receiver is next scheduled in, as on OTP.
//!
//! Each receiver holds a list in a 233-word heap block and takes one message of
//! ten references. The probe reads the receiver's heap from outside before the
//! message, after it is received, and after another message schedules the
//! receiver in. Where the copy went into a heap fragment, it stays there after
//! the receive, and the collection runs at the next schedule-in.

mod support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const PROBE: &str = "io:format(\"~w~n\", [received_fragment_collection:run()]), halt(0).";

#[test]
fn a_received_fragment_is_collected_at_the_next_schedule_in() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("received_fragment_collection");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command
                .arg("erl")
                .env("DREAM_OTP_ROOT", otp.root())
                .env("DREAM_LOG", "off")
                .env("RUST_LOG", "off");
            command
        } else {
            Command::new(otp.executable("erl").expect("pinned erl"))
        };
        command
            .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixture_dir)
            .args(["-eval", PROBE]);
        support::run_bounded(command, WALL)
    };
    let oracle = run(false);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "pinned probe: {}",
        oracle.combined()
    );
    let dream = run(true);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe: {}",
        dream.combined()
    );
    assert_eq!(dream.stdout, oracle.stdout, "{}", dream.combined());
}
