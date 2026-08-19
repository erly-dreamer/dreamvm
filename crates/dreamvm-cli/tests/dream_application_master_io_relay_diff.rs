//! Differential parity for io relayed through an application's group leader.
//!
//! Every process started under an OTP application has that application's
//! `application_master` as its group leader, so its `io:format/2` sends an
//! `{io_request, ...}` and blocks for the `{io_reply, ...}`. The master does not
//! write the bytes itself: `application_master:init/3` resolves
//! `group_leader() == whereis(init)` exactly once, at its own start, recording
//! the atom `init` when that holds and the raw group-leader pid when it does
//! not. `relay_to_group_leader/2` then forwards every later io_request to what
//! it recorded, and only the atom form is re-read as `whereis(user)` per
//! request (`lib/kernel/src/application_master.erl`, OTP 29.0.5).
//!
//! That makes a boot-order fact observable from ordinary application code. When
//! `init` is not yet registered as the masters start, each records a pid; if
//! that pid is a transient boot driver, every later io_request is delivered to a
//! dead process and the caller parks forever on an otherwise idle VM.
//!
//! The probe runs unmodified on the pinned OTP and on DREAM and the two outputs
//! are compared, so the expectation is OTP's behaviour rather than a constant
//! written into this file.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

/// Take the group leader of a process the `kernel` application started
/// (`kernel_sup`), which is `kernel`'s `application_master`, then exercise both
/// halves of the relay from processes that adopt it as their own group leader:
///
///   * the raw protocol round trip an io_server client performs, which answers
///     `ok` or -- when the master relays into a dead process -- `no_io_reply`;
///   * `io:format/2`, which has no timeout of its own, so its outcome is `ok` or
///     `parked`.
///
/// `master_alive` is reported too, because the interesting failure is a LIVE
/// master relaying to somewhere dead; a dead master would be a different bug.
const RELAY_PROBE: &str = concat!(
    "{group_leader, Master} = process_info(whereis(kernel_sup), group_leader), ",
    "Self = self(), ",
    "spawn(fun() -> ",
    "true = group_leader(Master, self()), ",
    "Ref = make_ref(), ",
    "Master ! {io_request, self(), Ref, {put_chars, unicode, <<\"APPIO_RAW\\n\">>}}, ",
    "Self ! {raw, receive {io_reply, Ref, R} -> R after 4000 -> no_io_reply end} ",
    "end), ",
    "spawn(fun() -> ",
    "true = group_leader(Master, self()), ",
    "Self ! {fmt, io:format(\"APPIO_FMT~n\", [])} ",
    "end), ",
    "Raw = receive {raw, A} -> A after 6000 -> parked end, ",
    "Fmt = receive {fmt, B} -> B after 6000 -> parked end, ",
    "io:format(\"PROBE master_alive=~p raw=~p fmt=~p~n\", ",
    "[is_process_alive(Master), Raw, Fmt]), ",
    "halt(0)."
);

/// Reduce a run to the facts under test: the probe verdict line and whether each
/// relayed write reached stdout. Ordering between the two writers is a genuine
/// race on both engines, so it is deliberately not part of the comparison.
fn observations(stdout: &str) -> (String, bool, bool) {
    let verdict = stdout
        .lines()
        .find(|line| line.starts_with("PROBE "))
        .unwrap_or("<no verdict line>")
        .to_owned();
    (
        verdict,
        stdout.contains("APPIO_RAW"),
        stdout.contains("APPIO_FMT"),
    )
}

