//! Large map BIFs and `binary_to_term/1` of a large map yield cooperatively
//! under `+S 1`: a sibling process runs twice between the builder's `inside`
//! and `finished` marks around the call, and its collection request to the
//! builder succeeds. The marks bracket the whole wrapper, not only the BIF. Key and value results are checked exactly; map results are
//! compared by size and a hash of their sorted entries.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::process::Command;
use support::tempdir;

const N: usize = 200_000;
const OPS: [&str; 6] = [
    "from_list",
    "from_keys",
    "merge",
    "keys",
    "values",
    "binary_to_term",
];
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
        %% Two separate sibling turns that both see the builder inside the
        %% call prove it was parked between them (`+S 1` runs one process at a
        %% time); the collection request is issued on the second one. The
        %% builder may finish before it handles that request, since how many
        %% times a BIF yields is unspecified.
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

type Rows = BTreeMap<(String, String), (String, String)>;

/// `result={<size>,<digest or true>}`: both fields must be present.
fn valid_result(result: &str) -> bool {
    let Some(body) = result
        .strip_prefix("result={")
        .and_then(|r| r.strip_suffix('}'))
    else {
        return false;
    };
    let Some((size, tail)) = body.split_once(',') else {
        return false;
    };
    !size.is_empty()
        && size.bytes().all(|b| b.is_ascii_digit())
        && (tail == "true" || (!tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit())))
}

/// Rows must be well formed and unique, and cover exactly the declared
/// `(engine, op)` cases.
fn parse(output: &str) -> Result<Rows, String> {
    let mut rows = Rows::new();
    for line in output.lines().filter(|l| l.starts_with("INTERLEAVE ")) {
        let rest = &line["INTERLEAVE ".len()..];
        let mut parts = rest.splitn(4, ' ');
        let mut next = || parts.next().map(str::to_owned);
        let (Some(engine), Some(op), Some(result), Some(sibling)) =
            (next(), next(), next(), next())
        else {
            return Err(format!("malformed row: {line:?}"));
        };
        if !valid_result(&result) {
            return Err(format!("malformed result: {line:?}"));
        }
        if rows.insert((engine, op), (result, sibling)).is_some() {
            return Err(format!("duplicate row: {line:?}"));
        }
    }
    let declared: Vec<(&str, &str)> = ["cold", "hot"]
        .iter()
        .flat_map(|e| OPS.iter().map(move |o| (*e, *o)))
        .filter(|(e, o)| *e == "hot" || *o == "from_list" || *o == "keys")
        .collect();
    let mut seen: Vec<(&str, &str)> = rows.keys().map(|(e, o)| (e.as_str(), o.as_str())).collect();
    let mut want = declared;
    seen.sort();
    want.sort();
    if seen != want {
        return Err(format!("expected cases {want:?}, got {seen:?}"));
    }
    Ok(rows)
}

#[test]
fn a_sibling_runs_and_collects_around_a_large_map_bif_call_like_otp() {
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
    let otp_rows = parse(&expected).unwrap_or_else(|e| panic!("OTP oracle: {e}\n{expected}"));
    let full = format!("{{{N},true}}");
    for op in ["keys", "values"] {
        for engine in ["cold", "hot"] {
            if let Some((result, _)) = otp_rows.get(&(engine.to_owned(), op.to_owned())) {
                assert_eq!(
                    result,
                    &format!("result={full}"),
                    "OTP {engine} {op} result is not the expected exact list: {expected}"
                );
            }
        }
    }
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
    let dream_rows = parse(&actual).unwrap_or_else(|e| panic!("DREAM: {e}\n{actual}"));
    assert_eq!(
        dream_rows, otp_rows,
        "DREAM interleaved map BIFs diverged:\nDREAM:\n{actual}\nOTP:\n{expected}"
    );
}

#[test]
fn the_row_parser_rejects_duplicate_malformed_and_missing_cases() {
    let all: String = ["cold from_list", "cold keys"]
        .iter()
        .map(|c| format!("INTERLEAVE {c} result={{1,2}} sibling_ran_inside=true\n"))
        .chain(
            OPS.iter()
                .map(|o| format!("INTERLEAVE hot {o} result={{1,2}} sibling_ran_inside=true\n")),
        )
        .collect();
    assert_eq!(parse(&all).unwrap().len(), 8);
    let dup = "INTERLEAVE hot keys result={{1,2}} sibling_ran_inside=true\n";
    assert!(parse(&format!("{all}{dup}")).is_err());
    assert!(parse(&format!("{all}INTERLEAVE hot\n")).is_err());
    let empty = all.replace("hot merge result={1,2}", "hot merge result=");
    assert!(parse(&empty).is_err());
    let empty = all.replace("hot merge result={1,2}", "hot merge ");
    assert!(parse(&empty).is_err());
    assert!(parse(dup).is_err());
}
