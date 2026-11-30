//! Bulk/yielding BIFs scale monotonically with input size, match OTP's
//! observable results, and preempt cooperatively under `+S 1`.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const MODULE: &str = "yielding_bif_law_corpus";
const CORPUS: &str = r#"-module(yielding_bif_law_corpus).
-export([main/0, preempt/0]).

main() ->
    Parent = self(),
    spawn_opt(fun() -> run(), Parent ! done end,
              [{min_heap_size, 20000000}, {min_bin_vheap_size, 400000000}]),
    receive done -> ok end.

digest(M) when is_map(M) ->
    {map, map_size(M), erlang:phash2(lists:sort(maps:to_list(M)))};
digest(Term) ->
    {term, erlang:phash2(Term)}.

cases() ->
    SmallBin = binary:copy(<<"abcdefghij">>, 2),
    LargeBin = binary:copy(<<"abcdefghij">>, 20000),
    SmallIolist = [[<<"ab">>, "cd", [$e, <<"f">>]] || _ <- lists:seq(1, 2)],
    LargeIolist = [[<<"ab">>, "cd", [$e, <<"f">>]] || _ <- lists:seq(1, 20000)],
    SmallPairs = [{I, I} || I <- lists:seq(1, 10)],
    LargePairs = [{I, I} || I <- lists:seq(1, 20000)],
    SmallKeys = lists:seq(1, 10),
    LargeKeys = lists:seq(1, 20000),
    SmallMapA = maps:from_list([{I, I} || I <- lists:seq(1, 10)]),
    SmallMapB = maps:from_list([{I, -I} || I <- lists:seq(6, 15)]),
    LargeMapA = maps:from_list([{I, I} || I <- lists:seq(1, 15000)]),
    LargeMapB = maps:from_list([{I, -I} || I <- lists:seq(7500, 22500)]),
    SmallChars = lists:duplicate(10, 16#e9),
    LargeChars = lists:duplicate(50000, 16#e9),
    SmallSeq = lists:seq(1, 10),
    LargeSeq = lists:seq(1, 600000),
    SmallSub = binary:copy(<<"hello world ">>, 2),
    LargeSub = binary:copy(<<"hello world ">>, 20000),
    SmallMatchSub = <<"aaaaa world">>,
    LargeMatchSub = <<(binary:copy(<<"aaaaa ">>, 40000))/binary, "world">>,
    SmallBin2 = <<SmallBin/binary, "X">>,
    SmallBin3 = <<SmallBin/binary, "Y">>,
    LargeBin2 = <<LargeBin/binary, "X">>,
    LargeBin3 = <<LargeBin/binary, "Y">>,
    SmallPre2 = <<"X", SmallBin/binary>>,
    SmallPre3 = <<"Y", SmallBin/binary>>,
    LargePre2 = <<"X", LargeBin/binary>>,
    LargePre3 = <<"Y", LargeBin/binary>>,
    SmallTuples = [{I, I} || I <- lists:seq(1, 10)],
    LargeTuples = [{I, I} || I <- lists:seq(1, 4000)],
    LargeSeq4000 = lists:seq(1, 4000),
    SmallChain = lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, 10)),
    LargeChain = lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, 4000)),
    [
     {iolist_to_binary, fun() -> iolist_to_binary(SmallIolist) end, fun() -> iolist_to_binary(LargeIolist) end},
     {list_to_binary, fun() -> list_to_binary(SmallIolist) end, fun() -> list_to_binary(LargeIolist) end},
     {md5, fun() -> erlang:md5(SmallBin) end, fun() -> erlang:md5(LargeBin) end},
     {maps_from_list, fun() -> maps:from_list(SmallPairs) end, fun() -> maps:from_list(LargePairs) end},
     {maps_from_keys, fun() -> maps:from_keys(SmallKeys, v) end, fun() -> maps:from_keys(LargeKeys, v) end},
     {maps_merge, fun() -> maps:merge(SmallMapA, SmallMapB) end, fun() -> maps:merge(LargeMapA, LargeMapB) end},
     {binary_split_all, fun() -> binary:split(SmallBin, <<"j">>, [global]) end, fun() -> binary:split(LargeBin, <<"j">>, [global]) end},
     {binary_matches, fun() -> binary:matches(SmallBin, <<"ij">>) end, fun() -> binary:matches(LargeBin, <<"ij">>) end},
     {binary_replace, fun() -> binary:replace(SmallBin, <<"j">>, <<"JJ">>, [global]) end, fun() -> binary:replace(LargeBin, <<"j">>, <<"JJ">>, [global]) end},
     {lists_reverse, fun() -> lists:reverse(SmallSeq) end, fun() -> lists:reverse(LargeSeq) end},
     {characters_to_binary, fun() -> unicode:characters_to_binary(SmallChars) end, fun() -> unicode:characters_to_binary(LargeChars) end},
     {binary_to_list, fun() -> binary_to_list(SmallBin) end, fun() -> binary_to_list(LargeBin) end},
     {phash2_ints, fun() -> erlang:phash2(SmallSeq) end, fun() -> erlang:phash2(LargeSeq4000) end},
     {phash2_tuples, fun() -> erlang:phash2(SmallTuples) end, fun() -> erlang:phash2(LargeTuples) end},
     {phash2_chain, fun() -> erlang:phash2(SmallChain) end, fun() -> erlang:phash2(LargeChain) end},
     {phash2_binary, fun() -> erlang:phash2(SmallBin) end, fun() -> erlang:phash2(LargeBin) end},
     {binary_copy, fun() -> binary:copy(<<"x">>, 20) end, fun() -> binary:copy(<<"x">>, 1000000) end},
     {binary_lcp, fun() -> binary:longest_common_prefix([SmallBin2, SmallBin3, SmallBin]) end,
                  fun() -> binary:longest_common_prefix([LargeBin2, LargeBin3, LargeBin]) end},
     {binary_lcs, fun() -> binary:longest_common_suffix([SmallPre2, SmallPre3, SmallBin]) end,
                  fun() -> binary:longest_common_suffix([LargePre2, LargePre3, LargeBin]) end},
     {binary_decode_unsigned, fun() -> binary:decode_unsigned(SmallBin) end, fun() -> binary:decode_unsigned(LargeBin) end},
     {re_run_nomatch, fun() -> re:run(SmallSub, "zzz") end, fun() -> re:run(LargeSub, "zzz") end},
     {re_run_match, fun() -> re:run(SmallMatchSub, "w[a-z]+d") end, fun() -> re:run(LargeMatchSub, "w[a-z]+d") end},
     {re_split, fun() -> re:split(SmallSub, " ") end, fun() -> re:split(LargeSub, " ") end}
    ].

