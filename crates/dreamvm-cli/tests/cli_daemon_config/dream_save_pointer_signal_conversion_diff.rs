//! Differential for selective-receive save-pointer behaviour when a signal is
//! converted into a message mid-scan, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! A `receive` with a selective pattern scans the mailbox from the front; when
//! nothing matches it saves a marker past the messages it examined and blocks.
//! When a new message arrives it resumes from that marker rather than
//! rescanning the skipped messages. Several BEAM signals are not messages until
//! they reach the receiver, where they are *converted into messages* appended
//! to the mailbox: a monitor firing becomes a `'DOWN'` message, and (when the
//! process traps exits) an exit signal becomes an `{'EXIT', _, _}` message.
//!
//! This probe pins down the interaction between those conversions and the
//! save-pointer:
//!
//! - **DOWN converted mid-scan**: with `junk1, junk2` already queued and not
//!   matching, a selective `receive {'DOWN', Ref, ...}` skips both, blocks, and
//!   then matches the `'DOWN'` once the monitored process exits and its signal
//!   is converted into a message. The exit reason must be delivered intact.
//! - **skipped messages remain, in order**: after the selective receive
//!   consumed the DOWN from behind the save-pointer, `junk1` then `junk2` are
//!   still in the mailbox in their original order -- the next receive starts
//!   scanning from the front again (the save-pointer is per-receive).
//! - **EXIT converted mid-scan**: the same behaviour for a trapped exit signal
//!   converted into an `{'EXIT', _, _}` message, with a non-matching ordinary
//!   message left untouched ahead of it.
//!
//! The probe asserts the delivered reason and which messages remain queued,
//! never a wall-clock duration. Each monitored/linked child waits briefly so
//! the parent's selective receive is already blocked when the signal converts,
//! exercising the resume-from-save-pointer path rather than a pre-queued match.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Two conversion cases run sequentially in one process. Each preloads the
/// mailbox with a non-matching message, arms a signal source that fires after
/// the selective receive is already blocked, then asserts the converted
/// message is received and the skipped message survives in order. `flush/0`
/// resets the mailbox between cases.
const SAVE_POINTER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% A monitor DOWN converted to a message behind two skipped junk messages.
    flush(),
    Self ! junk1,
    Self ! junk2,
    P = spawn(fun() -> receive after 50 -> ok end, exit(reason1) end),
    Ref = monitor(process, P),
    Down = receive {'DOWN', Ref, process, _, R} -> R after 5000 -> timeout end,
    J1 = receive junk1 -> ok after 0 -> missing end,
    J2 = receive junk2 -> ok after 0 -> missing end,
    io:format("savep_down|~p~n", [Down]),
    io:format("savep_junk_remains|~p|~p~n", [J1, J2]),

    %% A trapped exit signal converted to an {'EXIT', _, _} message behind one
    %% skipped ordinary message.
    flush(),
    process_flag(trap_exit, true),
    Self ! ordinary_a,
    L = spawn_link(fun() -> receive after 50 -> ok end, exit(reason2) end),
    Exit = receive {'EXIT', L, R2} -> R2 after 5000 -> timeout end,
    A = receive ordinary_a -> ok after 0 -> missing end,
    io:format("savep_exit|~p~n", [Exit]),
    io:format("savep_ordinary_remains|~p~n", [A]),
    halt(0).

flush() -> receive _ -> flush() after 0 -> ok end.
"#;

/// Save-pointer behaviour across signal-to-message conversion -- a `'DOWN'` or
/// trapped `{'EXIT', _, _}` converted into a message while a selective receive
/// is blocked behind skipped non-matching messages, and those skipped messages
/// surviving in order -- must match the pinned OTP.
#[test]
fn save_pointer_signal_conversion_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script =
        support::executable_tempfile("save-pointer-signal", ".escript", SAVE_POINTER_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the full battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "savep_down|reason1",
            "savep_junk_remains|ok|ok",
            "savep_exit|reason2",
            "savep_ordinary_remains|ok",
        ],
        "sanity: pinned OTP save-pointer baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM save-pointer signal-conversion behaviour diverged from the pinned OTP",
    );
}
