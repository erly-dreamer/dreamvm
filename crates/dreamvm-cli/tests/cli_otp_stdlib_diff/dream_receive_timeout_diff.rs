//! Differential for `receive ... after` timeout semantics, DREAM vs OTP
//! 29.0.5.
//!
//! ## What this guards
//!
//! The `after` clause of a `receive` is a load-bearing corner of BEAM
//! semantics with several distinct behaviours, all of which DREAM must match:
//!
//! - **`after 0`** is a *poll*, not a wait: with no matching message it fires
//!   the timeout branch immediately; with a matching message already queued it
//!   takes the message instead.
//! - **`after N`** (finite): with no message it eventually fires the timeout
//!   branch; with a matching message queued it delivers the message without
//!   waiting.
//! - **no `after`** (infinite): delivers a queued matching message.
//! - **selective receive semantics** compose with `after 0`: a *non-matching*
//!   message in the mailbox does not satisfy the pattern, so `after 0` still
//!   fires -- and the non-matching message stays in the mailbox. With several
//!   messages queued, the clause matches the first that fits the pattern and
//!   leaves the rest.
//!
//! The probe asserts *which branch fired* (`timeout` vs the delivered value)
//! and the post-conditions on the mailbox -- never a wall-clock duration -- so
//! a saturated box that takes longer than `N` to fire still asserts the same
//! `timeout` outcome. `flush/0` drains the mailbox between cases so each starts
//! from a known state.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Each case sets up a known mailbox (via `flush/0` + explicit self-sends) and
/// records which `receive` branch fired. The two "remains" cases prove the
/// selective-receive left the unmatched message in place.
const RECV_TIMEOUT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    flush(),
    emit("after0_empty", receive hello -> hello after 0 -> timeout end),
    flush(), self() ! hello,
    emit("after0_present", receive hello -> hello after 0 -> timeout end),
    flush(),
    emit("after_n_empty", receive hello -> hello after 50 -> timeout end),
    flush(), self() ! world,
    emit("after_n_present", receive world -> world after 50 -> timeout end),
    flush(), self() ! deliver,
    emit("infinite_present", receive deliver -> deliver end),
    flush(), self() ! other,
    emit("after0_nomatch", receive hello -> hello after 0 -> timeout end),
    emit("after0_nomatch_remains", receive other -> still_there after 0 -> gone end),
    flush(), self() ! a, self() ! b,
    emit("after0_selective_b", receive b -> b after 0 -> timeout end),
    emit("after0_selective_a_remains", receive a -> a after 0 -> timeout end),
    halt(0).

emit(Tag, V) -> io:format("~s|~p~n", [Tag, V]).
flush() -> receive _ -> flush() after 0 -> ok end.
"#;

/// `receive ... after` timeout semantics -- `after 0` poll, finite `after N`,
/// infinite receive, and selective-receive interaction with a non-matching
/// mailbox -- must match the pinned OTP on which branch fires and what remains
/// queued.
#[test]
fn receive_timeout_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("receive-timeout", ".escript", RECV_TIMEOUT_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the full battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "after0_empty|timeout",
            "after0_present|hello",
            "after_n_empty|timeout",
            "after_n_present|world",
            "infinite_present|deliver",
            "after0_nomatch|timeout",
            "after0_nomatch_remains|still_there",
            "after0_selective_b|b",
            "after0_selective_a_remains|a",
        ],
        "sanity: pinned OTP receive-timeout baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM receive-after timeout semantics diverged from the pinned OTP",
    );
}
