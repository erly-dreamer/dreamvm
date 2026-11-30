//! Differential for process monitors and DOWN-vs-reply ordering, DREAM vs OTP
//! 29.0.5.
//!
//! ## What this guards
//!
//! `monitor/2` + the `'DOWN'` signal underpin every synchronous OTP call
//! (`gen_server:call` monitors the callee so a dead server surfaces as an exit
//! rather than an infinite block). This probe pins down four monitor
//! behaviours whose *ordering and reason* must match BEAM exactly:
//!
//! - **DOWN before reply**: a monitored callee that `exit(boom)`s before
//!   replying delivers `{'DOWN', Ref, process, _, boom}` -- and no phantom
//!   reply. This is the failure path `gen_server:call` relies on.
//! - **reply then DOWN**: a callee that replies *then* exits `normal` delivers
//!   the reply first and the DOWN second. Erlang guarantees signal order
//!   between a pair of processes, so the message the callee sent before dying
//!   precedes the exit-triggered DOWN. Monitors report `normal` exits (unlike
//!   links), so both arrive.
//! - **first exit**: monitoring a live process that then finishes yields
//!   `{'DOWN', _, _, _, normal}`.
//! - **monitor already-dead**: monitoring a pid known to be dead yields an
//!   *immediate* `{'DOWN', _, _, _, noproc}`.
//!
//! Every pid in a DOWN tuple is matched with `_` and never printed, so the
//! assertion is on reason and order, not incidental identity.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Four monitor scenarios run sequentially in one process. `collect/1` folds a
/// received reply-or-DOWN into a tagged tuple so the two-message ordering case
/// can be asserted positionally.
const MONITOR_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% Callee dies before replying: monitor delivers DOWN, no reply.
    S1 = spawn(fun() -> receive {req, _F, _R} -> exit(boom) end end),
    M1 = monitor(process, S1),
    S1 ! {req, Self, M1},
    R1 = receive
             {reply, M1, V} -> {reply, V};
             {'DOWN', M1, process, _P, Reason} -> {down, Reason}
         after 5000 -> timeout end,
    io:format("down_before_reply|~p~n", [R1]),

    %% Callee replies, then exits normal: reply precedes DOWN.
    S2 = spawn(fun() -> receive {req, F, R} -> F ! {reply, R, ok}, exit(normal) end end),
    M2 = monitor(process, S2),
    S2 ! {req, Self, M2},
    A1 = collect(M2),
    A2 = collect(M2),
    io:format("reply_then_down|~p|~p~n", [A1, A2]),

    %% Live process that finishes: DOWN reason normal. Keep D blocked until
    %% after monitor/2: OTP's monitor request and the later finish message are
    %% signals from the same sender to D, so OTP's signal-ordering guarantee
    %% makes the monitor observable before D is allowed to exit
    %% (erts/preloaded/src/erlang.erl, monitor/2 documentation).
    D = spawn(fun() -> receive finish -> ok end end),
    MD1 = monitor(process, D),
    D ! finish,
    RD1 = receive {'DOWN', MD1, process, _, Rn} -> Rn after 5000 -> timeout end,
    io:format("first_exit|~p~n", [RD1]),

    %% Re-monitor the now-dead pid: immediate DOWN with noproc.
    MD2 = monitor(process, D),
    RD2 = receive {'DOWN', MD2, process, _, Rz} -> Rz after 5000 -> timeout end,
    io:format("monitor_dead|~p~n", [RD2]),
    halt(0).

collect(M) ->
    receive
        {reply, M, V} -> {reply, V};
        {'DOWN', M, process, _, Rn} -> {down, Rn}
    after 5000 -> timeout end.
"#;

/// Monitor DOWN reasons and DOWN-vs-reply ordering must match the pinned OTP: a
/// callee dying before replying surfaces as a DOWN with the exit reason (no
/// phantom reply), a reply sent before a normal exit precedes the DOWN, and
/// monitoring a dead pid yields an immediate `noproc`.
#[test]
fn monitor_down_before_reply_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script =
        support::executable_tempfile("monitor-down-before-reply", ".escript", MONITOR_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the monitor battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "down_before_reply|{down,boom}",
            "reply_then_down|{reply,ok}|{down,normal}",
            "first_exit|normal",
            "monitor_dead|noproc",
        ],
        "sanity: pinned OTP monitor DOWN baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM monitor DOWN / reply ordering diverged from the pinned OTP",
    );
}
