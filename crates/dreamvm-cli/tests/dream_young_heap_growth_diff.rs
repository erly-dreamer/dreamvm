//! A process that churns short garbage collects like OTP's does.
//!
//! OTP sizes the young heap after each collection from the usage it traced
//! (`erl_gc.c` `minor_collection` / `major_collection`), so a process that
//! allocates small garbage grows its heap until collections become rare. DREAM
//! used to size the heap from live data only and collected every few calls:
//! 143 collections where OTP made 11 over 1000 yielding BIF calls, each ending
//! the slot.
//!
//! A process that allocates from plain Erlang code now follows OTP collection by
//! collection: `plain_erlang_allocation_collects_exactly_like_otp` compares
//! the traced kind and young and old block sizes of every collection.
//!
//! A BIF builds its result as OTP's `HAlloc` does: on the heap when it fits below
//! the stack and redzone (`HEAP_LIMIT`), otherwise in one heap fragment, which
//! the next collection counts as young usage, so the heap steps up the size
//! table. DREAM used to let a BIF's result fill the stack's part of the block
//! and never left a fragment, so its young heap stayed at 233 words. The
//! untraced loop now peaks at OTP's 2586 words.
//!
//! The traced BIF churn still collects more often. Its first collections match
//! OTP's, four 12-word `maps:next/1` results in fragments and a first old heap
//! of 610 words, but at 376 words DREAM's heap tests run out of room exactly
//! when the next result would have gone into a fragment, so no fragment pushes
//! the usage past the block and the heap stays there. The stack DREAM counts at
//! those tests is the word OTP's `[jit:ns]` return address takes smaller (see
//! `otp-parity-gaps.md`), which moves that edge. The BIF rows pin the tightest
//! bounds that hold today.

mod support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([]) ->
    {Pid, Ref} = spawn_monitor(fun() -> exit(measure()) end),
    receive {'DOWN', Ref, process, Pid, R} -> emit(R) end.

measure() ->
    Map = maps:from_list([{{k, I}, I} || I <- lists:seq(1, 3)]),
    erlang:garbage_collect(),
    {G0, _, _} = erlang:statistics(garbage_collection),
    {C0, _} = erlang:statistics(context_switches),
    Heap = loop(1000, Map, 0),
    {G1, _, _} = erlang:statistics(garbage_collection),
    {C1, _} = erlang:statistics(context_switches),
    {G1 - G0, C1 - C0, Heap}.

%% The peak heap size over the loop, not the size at its end: a collection
%% that lands last may have just shrunk the heap.
loop(0, _, Peak) -> Peak;
loop(N, M, Peak) ->
    maps:next(maps:iterator(M)),
    loop(N - 1, M, sample(N, Peak)).

%% Sampling is itself a call, so take it every 50th iteration.
sample(N, Peak) when N rem 50 =:= 0 ->
    {_, Heap} = process_info(self(), heap_size),
    max(Peak, Heap);
sample(_, Peak) -> Peak.

emit({Gcs, Switches, Heap}) ->
    io:format("gcs|~p~nswitches|~p~nheap|~p~n", [Gcs, Switches, Heap]).
"#;

/// Each workload runs in a process spawned with `spawn/3` and no arguments, so
/// neither VM copies an argument list onto its heap, and a GC tracer reports
/// that process's collections alone. `statistics(garbage_collection)` would
/// count every process on the node.
const TRACED: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-export([worker/0]).
main(_) ->
    [run(W) || W <- [keep, keep_big, churn, grow_then_drop, bif_churn]].
run(W) ->
    P = spawn(?MODULE, worker, []),
    erlang:trace(P, true, [garbage_collection]),
    P ! {go, W, self()},
    R = receive {done, P, X} -> X after 60000 -> timeout end,
    D = erlang:trace_delivered(P),
    receive {trace_delivered, P, D} -> ok end,
    Seq = drain([]),
    io:format("~p_result|~p~n~p_gcs|~p~n~p_seq|~w~n", [W, R, W, length(Seq), W, Seq]).
worker() -> receive {go, W, From} -> From ! {done, self(), body(W)} end.
%% Live data built in place: cons cells and tuples, no BIF.
body(keep) -> length(keep(3000, []));
body(keep_big) -> length(keep(30000, []));
%% Garbage only.
body(churn) -> churn(3000);
%% A large live heap that dies, then garbage: the young heap shrinks back.
body(grow_then_drop) -> L = keep(20000, []), _ = length(L), churn(3000);
body(bif_churn) ->
    M = maps:from_list([{{k, I}, I} || I <- lists:seq(1, 3)]),
    bif_churn(1000, M).