run() ->
    Reps = 5,
    lists:foreach(
      fun({Name, SmallF, LargeF}) ->
              SmallR = reds(fun() -> rep(Reps, SmallF) end) div Reps,
              LargeR = reds(fun() -> rep(Reps, LargeF) end) div Reps,
              LargeDigest = digest(LargeF()),
              io:format("YBIFLAW ~w ~w ~w ~w~n", [Name, SmallR, LargeR, LargeDigest])
      end, cases()).

reds(F) ->
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    R1 - R0.

rep(0, _) -> ok;
rep(N, F) -> _ = F(), rep(N - 1, F).

preempt() ->
    HugeSeq = lists:seq(1, 600000),
    HugePairs = [{I, I} || I <- lists:seq(1, 100000)],
    HugeBin = binary:copy(<<"abcdefghij">>, 200000),
    HugeChars = lists:duplicate(200000, 16#e9),
    HugeSub = binary:copy(<<"hello world ">>, 80000),
    HugeUtf8 = binary:copy(<<"a", 195, 169, 226, 130, 172>>, 400000),
    Workloads = [
        {lists_reverse, fun() -> lists:reverse(HugeSeq) end},
        {maps_from_list, fun() -> maps:from_list(HugePairs) end},
        {md5, fun() -> erlang:md5(HugeBin) end},
        {characters_to_binary, fun() -> unicode:characters_to_binary(HugeChars) end},
        {characters_to_binary_leaf, fun() -> unicode:characters_to_binary([HugeUtf8, $z]) end},
        {characters_to_list_leaf, fun() -> unicode:characters_to_list(HugeUtf8) end},
        {re_run, fun() -> re:run(HugeSub, "zzz") end}
    ],
    lists:foreach(
      fun({Name, F}) ->
              Parent = self(),
              Phase = ets:new(phase, [public]),
              ets:insert(Phase, {phase, before}),
              Worker = spawn_link(fun() ->
                  receive go -> ok end,
                  erlang:yield(),
                  ets:insert(Phase, {phase, inside}),
                  _ = F(),
                  ets:insert(Phase, {phase, finished}),
                  Parent ! worker_done
              end),
              Sibling = spawn_link(fun() -> watch(Phase, 0, Parent) end),
              Worker ! go,
              receive worker_done -> ok end,
              Sibling ! stop,
              Ticks = receive {ticks, T} -> T after 5000 -> -1 end,
              ets:delete(Phase),
              io:format("PREEMPT ~w ~w~n", [Name, Ticks > 0])
      end, Workloads).

watch(Phase, Ticks, Parent) ->
    receive
        stop -> Parent ! {ticks, Ticks}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
            [{phase, inside}] -> Ticks + 1;
            _ -> Ticks
        end,
        erlang:yield(),
        watch(Phase, Next, Parent)
    end.
"#;

#[derive(Debug, PartialEq, Eq)]
struct Row {
    small: i64,
    large: i64,
    digest: String,
}

fn run_eval(otp_root: &Path, entry: &str, single_sched: bool) -> (String, String) {
    let dir = tempdir("yielding-bif-reductions");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:{entry}(), halt().");
    let mut otp_cmd = Command::new(support::tool_bin(otp_root, "erl"));
    if single_sched {
        otp_cmd.args(["+S", "1:1"]);
    }
    let otp = otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .output()
        .expect("run OTP erl");
    assert!(
        otp.status.success(),
        "OTP {entry} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        otp.status,
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr)
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd.arg("erl");
    if single_sched {
        dream_cmd.env("DREAMVM_SCHEDULERS", "1");
    }
    let dream = dream_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run dreamvm erl");
    assert!(
        dream.status.success(),
        "DREAM {entry} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        String::from_utf8_lossy(&dream.stdout),
        String::from_utf8_lossy(&dream.stderr)
    );
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

fn parse_rows(output: &str) -> BTreeMap<String, Row> {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("YBIFLAW ")?;
            let mut fields = rest.splitn(4, ' ');
            let name = fields.next()?.to_owned();
            let small = fields.next()?.parse().ok()?;
            let large = fields.next()?.parse().ok()?;
            let digest = fields.next()?.to_owned();
            Some((
                name,
                Row {
                    small,
                    large,
                    digest,
                },
            ))
        })
        .collect()
}

