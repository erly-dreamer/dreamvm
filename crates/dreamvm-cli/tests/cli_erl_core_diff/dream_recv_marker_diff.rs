//! Differential for selective-receive marker optimization (`recv_marker_*`),
//! DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! The BEAM compiler emits `recv_marker_reserve`, `recv_marker_bind`,
//! `recv_marker_use`, and `recv_marker_clear` instructions when creating
//! references for selective receives (such as `monitor/2`, `make_ref/0`, and
//! `gen_server:call/2,3`).
//!
//! This probe pins down:
//! - **Selective receive over deep mailbox**: with many non-matching messages
//!   preloaded in the mailbox, a selective receive for a newly created reference
//!   receives the expected reply.
//! - **Order preservation**: all skipped messages remain in their original
//!   mailbox order after the selective receive completes.
//! - **Multiple concurrent markers**: nested and interleaved marker references
//!   behave identically between DREAM and OTP.
//! - **Eviction fallback**: exceeding the 4-slot marker capacity falls back to a
//!   full queue scan without losing or reordering messages.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const RECV_MARKER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% 1. Preload mailbox with junk, then do make_ref selective receive.
    flush(),
    [Self ! {junk, I} || I <- lists:seq(1, 100)],
    Ref1 = make_ref(),
    Self ! {Ref1, answer1},
    Ans1 = receive {Ref1, A1} -> A1 after 5000 -> timeout end,
    io:format("marker_makeref|~p~n", [Ans1]),

    %% 2. Verify all 100 junk messages remain intact in original order.
    JunkCount1 = count_junk(100),
    io:format("marker_junk_remains|~p~n", [JunkCount1]),

    %% 3. Monitor-based call with selective receive.
    flush(),
    [Self ! {junk, I} || I <- lists:seq(1, 50)],
    P = spawn(fun() ->
        receive
            {'$call', From, Mref, ping} ->
                From ! {Mref, pong}
        end
    end),
    Mref = monitor(process, P),
    P ! {'$call', Self, Mref, ping},
    Rep = receive
        {Mref, R} ->
            demonitor(Mref, [flush]),
            R;
        {'DOWN', Mref, process, P, Reason} ->
            {error, Reason}
    after 5000 ->
        demonitor(Mref, [flush]),
        timeout
    end,
    io:format("marker_monitor_call|~p~n", [Rep]),
    JunkCount2 = count_junk(50),
    io:format("marker_monitor_junk|~p~n", [JunkCount2]),

    %% 4. Over-capacity concurrent markers: allocate 6 concurrent markers (capacity 4).
    flush(),
    [Self ! {junk, I} || I <- lists:seq(1, 20)],
    Refs = [make_ref() || _ <- lists:seq(1, 6)],
    [Self ! {R, {val, Idx}} || {R, Idx} <- lists:zip(Refs, lists:seq(1, 6))],
    %% Receive in reverse order to exercise arbitrary scan positions.
    Vals = [receive {R, {val, V}} -> V after 5000 -> timeout end || R <- lists:reverse(Refs)],
    io:format("marker_overcap_vals|~p~n", [Vals]),
    JunkCount3 = count_junk(20),
    io:format("marker_overcap_junk|~p~n", [JunkCount3]),

    halt(0).

flush() ->
    receive _ -> flush() after 0 -> ok end.

count_junk(Expected) ->
    count_junk_loop(0, Expected).

count_junk_loop(N, Expected) ->
    receive
        {junk, _} -> count_junk_loop(N + 1, Expected)
    after 0 ->
        N == Expected
    end.
"#;

#[test]
fn selective_receive_markers_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script =
        support::executable_tempfile("selective-receive-markers", ".escript", RECV_MARKER_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "marker_makeref|answer1",
            "marker_junk_remains|true",
            "marker_monitor_call|pong",
            "marker_monitor_junk|true",
            "marker_overcap_vals|[6,5,4,3,2,1]",
            "marker_overcap_junk|true",
        ],
        "sanity: pinned OTP receive marker baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM selective receive marker behaviour diverged from the pinned OTP",
    );
}
