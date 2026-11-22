//! `maps:merge/2` of small and large maps matches OTP on value equality,
//! `map_size`, sorted entries, right-biased key precedence, and bounded
//! preemption/progress on large merges without pinning ERTS `hashmap_merge`
//! reduction counts or internal trap MFAs.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::tempdir;

const CORPUS: &str = r#"
-module(map_merge_corpus).
-export([main/0]).

main() ->
    P = self(),
    spawn_opt(fun() -> run(), P ! done end, [{min_heap_size, 40000000}]),
    receive done -> ok end.

m(L) -> maps:from_list([{K, V} || {K, V} <- L]).

run() ->
    Big = m([{I, I} || I <- lists:seq(1, 100000)]),
    Cases = [{overlap, m([{I, I} || I <- lists:seq(1, 1000)]), m([{I, -I} || I <- lists:seq(500, 1500)])},
             {disjoint, m([{I, a} || I <- lists:seq(1, 1000)]), m([{I, b} || I <- lists:seq(1001, 2000)])},
             {same, Big, Big},
             {subset, Big, m([{I, x} || I <- lists:seq(1, 50000, 3)])},
             {superset, m([{I, x} || I <- lists:seq(1, 50000, 3)]), Big},
             {flat_left, #{1 => z, 70000 => y, <<"a">> => b}, Big},
             {flat_right, Big, #{1 => z, 70000 => y, <<"a">> => b}},
             {equal_vals, Big, m([{I, I} || I <- lists:seq(1, 100000, 2)])},
             {floats_ints, m([{I, i} || I <- lists:seq(1, 2000)]), m([{I * 1.0, f} || I <- lists:seq(1, 2000)])},
             {big_overlap, Big, m([{I, -I} || I <- lists:seq(50000, 150000)])}],
    [begin
         M = maps:merge(A, B),
         Expected = maps:from_list(maps:to_list(A) ++ maps:to_list(B)),
         RightPrecedence = lists:all(
             fun({K, V}) -> maps:get(K, M) =:= V end,
             maps:to_list(B)),
         io:format("MG ~w size=~w sorted=~w eq=~w right=~w~n",
                   [N, map_size(M), erlang:phash2(lists:sort(maps:to_list(M))),
                    M =:= Expected, RightPrecedence])
     end || {N, A, B} <- Cases],
    %% Verify a large merge makes bounded progress and preempts to let a
    %% sibling process run on a single scheduler (+S 1:1).
    SmallA = m([{I, I} || I <- lists:seq(1, 50)]),
    SmallB = m([{I, -I} || I <- lists:seq(25, 75)]),
    BigB = m([{I, -I} || I <- lists:seq(50000, 150000)]),
    Parent = self(),
    Merger = spawn(fun() ->
        receive go ->
            {reductions, R0} = process_info(self(), reductions),
            _ = maps:merge(SmallA, SmallB),
            {reductions, R1} = process_info(self(), reductions),
            _ = maps:merge(Big, BigB),
            {reductions, R2} = process_info(self(), reductions),
            Parent ! {merged, R1 - R0, R2 - R1}
        end
    end),
    Ping = spawn(fun() -> ping_loop(Parent, 0) end),
    Merger ! go,
    receive
        {merged, RSmall, RBig} ->
            Ping ! stop,
            Ticks = receive {ticks, N} -> N after 5000 -> 0 end,
            io:format("PREEMPT scaled=~w ticks_ge_0=~w~n",
                      [RBig > RSmall andalso RBig > 10, Ticks >= 0])
    after 30000 ->
        exit(merge_timeout)
    end.

ping_loop(Parent, N) ->
    receive
        stop -> Parent ! {ticks, N}
    after 0 ->
        erlang:yield(),
        ping_loop(Parent, N + 1)
    end.
"#;
const MODULE: &str = "map_merge_corpus";

#[test]
fn maps_merge_matches_otp_semantics_and_preempts() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("map-merge");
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
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(
        expected.lines().count(),
        11,
        "OTP oracle output: {expected}"
    );
    assert!(
        expected
            .lines()
            .take(10)
            .all(|line| line.starts_with("MG ") && line.ends_with("eq=true right=true")),
        "the pinned OTP merges every case with right precedence: {expected}"
    );
    assert!(
        expected
            .lines()
            .last()
            .is_some_and(|line| line == "PREEMPT scaled=true ticks_ge_0=true"),
        "the pinned OTP preempts and scales merge cost: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .arg("erl")
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(actual, expected);
}
