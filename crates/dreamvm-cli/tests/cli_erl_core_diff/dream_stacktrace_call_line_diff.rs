//! Differential test: a non-top stacktrace frame must report the CALL line,
//! not the line of the instruction that follows the call.
//!
//! A saved continuation pointer / return address points at the instruction
//! AFTER a non-tail call. Line information is associated with the call itself,
//! so a raw return-address -> line lookup resolves to whatever source line
//! follows the call -- frequently a different line. OTP compensates in
//! `gather_stacktrace` (`erts/emulator/beam/beam_common.c`): every saved
//! continuation pointer is decremented by one code unit before the line lookup
//! (BEAMASM `- 1` byte / threaded-interpreter `- sizeof(UWord)`), so the frame
//! resolves to the call site. The TOP (raise-site) frame is exempt -- it uses
//! the live `pc`/`s->pc` directly.
//!
//! DREAM had the same "return_ip points after the call" model but looked up the
//! frame's line at the raw `return_ip`, attributing every non-top frame to the
//! line AFTER its call. Concretely DREAM reported `b` at line 19 / `a` at 15
//! (the `+ N` continuations) where OTP reports `b` at 18 / `a` at 14 (the
//! `c(N)` / `b(N)` calls).
//!
//! The `.beam` is compiled ONCE by the pinned OTP `erlc` and loaded by BOTH
//! runtimes via `-pa`, so the bytecode and its `Line` chunk are byte-identical
//! on both sides: the only variable is the runtime's return-address -> line
//! lookup. (An escript-INLINE chain does not reach this bug: escript's compile
//! collapses the tidy `a -> b -> c` continuations into tail calls, erasing the
//! intermediate frames. A separate compiled module keeps them.)
//!
//! Found by the eunit VERIFY sweep (`eunit_proc.erl` `tests_inorder/3`: DREAM
//! reported L484, OTP L483 -- the `handle_item` call line vs the tail recursion
//! on the following line). See `docs/reference/otp-parity-gaps.md`.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir, tool_bin};

// The workload module under test. Line numbers here are load-bearing -- the
// oracle assertion pins them:
//
//  1: -module(stacktrace_line_probe).
//  2: -export([a/1, seed/0]).
//  3:
//  4-6: (seed/0 doc comment)
//  7: seed() ->
//  8:     erlang:length([x, y, z]).
//  9:
// 10-12: (a/b call-shape doc comment)
// 13: a(N) ->
// 14:     V = b(N),          %% a's non-tail call to b/1  -> frame line 14
// 15:     V + N.             %% continuation on the NEXT line
// 16:
// 17: b(N) ->
// 18:     W = c(N),          %% b's non-tail call to c/1  -> frame line 18
// 19:     W + N.             %% continuation on the NEXT line
// 20:
// 21-23: (leaf doc comment)
// 24: c(N) when N > 0 ->
// 25:     erlang:error(boom);   %% raise site (top frame) -> line 25
// 26: c(_) ->
// 27:     erlang:unique_integer([positive]).
const PROBE_MODULE: &str = r#"-module(stacktrace_line_probe).
-export([a/1, seed/0]).

%% seed/0 hands a/1 a value the compiler cannot fold, so the whole call
%% chain keeps opaque runtime types and every non-tail call keeps a real
%% stack frame (an all-constant chain would be folded away).
seed() ->
    erlang:length([x, y, z]).

%% Each caller makes a NON-TAIL call (b(N) / c(N)) on one line, with the
%% call's continuation (V + N / W + N) on the NEXT line -- so the saved
%% return address lands on a different source line than the call itself.
a(N) ->
    V = b(N),
    V + N.

b(N) ->
    W = c(N),
    W + N.

%% The leaf raises at runtime (N > 0), but a returnable clause keeps the
%% compiler from proving c/1 never returns (which would collapse every
%% caller's continuation into a tail call and erase the frames under test).
c(N) when N > 0 ->
    erlang:error(boom);
c(_) ->
    erlang:unique_integer([positive]).
"#;

/// The escript driver: it loads the pre-compiled probe module from `-pa`,
/// triggers the raise, and prints `{Fun, Line}` for the workload frames in
/// stack order. `{TEMPDIR}` is substituted with the compiled module's dir.
const DRIVER_TEMPLATE: &str = r#"#!/usr/bin/env escript
%%! -noshell -pa {TEMPDIR}
main(_) ->
    St = (try stacktrace_line_probe:a(stacktrace_line_probe:seed())
          catch error:boom:S -> S end),
    Frames = [{F, L} || {_M, F, _A, Info} <- St,
                        lists:member(F, [a, b, c]),
                        {line, L} <- Info],
    io:format("FRAMES=~p~n", [Frames]),
    halt(0).
"#;

/// Extract the `FRAMES=[...]` line an escript run prints, ignoring any escript
/// runtime chatter around it.
fn frames_line(output: &str) -> Option<&str> {
    output.lines().find(|l| l.starts_with("FRAMES="))
}

#[test]
fn dream_non_top_frame_reports_call_line_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("stacktrace-call-line");

    // Compile the probe once with the pinned OTP `erlc`; both runtimes load the
    // resulting `.beam` (identical bytecode + Line chunk) via `-pa`.
    let src = dir.join("stacktrace_line_probe.erl");
    std::fs::write(&src, PROBE_MODULE).expect("write probe module source");
    let status = Command::new(tool_bin(&otp_root, "erlc"))
        .arg("stacktrace_line_probe.erl")
        .current_dir(&dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "erlc failed to compile the probe module");
    assert!(
        dir.join("stacktrace_line_probe.beam").is_file(),
        "erlc produced no .beam"
    );

    let script = dir.join("driver.escript");
    let driver = DRIVER_TEMPLATE.replace("{TEMPDIR}", &dir.to_string_lossy());
    std::fs::write(&script, driver).expect("write driver escript");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);

    let otp_frames = frames_line(&otp)
        .unwrap_or_else(|| panic!("OTP produced no FRAMES line.\nOTP output:\n{otp}"));
    let dream_frames = frames_line(&dream)
        .unwrap_or_else(|| panic!("DREAM produced no FRAMES line.\nDREAM output:\n{dream}"));

    // Oracle sanity: OTP attributes the raise-site (top) frame `c` to the
    // `erlang:error/1` line (25), and each non-top caller frame to its CALL
    // line -- `b` to the `c(N)` call (18), `a` to the `b(N)` call (14) -- NOT
    // the `+ N` continuation on the following line. If this drifts, the source
    // layout above changed and the pins must move with it.
    assert_eq!(
        otp_frames, "FRAMES=[{c,25},{b,18},{a,14}]",
        "OTP oracle drifted from the pinned call-line layout.\nOTP output:\n{otp}"
    );

    // The fix: DREAM's non-top frames (`b`, `a`) must report the CALL line
    // (18, 14) -- not the following-instruction line (19, 15) the raw return
    // address resolves to -- while the top frame `c` stays at 25.
    assert_eq!(
        dream_frames, otp_frames,
        "DREAM's non-top stacktrace frames diverge from OTP's call-line \
         attribution.\nDREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}
