//! Differential test: structural GC trace invariants under garbage churn
//! and slowly growing live tails, DREAM vs OTP-29.
//!
//! Each engine is free to choose its own heap-block growth schedule and minor/
//! major cadence, so exact per-collection `heap_block_size` sequences are not
//! compared. Instead, this verifies:
//! - every `gc_*_start` event is paired with a matching `gc_*_end` event;
//! - every event carries a valid `Info` proplist whose sorted key set matches
//!   OTP's and whose values are all non-negative integers;
//! - garbage-only churn reclaims dead allocations (`end_heap_size <= start_heap_size`
//!   or bounded `O(1)` live heap) and keeps peak heap far below total allocated
//!   words;
//! - a slowly growing live tail stays `O(live)` across collections.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

const PROBE: &str = r#"
main(_) ->
    [run(S) || S <- [cons, mixed]],
    halt(0).

run(Script) ->
    Self = self(),
    P = spawn(fun() -> receive go -> ok end, body(Script), Self ! done end),
    erlang:trace(P, true, [garbage_collection]),
    P ! go,
    receive done -> ok after 30000 -> halt(3) end,
    D = erlang:trace_delivered(P),
    receive {trace_delivered, P, D} -> ok after 10000 -> halt(4) end,
    Events = drain([]),
    Paired = paired(Events),
    ValidInfos = lists:all(fun({_, Info}) ->
        lists:all(fun({K, V}) -> is_atom(K) andalso is_integer(V) andalso V >= 0 end, Info)
    end, Events),
    KeySets = lists:usort([lists:sort([K || {K, _} <- Info]) || {_, Info} <- Events]),
    OneKeySet = length(KeySets) =:= 1,
    [SortedKeys] = KeySets,
    Ends = [Info || {T, Info} <- Events, T =:= gc_minor_end orelse T =:= gc_major_end],
    Pairs = pairs(Events),
    BlocksPositive = lists:all(
        fun(Info) -> proplists:get_value(heap_block_size, Info) > 0 end,
        Ends),
    MaxEndHeap = lists:max([proplists:get_value(heap_size, Info) || Info <- Ends]),
    ReclaimedAll = case Script of
        cons ->
            lists:all(fun({Start, End}) ->
                proplists:get_value(heap_size, End) =< proplists:get_value(heap_size, Start)
            end, Pairs);
        mixed ->
            true
    end,
    Bounded = case Script of
        cons -> MaxEndHeap < 4000;
        mixed -> MaxEndHeap < 8000
    end,
    io:format("~p_nonempty=~p~n", [Script, length(Ends) >= 2]),
    io:format("~p_paired=~p~n", [Script, Paired]),
    io:format("~p_valid_infos=~p~n", [Script, ValidInfos andalso OneKeySet]),
    io:format("~p_sorted_keys=~p~n", [Script, SortedKeys]),
    io:format("~p_blocks_positive=~p~n", [Script, BlocksPositive]),
    io:format("~p_reclaimed=~p~n", [Script, ReclaimedAll]),
    io:format("~p_bounded=~p~n", [Script, Bounded]).

body(cons) -> cons(3000);
body(mixed) -> mixed(1500, []).

cons(0) -> ok;
cons(N) -> _ = mk(20, []), cons(N - 1).
mixed(0, A) -> A;
mixed(N, A) -> _ = mk(30, []), mixed(N - 1, case N rem 10 of 0 -> [N | A]; _ -> A end).
mk(0, A) -> A;
mk(N, A) -> mk(N - 1, [N | A]).

drain(Acc) ->
    receive
        {trace, _, T, I} when T =:= gc_minor_start; T =:= gc_minor_end;
                              T =:= gc_major_start; T =:= gc_major_end ->
            drain([{T, I} | Acc]);
        {trace, _, _, _} -> drain(Acc)
    after 0 -> lists:reverse(Acc) end.

paired([]) -> true;
paired([{gc_minor_start, _}, {gc_minor_end, _} | Rest]) -> paired(Rest);
paired([{gc_major_start, _}, {gc_major_end, _} | Rest]) -> paired(Rest);
paired(_) -> false.

pairs([]) -> [];
pairs([{gc_minor_start, S}, {gc_minor_end, E} | Rest]) -> [{S, E} | pairs(Rest)];
pairs([{gc_major_start, S}, {gc_major_end, E} | Rest]) -> [{S, E} | pairs(Rest)];
pairs([_ | Rest]) -> pairs(Rest).
"#;

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

#[test]
fn churning_processes_follow_structural_gc_trace_invariants() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script: TempFile = executable_tempfile(
        "gc-geometry-trace",
        ".escript",
        format!("#!/usr/bin/env escript\n%%! -noshell\n{PROBE}"),
    );

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));
    for script_name in ["cons", "mixed"] {
        for flag in [
            "nonempty=true",
            "paired=true",
            "valid_infos=true",
            "blocks_positive=true",
            "reclaimed=true",
            "bounded=true",
        ] {
            let needle = format!("{script_name}_{flag}");
            assert!(
                otp.contains(&needle),
                "OTP sanity: expected {needle}; got:\n{otp}"
            );
        }
    }

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's GC trace invariants diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
