//! A process loading a module waits for the load's answer even when mail
//! arrives meanwhile, as on OTP.
//!
//! OTP's loading process waits for `code_server`'s reply in a receive that other
//! messages do not end (`code_server:call/1`). The probe loads a module whose
//! `on_load` function mails the loading process and then fails, then loads it
//! again with one that succeeds. Each load runs `on_load` once and returns its own
//! answer. While the second load's `on_load` runs, another process calls into the
//! module, which OTP's `error_handler` answers through `code_server` once `on_load`
//! succeeds; mail to that caller meanwhile stays queued.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);

#[test]
fn mail_from_on_load_leaves_the_loading_call_waiting_for_its_answer() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("code_load_caller_mail");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let target = dreamvm_test_support::fixtures::fixture_path("code_load_caller_mail_target");
    let probe = format!(
        "ok = logger:set_primary_config(level, none), \
         {{ok, Bin}} = file:read_file({:?}), \
         Answers = code_load_caller_mail:run(Bin), \
         io:format(\"~w ~w~n\", [Answers, Answers =:= code_load_caller_mail:expected()]), \
         halt(0).",
        target.to_str().expect("UTF-8 fixture path"),
    );
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command
                .arg("erl")
                .env("DREAMVM_OTP_ROOT", otp.root())
                .env("DREAMVM_LOG", "off")
                .env("RUST_LOG", "off");
            command
        } else {
            Command::new(otp.executable("erl").expect("pinned erl"))
        };
        command
            .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixture_dir)
            .args(["-eval", &probe]);
        support::run_bounded(command, WALL)
    };
    let oracle = run(false);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "pinned probe: {}",
        oracle.combined()
    );
    assert!(
        oracle.stdout.trim_end().ends_with(" true"),
        "pinned probe must report the expected answers: {}",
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
