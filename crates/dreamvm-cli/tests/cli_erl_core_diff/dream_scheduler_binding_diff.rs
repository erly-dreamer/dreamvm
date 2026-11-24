//! Differential: binding processes to schedulers, DREAM vs pinned OTP.
//!
//! `process_flag(scheduler, N)` (`bif.c`) binds the caller to scheduler `N` and
//! moves it there before the call returns, so `erlang:system_info(scheduler_id)`
//! then reports `N`; `0` unbinds, and the reply is the previous binding.
//! `{scheduler, N}` in `spawn_opt` and `spawn_request` (`erts_parse_spawn_opts`,
//! `erl_process.c`) starts the child bound to `N`. Both accept a small integer
//! from 0 to the number of schedulers. The committed `scheduler_binding` probe
//! compares, with four schedulers online:
//!
//! - the bind, rebind and unbind replies and the scheduler the caller runs on;
//! - the `badarg` verdicts of both;
//! - a receiver moving across all four schedulers every 100 messages while a
//!   sender on another scheduler streams to it: every message arrives once and
//!   in order, and the sender's `DOWN` after the last;
//! - a registered name, an alias, a `send_after` timer, `is_process_alive/1`,
//!   an exit signal and a monitor reaching a process after it moved;
//!
//! and with two:
//!
//! - `spawn_request` binding, and its `{Tag, Ref, error, badopt}` reply for a
//!   bad option in each reply mode;
//! - a bound child not running while its scheduler is offline, then running
//!   there once it is back online.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

fn code_dir() -> support::TempDir {
    let dir = tempdir("scheduler-binding");
    std::fs::write(
        dir.join("scheduler_binding.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("scheduler_binding"),
    )
    .expect("stage fixture");
    dir
}

#[test]
fn binding_and_signals_across_moves_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    support::assert_erl_eval_matches_otp(
        "scheduler binding",
        &otp_root,
        &code_dir(),
        &["+S", "4:4"],
        "[io:format(\"~s -> ~0p~n\", [K, V]) || {K, V} <- scheduler_binding:probe()], halt(0).",
        &[],
        12,
    );
}

#[test]
fn spawn_requests_and_offline_schedulers_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    support::assert_erl_eval_matches_otp(
        "scheduler binding: spawn_request and offline schedulers",
        &otp_root,
        &code_dir(),
        &["+S", "2:2"],
        "[io:format(\"~s -> ~0p~n\", [K, V]) || {K, V} <- scheduler_binding:requests_and_offline()], \
         halt(0).",
        &[],
        8,
    );
}
