//! Large map BIFs and `binary_to_term/1` of a large map yield cooperatively
//! under `+S 1` so a sibling process runs and collects the builder's heap
//! mid-call, while final sorted results match OTP identically.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::process::Command;
use support::tempdir;

const MODULE: &str = "yielding_map_interleave_law_corpus";
const CORPUS: &str = r#"-module(yielding_map_interleave_law_corpus).
-export([main/0]).

-define(N, 200000).

main() ->
    Keys = [X || {_, X} <- lists:sort([{erlang:phash2(I), I} || I <- lists:seq(1, ?N)])],
    Pairs = [{K, 2 * K} || K <- Keys],
    Map = maps:from_list(Pairs),
    Other = maps:from_list([{K, -K} || K <- lists:seq(?N div 2, ?N + ?N div 2)]),
    Cases = [{from_list, Pairs}, {from_keys, Keys}, {merge, {Map, Other}},
             {keys, Map}, {values, Map}, {binary_to_term, term_to_binary(Map)}],
    Small = [{I, I} || I <- lists:seq(1, 8)],
    _ = [hot(Op, small(Op, Small)) || _ <- lists:seq(1, 50), {Op, _} <- Cases],
    [probe(cold, Op, Input) || {Op, Input} <- [hd(Cases), lists:nth(4, Cases)]],
    [probe(hot, Op, Input) || {Op, Input} <- Cases],
    ok.

small(merge, Small) -> {maps:from_list(Small), #{}};
small(binary_to_term, Small) -> term_to_binary(maps:from_list(Small));
small(from_keys, Small) -> [K || {K, _} <- Small];
small(from_list, Small) -> Small;
small(_, Small) -> maps:from_list(Small).

hot(from_list, L) -> {ok, maps:from_list(L)};
hot(from_keys, L) -> {ok, maps:from_keys(L, v)};
hot(merge, {A, B}) -> {ok, maps:merge(A, B)};
hot(binary_to_term, B) -> {ok, binary_to_term(B)};
hot(keys, M) -> maps:keys(M);
hot(values, M) -> maps:values(M).

cold(from_list, L) -> {ok, maps:from_list(L)};
cold(keys, M) -> maps:keys(M).

probe(Engine, Op, Input) ->
    Parent = self(),
    Phase = ets:new(phase, [public]),
    ets:insert(Phase, {phase, before}),
    Builder = spawn_link(fun() ->
        receive go -> ok end,
        erlang:yield(),
        ets:insert(Phase, {phase, inside}),
        Result = case Engine of
                     hot -> hot(Op, Input);
                     cold -> cold(Op, Input)
                 end,
        ets:insert(Phase, {phase, finished}),
        Parent ! {result, self(), check(Op, Result)}
    end),
    Sibling = spawn_link(fun() -> watch(Phase, Builder, 0, Parent) end),
    Builder ! go,
    Check = receive {result, Builder, C} -> C end,
    Sibling ! stop,
    Seen = receive {seen, S} -> S end,
    ets:delete(Phase),
    io:format("INTERLEAVE ~w ~w result=~p sibling_ran_inside=~w~n",
              [Engine, Op, Check, Seen >= 2]).

watch(Phase, Builder, Seen, Parent) ->
    receive
        stop -> Parent ! {seen, Seen}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
                   [{phase, inside}] when Seen =:= 1 ->
                       true = erlang:garbage_collect(Builder),
                       2;
                   [{phase, inside}] ->
                       Seen + 1;
                   _ ->
                       Seen
               end,
        erlang:yield(),
        watch(Phase, Builder, Next, Parent)
    end.

check(from_list, {ok, M}) -> map_facts(M);
check(from_keys, {ok, M}) -> map_facts(M);
check(merge, {ok, M}) -> map_facts(M);
check(binary_to_term, {ok, M}) -> map_facts(M);
check(keys, L) -> {length(L), lists:sort(L) =:= lists:seq(1, ?N)};
check(values, L) -> {length(L), lists:sort(L) =:= [2 * I || I <- lists:seq(1, ?N)]}.

map_facts(M) ->
    {map_size(M), erlang:phash2(lists:sort(maps:to_list(M)))}.
"#;

fn parse(output: &str) -> BTreeMap<(String, String), (String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("INTERLEAVE ")?;
            let mut parts = rest.splitn(4, ' ');
            let engine = parts.next()?.to_owned();
            let op = parts.next()?.to_owned();
            let result = parts.next()?.to_owned();
            let sibling = parts.next()?.to_owned();
            Some(((engine, op), (result, sibling)))
        })
        .collect()
}

#[test]
fn a_sibling_runs_and_collects_while_a_large_map_bif_is_parked_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("yielding-map-interleave");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, std::time::Duration::from_secs(75));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "probe failed: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    let expected = run(Command::new(support::tool_bin(otp.root(), "erl"))
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    let otp_rows = parse(&expected);
    assert_eq!(otp_rows.len(), 8, "OTP oracle output: {expected}");
    assert!(
        otp_rows
            .values()
            .all(|(_, sib)| sib == "sibling_ran_inside=true"),
        "OTP must yield inside every call: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .env("DREAMVM_SCHEDULERS", "1"));
    let dream_rows = parse(&actual);
    assert_eq!(
        dream_rows, otp_rows,
        "DREAM interleaved map BIFs diverged:\nDREAM:\n{actual}\nOTP:\n{expected}"
    );
}