#[test]
fn application_master_io_relay_answers_on_both_otp_and_dream() {
    let Some(otp_root) = mise_otp_root() else {
        panic!("requires the mise-pinned OTP 29.0.5 (run `mise install`)");
    };

    let otp = Command::new(otp_root.join("bin/erl"))
        .args(["-noshell", "-eval", RELAY_PROBE])
        .output()
        .expect("run the pinned OTP probe");
    let dream = Command::new(dream_bin())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "-eval", RELAY_PROBE])
        .output()
        .expect("run the DREAM probe");

    let otp_stdout = String::from_utf8_lossy(&otp.stdout).into_owned();
    let dream_stdout = String::from_utf8_lossy(&dream.stdout).into_owned();
    let report = format!(
        "OTP stdout:\n{otp_stdout}\nOTP stderr:\n{}\nDREAM stdout:\n{dream_stdout}\n\
         DREAM stderr:\n{}",
        String::from_utf8_lossy(&otp.stderr),
        String::from_utf8_lossy(&dream.stderr),
    );

    assert!(
        otp.status.success() && dream.status.success(),
        "both engines must exit cleanly (OTP {}, DREAM {})\n{report}",
        otp.status,
        dream.status
    );

    // The oracle: OTP must answer both halves. If it ever does not, the probe is
    // wrong rather than DREAM, and the comparison below would happily agree.
    let otp_observed = observations(&otp_stdout);
    assert_eq!(
        otp_observed,
        (
            "PROBE master_alive=true raw=ok fmt=ok".to_owned(),
            true,
            true
        ),
        "pinned OTP must answer an io_request relayed through an application \
         master and write the bytes\n{report}"
    );

    assert_eq!(
        observations(&dream_stdout),
        otp_observed,
        "DREAM must answer an io_request relayed through an application master \
         exactly as OTP does. `raw=no_io_reply` / `fmt=parked` with no output \
         means the master resolved its group leader to a transient boot driver \
         rather than to `init` (application_master.erl relay_to_group_leader/2 \
         re-reads whereis(user) only for the atom `init`)\n{report}"
    );
}

/// Prove the master recorded the ATOM, not merely a live pid.
///
/// `relay_to_group_leader/2` re-reads `whereis(user)` per request only when
/// `application_master:init/3` recorded the atom `init`. So swapping `user` for
/// a fresh process after boot and watching an application's io arrive at the
/// NEW one separates "the master resolved to something alive" from "the master
/// resolved the way OTP's does". A fix that pointed every master at some
/// long-lived io_server would answer the request in the test above and fail
/// here.
const REREAD_PROBE: &str = concat!(
    "{group_leader, Master} = process_info(whereis(kernel_sup), group_leader), ",
    "Self = self(), ",
    "Fake = spawn(fun F() -> ",
    "receive {io_request, From, ReplyAs, _} -> ",
    "Self ! fake_saw_it, From ! {io_reply, ReplyAs, ok}, F() ",
    "end end), ",
    "true = unregister(user), ",
    "true = register(user, Fake), ",
    "spawn(fun() -> ",
    "true = group_leader(Master, self()), ",
    "Self ! {fmt, io:format(\"X~n\", [])} ",
    "end), ",
    "Fmt = receive {fmt, B} -> B after 5000 -> parked end, ",
    "Saw = receive fake_saw_it -> true after 0 -> false end, ",
    // `user` is the fake by now, so report through the host's stderr writer
    // rather than through the process being measured.
    "erlang:display({probe, Fmt, Saw}), ",
    "halt(0)."
);

#[test]
fn application_master_rereads_user_per_request_on_both_otp_and_dream() {
    let Some(otp_root) = mise_otp_root() else {
        panic!("requires the mise-pinned OTP 29.0.5 (run `mise install`)");
    };

    let otp = Command::new(otp_root.join("bin/erl"))
        .args(["-noshell", "-eval", REREAD_PROBE])
        .output()
        .expect("run the pinned OTP probe");
    let dream = Command::new(dream_bin())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "-eval", REREAD_PROBE])
        .output()
        .expect("run the DREAM probe");

    let verdict = |output: &std::process::Output| {
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        stdout
            .lines()
            .find(|line| line.starts_with("{probe,"))
            .unwrap_or("<no verdict line>")
            .to_owned()
    };
    let report = format!(
        "OTP stdout:\n{}\nOTP stderr:\n{}\nDREAM stdout:\n{}\nDREAM stderr:\n{}",
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr),
        String::from_utf8_lossy(&dream.stdout),
        String::from_utf8_lossy(&dream.stderr),
    );

    let otp_verdict = verdict(&otp);
    assert_eq!(
        otp_verdict, "{probe,ok,true}",
        "pinned OTP must relay an application master's io to the process that \
         holds `user` when the request arrives\n{report}"
    );
    assert_eq!(
        verdict(&dream),
        otp_verdict,
        "DREAM's application masters must record the atom `init` and re-read \
         `whereis(user)` per request, not cache a pid\n{report}"
    );
}
