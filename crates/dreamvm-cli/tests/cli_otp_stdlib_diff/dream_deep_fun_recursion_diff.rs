//! Differential for deep recursive closure / higher-order-BIF chains,
//! DREAM vs OTP 29.0.5.
//!
//! ## What this guards
//!
//! `ProcessImpl::apply_fun` carries an `APPLY_FUN_MAX_DEPTH` (256) recursion
//! guard: the *synchronous* fallback path (`apply_fun_inner`) re-enters the
//! dispatch loop on the native stack, so an unbounded chain there would blow the
//! OS stack and segfault. The guard turns that into a catchable
//! `error:system_limit` instead.
//!
//! The OTP-parity question is whether that bound is observable to realistic
//! Erlang -- i.e., whether an OTP-scale recursive closure chain that succeeds on
//! C BEAM raises `system_limit` on DREAM. It must not, and this probe proves it
//! at a depth (2000) almost eight times the cap, across the paths a real program
//! actually uses:
//!
//! - **self-recursive local closure (tail)**: a `fun Loop(N, Acc) -> ...`
//!   summation. `call_fun`/`call_fun2` dispatch a local closure *in-loop*
//!   (set ip + module, continue) -- it never touches the synchronous
//!   `apply_fun` path, so no guard applies.
//! - **non-tail recursive closure**: frames accumulate on the (heap-allocated)
//!   BEAM stack, exactly as on C BEAM.
//! - **higher-order-BIF-mediated chain**: nested `lists:filtermap/2` and
//!   `lists:sort/2` where each callback recurses into the next level. The
//!   native `lists:*`/`maps:*` higher-order BIFs drive their closures through
//!   the resumable `setup_closure_entry` + `NativeOutcome::ApplyFunCall`
//!   trampoline, which runs each callback as an ordinary preemptible process
//!   step -- the native stack unwinds between levels, so depth is bounded only
//!   by memory (as on OTP), not by `APPLY_FUN_MAX_DEPTH`.
//!
//! The synchronous capped path survives only for callbacks invoked directly via
//! `process.apply_fun` (SSL `verify_fun`/`sni_fun`, the `Env` NIF seam) and for
//! stub processes in unit tests -- none of which produce an OTP-scale recursive
//! closure chain. This differential is the regression lock that keeps the
//! trampoline covering the depths that matter.
//!
//! Values are deterministic integers; no pid/ref/port is printed. Skips when the
//! reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Four deep-recursion shapes run in one process, each guarded by a `try` so a
/// `system_limit` (or any divergence) surfaces as a tagged value rather than a
/// crash. Depth 2000 is ~7.8x `APPLY_FUN_MAX_DEPTH` (256), so the C-BEAM-parity
/// result is unreachable if DREAM's fun-application ever falls into the capped
/// synchronous path.
const DEEP_RECURSION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Depth = 2000,

    %% Self-recursive local closure, tail position: sum 1..Depth.
    Sum = fun Loop(0, Acc) -> Acc; Loop(N, Acc) -> Loop(N - 1, Acc + N) end,
    io:format("selfrec_tail|~p~n", [guard(fun() -> Sum(Depth, 0) end)]),

    %% Non-tail recursive closure: frames accumulate on the BEAM stack.
    Deep = fun D(0) -> 0; D(N) -> 1 + D(N - 1) end,
    io:format("nontail|~p~n", [guard(fun() -> Deep(Depth) end)]),

    %% higher-order chain: each lists:filtermap/2 callback recurses one level.
    io:format("filtermap_chain|~p~n", [guard(fun() -> fm(Depth) end)]),

    %% higher-order chain: each lists:sort/2 comparator recurses one level.
    io:format("sort_chain|~p~n", [guard(fun() -> so(Depth) end)]),
    halt(0).

guard(F) -> try F() catch C:E -> {C, E} end.

fm(0) -> done;
fm(N) ->
    [R] = lists:filtermap(fun(_) -> {true, fm(N - 1)} end, [N]),
    R.

%% Each level's comparator must run and bring back the level below's depth.
so(0) -> 0;
so(N) ->
    _ = lists:sort(fun(_, _) -> put({so, N}, so(N - 1)), true end, [a, b]),
    get({so, N}) + 1.
"#;

/// Deep recursive closure and higher-order-BIF chains (depth 2000, ~7.8x the
/// `APPLY_FUN_MAX_DEPTH` guard) must return the same values on DREAM as on OTP
/// 29.0.5 -- never `error:system_limit`. Locks the resumable `ApplyFunCall`
/// trampoline and the in-loop `call_fun` dispatch that keep the recursion bound
/// at memory (as on C BEAM), not at the native-stack safety cap.
#[test]
fn deep_fun_recursion_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script =
        support::executable_tempfile("deep-fun-recursion", ".escript", DEEP_RECURSION_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the battery and none of the deep chains raised.
    assert_eq!(
        otp,
        vec![
            "selfrec_tail|2001000",
            "nontail|2000",
            "filtermap_chain|done",
            "sort_chain|2000",
        ],
        "sanity: OTP 29.0.5 deep-recursion baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM deep recursive closure / HO-BIF chains diverged from OTP 29.0.5 \
         (a system_limit here means fun-application fell into the capped \
         synchronous apply_fun path instead of the ApplyFunCall trampoline)",
    );
}
