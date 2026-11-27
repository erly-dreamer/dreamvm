//! Differential: BIF timers end with their destination process, DREAM vs
//! pinned OTP.
//!
//! `setup_bif_timer` (`erl_hl_timer.c`) links a timer addressed to a local pid
//! to that process, and `erts_cancel_bif_timers` cancels every linked timer
//! when the process exits; a pid that is not alive when the timer is created
//! gets a reference to a timer that is already gone. A timer addressed to a
//! registered name is not linked and resolves the name when it fires. The
//! committed `bif_timer_dest_exit` probe compares `erlang:read_timer/1` and
//! `erlang:cancel_timer/1` for `send_after` and `start_timer` timers after the
//! destination is killed, returns, crashes, or takes an exit signal; with an
//! absolute time; for an already dead pid; for timers a process arms to itself;
//! after the creating process (not the destination) exits; for a suspended
//! destination; for a registered name re-registered to a new process; and the
//! `badarg` for a remote pid.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

#[test]
fn bif_timers_end_with_their_destination_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("bif-timer-dest-exit");
    std::fs::write(
        dir.join("bif_timer_dest_exit.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("bif_timer_dest_exit"),
    )
    .expect("stage fixture");
    support::assert_erl_eval_matches_otp(
        "BIF timers after destination exit",
        &otp_root,
        &dir,
        &[],
        "[io:format(\"~s -> ~0p~n\", [K, V]) || {K, V} <- bif_timer_dest_exit:probe()], halt(0).",
        &[],
        11,
    );
}
