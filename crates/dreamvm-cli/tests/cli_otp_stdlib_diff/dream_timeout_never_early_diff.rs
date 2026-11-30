//! Differential: a timeout never fires before its full time has passed.
//!
//! OTP rounds a relative timeout's deadline up to the next clock tick
//! (`get_timeout_pos` in `erl_hl_timer.c`), so `receive after`,
//! `erlang:send_after/3` and `erlang:start_timer/3` each wait at least their
//! timeout however far into a millisecond they are armed. The committed
//! `timeout_never_early` fixture arms each many times at spread-out moments and
//! counts the early fires. The probe exits non-zero unless every mechanism
//! reports none, and the comparison requires the pinned OTP to exit zero and
//! DREAM to match it.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

#[test]
fn timeouts_wait_their_full_time_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("timeout-never-early");
    std::fs::write(
        code_dir.join("timeout_never_early.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("timeout_never_early"),
    )
    .expect("stage fixture");
    support::assert_erl_eval_matches_otp(
        "timeouts never fire early",
        &otp_root,
        &code_dir,
        &[],
        "R = timeout_never_early:run(200), \
         [io:format(\"~s -> ~0p~n\", [K, V]) || {K, V} <- R], \
         halt(case lists:all(fun({_, Early}) -> Early =:= 0 end, R) of true -> 0; false -> 1 end).",
        &[],
        3,
    );
}
