//! Differential: large maps (more than 32 keys) iterate, encode, hash, and
//! measure consistently with the pinned OTP behavioral contract.
//!
//! Each VM is free to choose its internal map/HAMT layout and atom-index order,
//! so raw iteration order and raw `flat_size` word counts are not compared
//! against OTP. Instead, this probe verifies:
//! - all listing APIs within DREAM (`keys`, `values`, `to_list`, `iterator`,
//!   comprehension, `fold`) agree on the exact same entry sequence;
//! - sorted `keys`, `values`, `to_list`, `iterator`, comprehension, and `fold`
//!   match OTP;
//! - `term_to_binary(M, [deterministic])` matches OTP byte-for-byte (via MD5);
//! - `binary_to_term(term_to_binary(M)) =:= M` and `erlang:phash2(M)` match OTP;
//! - `erts_debug:flat_size/1` and `erts_debug:size/1` are positive and strictly
//!   monotonic across shrunk (32 keys) < original < grown (+1 key) maps.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Atoms = [false, true, infinity, timeout, normal, call, return, throw, error,
             exit, undefined, nocatch, undefined_function, undefined_lambda, nil,
             no, none, abandoned, abort, abs_path, ac, access, active,
             active_tasks, active_tasks_all, alias, alive, all, all_but_first,
             all_names, alloc_info, alloc_sizes, allocated, allocated_areas,
             allocator, allocator_sizes, alloc_util_allocators,
             allow_passive_connect, already_exists, already_loaded, amd64,
             anchored, andthen, any, anycrlf, apply, args, arg0, arity, asn1,
             async, async_dist, asynchronous, atom, atom_used, attributes, auto,
             auto_connect, await_exit, await_microstate_accounting_modifications,
             await_port_send_result, await_proc_exit, await_result,
             await_sched_wall_time_modifications, awaiting_load, awaiting_unload,
             backtrace, backtrace_depth, badarg, badarith, badarity, badfield,
             badfile, badfun, badkey, badmap, badmatch, badrecord, badsig, badopt,
             badtype, bad_map_iterator, bag, big, bif_handle_signals_return,
             bif_call, binary, binary_copy_fast, binary_find_fast,
             binary_longest_prefix, binary_longest_suffix,
             binary_to_list_continue, binary_to_term_fast, block, block_normal,
             blocked, blocked_normal, bm, break_ignored, breakpoint],
    100 = length(Atoms),
    Seq = fun(N) -> lists:seq(1, N) end,
    Sized = lists:append(
        [[{{atom, N}, maps:from_list(lists:zip(lists:sublist(Atoms, N), Seq(N)))},
          {{int, N}, maps:from_list([{I * 7 - 200, I} || I <- Seq(N)])},
          {{tuple, N}, maps:from_list([{{I, lists:nth(I, Atoms)}, I} || I <- Seq(N)])},
          {{binary, N},
           maps:from_list([{<<"key_", (integer_to_binary(I))/binary>>, I} || I <- Seq(N)])}]
         || N <- [33, 47, 64, 100]]),
    Mixed = maps:from_list(
        [{I, I} || I <- Seq(8)] ++ [{-I * 1000, I} || I <- Seq(4)] ++
        [{I + 0.5, I} || I <- Seq(4)] ++ [{1 bsl (60 + I), I} || I <- Seq(4)] ++
        [{[I, I], I} || I <- Seq(4)] ++ [{"s" ++ integer_to_list(I), I} || I <- Seq(4)] ++
        [{<<I:12>>, I} || I <- Seq(4)] ++ [{{}, empty}, {[], nil}, {#{}, map}] ++
        %% Cover 59-bit, 60-bit, and wider integer boundaries as map keys.
        [{1 bsl 59 - 1, max_small}, {1 bsl 59, min_big}, {-(1 bsl 59), min_small},
         {-(1 bsl 59) - 1, neg_big}, {1 bsl 60 - 1, wide}] ++
        [{#{I => I}, I} || I <- Seq(4)]),
    Inner = fun(B) -> maps:from_list([{B + I, I} || I <- Seq(40)]) end,
    Nested = [{nested_keys, maps:from_list([{Inner(B * 100), B} || B <- Seq(35)])},
              {nested_values, maps:from_list([{B, Inner(B * 100)} || B <- Seq(35)])}],
    [report(Name, M) || {Name, M} <- Sized ++ [{mixed, Mixed} | Nested]],
    halt(0).

report(Name, M) ->
    Pairs = maps:to_list(M),
    Keys = maps:keys(M),
    Values = maps:values(M),
    NextKeys = walk(maps:next(maps:iterator(M))),
    CompKeys = [K || K := _ <- M],
    FoldKeys = lists:reverse(maps:fold(fun(K, _, Acc) -> [K | Acc] end, [], M)),
    Consistent = Keys =:= [K || {K, _} <- Pairs]
        andalso Values =:= [V || {_, V} <- Pairs]
        andalso NextKeys =:= Keys
        andalso CompKeys =:= Keys
        andalso FoldKeys =:= Keys,
    SortedPairs = lists:sort(Pairs),
    SortedKeys = lists:sort(Keys),
    SortedValues = lists:sort(Values),
    Rebuilt = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, lists:reverse(Pairs)),
    Shrunk = lists:foldl(fun maps:remove/2, M, lists:sublist(SortedKeys, map_size(M) - 32)),
    Grown = M#{123456789 => 1},
    Decoded = binary_to_term(term_to_binary(M)),
    Flat = erts_debug:flat_size(M),
    Size = erts_debug:size(M),
    FlatShrunk = erts_debug:flat_size(Shrunk),
    FlatGrown = erts_debug:flat_size(Grown),
    line(Name, consistent, Consistent),
    line(Name, sorted_keys, SortedKeys),
    line(Name, sorted_values, SortedValues),
    line(Name, sorted_to_list, SortedPairs),
    line(Name, sorted_next, lists:sort(NextKeys)),
    line(Name, sorted_comprehension, lists:sort(CompKeys)),
    line(Name, sorted_fold, lists:sort(FoldKeys)),
    line(Name, etf_deterministic, erlang:md5(term_to_binary(M, [deterministic]))),
    line(Name, etf_roundtrip, {Decoded =:= M, lists:sort(maps:to_list(Decoded))}),
    line(Name, size_monotonic,
         {map_size(M), Flat > 0, Size > 0, FlatShrunk > 0,
          Flat > FlatShrunk, FlatGrown > Flat}),
    line(Name, phash2, erlang:phash2(M)),
    line(Name, rebuilt, {Rebuilt =:= M, lists:sort(maps:to_list(Rebuilt)) =:= SortedPairs}),
    line(Name, shrunk, {map_size(Shrunk), lists:sort(maps:keys(Shrunk))}),
    line(Name, grown, {map_size(Grown), lists:sort(maps:keys(Grown))}).

walk(none) -> [];
walk({K, _, I}) -> [K | walk(maps:next(I))].

line(Name, What, Value) ->
    io:format("~p.~p=~0kp~n", [Name, What, Value]).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.starts_with('{') || line.starts_with("mixed.") || line.starts_with("nested_")
        })
        .collect()
}

#[test]
fn dream_large_map_contract_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("large-map-order");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write large-map BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    // 19 maps, 14 lines each.
    assert_eq!(expected.len(), 19 * 14, "pinned OTP probe output: {otp}");

    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    for (want, got) in expected.iter().zip(&actual) {
        assert_eq!(got, want, "first large-map divergence from OTP");
    }
    assert_eq!(actual.len(), expected.len(), "DREAM probe output: {dream}");
}