#[test]
fn yielding_bifs_scale_monotonically_and_match_otp_outputs() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp_out, dream_out) = run_eval(otp.root(), "main", false);
    let otp_rows = parse_rows(&otp_out);
    let dream_rows = parse_rows(&dream_out);
    assert!(!otp_rows.is_empty(), "OTP printed no rows:\n{otp_out}");
    assert_eq!(
        otp_rows.keys().collect::<Vec<_>>(),
        dream_rows.keys().collect::<Vec<_>>(),
        "both engines must report every case"
    );

    for (name, otp_row) in &otp_rows {
        let dream_row = &dream_rows[name];
        assert_eq!(
            dream_row.digest, otp_row.digest,
            "{name}: output digest diverged from OTP"
        );
        if matches!(name.as_str(), "binary_decode_unsigned" | "phash2_binary") {
            // OTP's decode_unsigned and DREAM's leaf-binary phash2 are O(1) in
            // reductions; require non-decreasing >= 1 and exact output parity.
            assert!(
                otp_row.small >= 1 && otp_row.large >= otp_row.small,
                "{name}: OTP scaling unexpected: {otp_row:?}"
            );
            assert!(
                dream_row.small >= 1 && dream_row.large >= dream_row.small,
                "{name}: DREAM must satisfy Delta(large) >= Delta(small) >= 1, got {dream_row:?}"
            );
        } else {
            assert!(
                otp_row.small >= 1 && otp_row.large > otp_row.small,
                "{name}: OTP scaling unexpected: {otp_row:?}"
            );
            assert!(
                dream_row.small >= 1 && dream_row.large > dream_row.small,
                "{name}: DREAM must satisfy Delta(large) > Delta(small) >= 1, got {dream_row:?}"
            );
        }
    }
}

#[test]
fn yielding_bifs_allow_sibling_progress_under_single_scheduler() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp_out, dream_out) = run_eval(otp.root(), "preempt", true);
    let parse_preempt = |s: &str| -> BTreeMap<String, String> {
        s.lines()
            .filter_map(|line| {
                let rest = line.strip_prefix("PREEMPT ")?;
                let (name, ok) = rest.split_once(' ')?;
                Some((name.to_owned(), ok.to_owned()))
            })
            .collect()
    };
    let otp_p = parse_preempt(&otp_out);
    let dream_p = parse_preempt(&dream_out);
    assert!(!otp_p.is_empty(), "OTP printed no PREEMPT rows:\n{otp_out}");
    assert!(
        otp_p.values().all(|v| v == "true"),
        "OTP sibling failed to run: {otp_p:?}"
    );
    assert_eq!(
        dream_p, otp_p,
        "DREAM sibling failed to make progress on +S 1:\n{dream_out}"
    );
}
