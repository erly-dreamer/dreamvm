//! A process that churns short garbage keeps bounded heap memory and
//! collects within a factor of OTP without pinning exact Fibonacci block
//! sequences or per-collection minor/major schedules.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

/// `gcs` and `switches` are VM-wide statistics deltas around the loop; `heap`
/// is the largest heap size sampled every 50 iterations, not an exact peak.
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

loop(0, _, Peak) -> Peak;
loop(N, M, Peak) ->
    maps:next(maps:iterator(M)),
    loop(N - 1, M, sample(N, Peak)).

sample(N, Peak) when N rem 50 =:= 0 ->
    {_, Heap} = process_info(self(), heap_size),
    max(Peak, Heap);
sample(_, Peak) -> Peak.

emit({Gcs, Switches, Heap}) ->
    io:format("gcs|~p~nswitches|~p~nheap|~p~n", [Gcs, Switches, Heap]).
"#;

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
    {R, FinalHeap} = receive {done, P, X} -> X after 60000 -> timeout end,
    D = erlang:trace_delivered(P),
    receive {trace_delivered, P, D} -> ok end,
    Seq = drain([]),
    PeakHeap = lists:foldl(fun({_, H, _}, Acc) -> max(H, Acc) end, FinalHeap, Seq),
    io:format("~p_result|~p~n~p_gcs|~p~n~p_peak|~p~n~p_final|~p~n",
              [W, R, W, length(Seq), W, PeakHeap, W, FinalHeap]).
worker() ->
    receive {go, W, From} ->
        R = body(W),
        {heap_size, H} = process_info(self(), heap_size),
        From ! {done, self(), {R, H}}
    end.
body(keep) -> length(keep(3000, []));
body(keep_big) -> length(keep(30000, []));
body(churn) -> churn(3000);
body(grow_then_drop) ->
    drop_big(),
    churn(3000);
body(bif_churn) ->
    M = maps:from_list([{{k, I}, I} || I <- lists:seq(1, 3)]),
    bif_churn(1000, M).
drop_big() ->
    L = keep(20000, []),
    _ = length(L),
    ok.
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
            drain([{T, G(heap_size), G(heap_block_size)} | Acc]);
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

/// Factor bound between DREAM and OTP collection counts / sampled heap size.
const GC_FACTOR: u64 = 4;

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
    let (otp_heap, dream_heap) = (value(&otp_out, "heap"), value(&dream_out, "heap"));
    assert!(
        otp_gcs > 0 && otp_heap > 0,
        "the pinned OTP must collect and report heap size, otherwise the comparison is vacuous: {otp_out:?}"
    );
    assert!(
        dream_heap > 0 && dream_heap <= otp_heap * GC_FACTOR,
        "DREAM's largest sampled young heap size ({dream_heap}) exceeded the bound against OTP's ({otp_heap}): {dream_out:?}"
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
fn plain_erlang_allocation_keeps_live_data_bounded_and_reclaims_churn() {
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
    }
    assert!(
        value(&otp_out, "churn_gcs") > 0 && value(&otp_out, "keep_big_gcs") > 0,
        "the pinned OTP must collect: {otp_out:?}"
    );
    for (engine, out) in [("OTP", &otp_out), ("DREAM", &dream_out)] {
        let keep_peak = value(out, "keep_peak");
        let keep_big_peak = value(out, "keep_big_peak");
        let churn_gcs = value(out, "churn_gcs");
        let churn_peak = value(out, "churn_peak");
        let churn_final = value(out, "churn_final");
        let drop_peak = value(out, "grow_then_drop_peak");
        let drop_final = value(out, "grow_then_drop_final");

        assert!(
            keep_big_peak > keep_peak && keep_peak > 0,
            "{engine}: keep_big peak ({keep_big_peak}) must exceed keep peak ({keep_peak})"
        );
        assert!(
            churn_gcs > 0 && churn_peak < 30_000 && churn_final < 20_000,
            "{engine}: churn must collect and stay bounded (gcs={churn_gcs}, peak={churn_peak}, final={churn_final})"
        );
        assert!(
            drop_final < drop_peak && drop_final < keep_big_peak / 2,
            "{engine}: grow_then_drop must reclaim dead heap (final={drop_final}, peak={drop_peak}, keep_big={keep_big_peak})"
        );
    }
}

#[test]
fn bif_churn_collects_within_bounded_memory() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let (otp_out, dream_out) = traced_runs(&otp);
    let (otp_gcs, dream_gcs) = (
        value(&otp_out, "bif_churn_gcs"),
        value(&dream_out, "bif_churn_gcs"),
    );
    let (otp_peak, dream_peak) = (
        value(&otp_out, "bif_churn_peak"),
        value(&dream_out, "bif_churn_peak"),
    );
    assert!(otp_gcs >= 10, "the pinned OTP must collect: {otp_out:?}");
    assert!(
        dream_gcs > 0 && dream_gcs <= otp_gcs * GC_FACTOR,
        "DREAM collected {dream_gcs} times against OTP's {otp_gcs}"
    );
    assert!(
        dream_peak > 0 && dream_peak <= otp_peak.max(1) * GC_FACTOR,
        "DREAM bif_churn peak ({dream_peak}) exceeded bound against OTP ({otp_peak})"
    );
}
