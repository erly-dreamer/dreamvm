//! Every way of listing a map (`maps:keys/1`, `maps:values/1`, `maps:to_list/1`,
//! `maps:fold/3`, `maps:iterator/1`, comprehensions) agrees on one consistent
//! sequence within DREAM, matches OTP on sorted set equality, and matches OTP's
//! specified `ordered` and `reversed` iterator sequences.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = r#"
-module(map_iteration_order_corpus).
-export([main/0]).

main() ->
    Maps = [{ints, fun(I) -> I end},
            {negs, fun(I) -> -I * 7919 end},
            {bigs, fun(I) -> I * (1 bsl 70) end},
            {atoms, fun(I) -> list_to_atom("k" ++ integer_to_list(I)) end},
            {bins, fun(I) -> integer_to_binary(I) end},
            {tuples, fun(I) -> {I rem 7, I} end},
            {floats, fun(I) -> I / 3 end}],
    [report(Name, N, maps:from_list([{F(I), I} || I <- lists:seq(1, N)]))
     || {Name, F} <- Maps, N <- [33, 1000, 40000]],
    ok.

report(Name, N, M) ->
    Keys = maps:keys(M),
    Values = maps:values(M),
    List = maps:to_list(M),
    Folded = lists:reverse(maps:fold(fun(K, V, A) -> [{K, V} | A] end, [], M)),
    Iterated = iterate(maps:next(maps:iterator(M))),
    Comprehended = [{K, V} || K := V <- M],
    Same = Keys =:= [K || {K, _} <- List]
        andalso Values =:= [V || {_, V} <- List]
        andalso Folded =:= List
        andalso Iterated =:= List
        andalso Comprehended =:= List,
    Sorted = lists:sort(List),
    Ordered = iterate(maps:next(maps:iterator(M, ordered))),
    Reversed = iterate(maps:next(maps:iterator(M, reversed))),
    OrderedOk = Ordered =:= Sorted andalso Reversed =:= lists:reverse(Ordered),
    io:format("ORDER ~w ~w sorted=~w ordered=~w reversed=~w ordered_ok=~w same=~w~n",
              [Name, N, erlang:phash2(Sorted), erlang:phash2(Ordered),
               erlang:phash2(Reversed), OrderedOk, Same]).

iterate(none) -> [];
iterate({K, V, I}) -> [{K, V} | iterate(maps:next(I))].
"#;
const MODULE: &str = "map_iteration_order_corpus";

#[test]
fn every_map_listing_is_consistent_and_matches_otp_set_and_ordered_iterators() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("map-iteration-order");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, std::time::Duration::from_secs(60));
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
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(
        expected.lines().count(),
        21,
        "OTP oracle output: {expected}"
    );
    assert!(
        expected
            .lines()
            .all(|line| line.ends_with("ordered_ok=true same=true")),
        "the pinned OTP lists a map consistently and obeys ordered/reversed: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(actual, expected);
}
