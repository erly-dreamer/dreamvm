//! Differential: large maps (more than 32 keys) iterate, print, encode and
//! measure exactly as on the pinned OTP.
//!
//! OTP stores such a map as a hash trie (`erl_map.h`) keyed by the 64-bit
//! `erts_internal_hash`, so the order `maps:keys/1`, `maps:to_list/1`,
//! `maps:next/1`, `~p` and comprehensions list it in, the byte order
//! `term_to_binary/1` writes it in, and its `erts_debug:flat_size/1` all follow
//! the trie. The probe builds atom, integer, tuple and binary maps of 33 to 100
//! keys, a mixed-key map, and maps whose keys and values are themselves large
//! maps, then prints each observable. The trie is canonical (it depends only on
//! the keys), so the probe also rebuilds each map in reverse insertion order and
//! shrinks it back to a flatmap.
//!
//! Atom keys hash by atom-table index. The probe uses OTP's boot atoms, which
//! DREAM interns in OTP's index order, so their order is fixed across both VMs.

mod support;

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
             bif_return_trap, binary, binary_copy_trap, binary_find_trap,
             binary_longest_prefix_trap, binary_longest_suffix_trap,
             binary_to_list_continue, binary_to_term_trap, block, block_normal,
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
        %% OTP's small-integer edges: past them OTP stores (and hashes) a bignum.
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
    Rebuilt = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, lists:reverse(Pairs)),
    Shrunk = lists:foldl(fun maps:remove/2, M, lists:sublist(maps:keys(M), map_size(M) - 32)),
    Grown = M#{123456789 => 1},
    line(Name, keys, maps:keys(M)),
    line(Name, values, maps:values(M)),
    line(Name, to_list, Pairs),
    line(Name, next, walk(maps:next(maps:iterator(M)))),
    line(Name, comprehension, [K || K := _ <- M]),
    line(Name, fold, maps:fold(fun(K, _, Acc) -> [K | Acc] end, [], M)),
    io:format("~p.print=~0p~n", [Name, M]),
    line(Name, etf, erlang:md5(term_to_binary(M))),
    line(Name, etf_deterministic, erlang:md5(term_to_binary(M, [deterministic]))),
    line(Name, etf_roundtrip, maps:to_list(binary_to_term(term_to_binary(M)))),
    line(Name, sizes, {map_size(M), erts_debug:flat_size(M), erts_debug:size(M)}),
    line(Name, hashes, {erlang:phash2(M), erlang:phash2(Pairs)}),
    line(Name, rebuilt, {Rebuilt =:= M, maps:to_list(Rebuilt) =:= Pairs}),
    line(Name, shrunk, {map_size(Shrunk), maps:keys(Shrunk), erts_debug:flat_size(Shrunk)}),
    line(Name, grown, {maps:keys(Grown), erts_debug:flat_size(Grown)}).

walk(none) -> [];
walk({K, _, I}) -> [K | walk(maps:next(I))].

line(Name, What, Value) ->
    io:format("~p.~p=~0p~n", [Name, What, Value]).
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
fn dream_large_map_order_and_layout_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("large-map-order");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write large-map BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    // 19 maps, 15 lines each.
    assert_eq!(expected.len(), 19 * 15, "pinned OTP probe output: {otp}");

    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    for (want, got) in expected.iter().zip(&actual) {
        assert_eq!(got, want, "first large-map divergence from OTP");
    }
    assert_eq!(actual.len(), expected.len(), "DREAM probe output: {dream}");
}