keep(0, Acc) -> Acc;
keep(N, Acc) -> keep(N - 1, [{N, N} | Acc]).
churn(0) -> ok;
churn(N) -> _ = mk(20, []), churn(N - 1).
mk(0, A) -> A;
mk(N, A) -> mk(N - 1, [{N} | A]).
bif_churn(0, _) -> ok;
bif_churn(N, M) -> maps:next(maps:iterator(M)), bif_churn(N - 1, M).
drain(Acc) ->
    receive
        {trace, _, T, I} when T =:= gc_minor_end; T =:= gc_major_end ->
            G = fun(K) -> proplists:get_value(K, I) end,
            drain([{T, G(heap_block_size), G(old_heap_block_size)} | Acc]);
        {trace, _, _, _} -> drain(Acc)
    after 0 -> lists:reverse(Acc) end.
"#;

fn row<'a>(lines: &'a [String], tag: &str) -> &'a str {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(&format!("{tag}|")))
        .unwrap_or_else(|| panic!("no {tag} row in {lines:?}"))
}

fn traced_runs(otp: &std::path::Path) -> (Vec<String>, Vec<String>) {
    let script = support::executable_tempfile("young-heap-traced", ".escript", TRACED);
    let otp_out = result_lines(&run_otp_escript(otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(otp, &script, &[]));
    (otp_out, dream_out)
}

/// DREAM may collect this many times per OTP collection. It makes 18 against
/// OTP's 14; both are node-wide counts, so other processes move them by a few.
/// The bug it guards against made about thirteen times OTP's in the main process.
const GC_FACTOR: u64 = 2;

fn value(lines: &[String], tag: &str) -> u64 {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(&format!("{tag}|")))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no numeric {tag} row in {lines:?}"))
}

#[test]
fn a_garbage_churning_process_grows_its_young_heap_and_collects_within_a_factor_of_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("young-heap-growth", ".escript", DRIVER);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));

    let (otp_gcs, dream_gcs) = (value(&otp_out, "gcs"), value(&dream_out, "gcs"));
    assert!(
        otp_gcs > 0 && value(&otp_out, "heap") > 233,
        "the pinned OTP must collect and grow, otherwise the comparison is vacuous: {otp_out:?}"
    );
    assert_eq!(
        value(&dream_out, "heap"),
        value(&otp_out, "heap"),
        "DREAM's young heap peaked elsewhere than OTP's: {dream_out:?} (OTP {otp_out:?})"
    );
    assert!(
        dream_gcs <= otp_gcs * GC_FACTOR,
        "DREAM collected {dream_gcs} times against OTP's {otp_gcs}"
    );
    let (otp_cs, dream_cs) = (value(&otp_out, "switches"), value(&dream_out, "switches"));
    assert!(
        dream_cs <= (otp_cs + 1) * GC_FACTOR * 3,
        "DREAM made {dream_cs} context switches against OTP's {otp_cs}"
    );
}

#[test]
fn plain_erlang_allocation_collects_exactly_like_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let (otp_out, dream_out) = traced_runs(&otp);
    for (workload, result) in [
        ("keep", "3000"),
        ("keep_big", "30000"),
        ("churn", "ok"),
        ("grow_then_drop", "ok"),
    ] {
        let tag = format!("{workload}_result");
        assert_eq!(row(&otp_out, &tag), result, "{otp_out:?}");
        assert_eq!(row(&dream_out, &tag), result, "{dream_out:?}");
        let tag = format!("{workload}_seq");
        assert_eq!(
            row(&dream_out, &tag),
            row(&otp_out, &tag),
            "{workload}: DREAM's collections diverged from OTP's"
        );
    }
    assert!(
        value(&otp_out, "churn_gcs") > 1000 && value(&otp_out, "keep_big_gcs") > 20,
        "the pinned OTP must collect, otherwise the comparison is vacuous: {otp_out:?}"
    );
}

#[test]
fn bif_churn_collects_within_the_bound_its_build_protocol_allows() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let (otp_out, dream_out) = traced_runs(&otp);
    let (otp_gcs, dream_gcs) = (
        value(&otp_out, "bif_churn_gcs"),
        value(&dream_out, "bif_churn_gcs"),
    );
    assert!(otp_gcs >= 10, "the pinned OTP must collect: {otp_out:?}");
    // OTP makes 16 collections, its heap stepping 233, 376, ... 2586 and back;
    // DREAM's stops at 376 and makes 40 (see the module comment). It must never
    // collect less than OTP, whose heap only grows past DREAM's.
    assert!(
        dream_gcs >= otp_gcs && dream_gcs <= otp_gcs * 3,
        "DREAM collected {dream_gcs} times against OTP's {otp_gcs}"
    );
}
