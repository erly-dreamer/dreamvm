//! `term_to_binary/1` and `binary_to_term/1` preserve exact round-trip values,
//! scale reductions monotonically with term size (binary ENCODING is the
//! documented exception: OTP copies a contiguous binary in O(1) reductions),
//! and let a sibling collect scheduler ticks within the window the probe
//! measures around a huge codec call: from the worker publishing its `inside`
//! phase marker until it publishes `finished` (so it covers a little of the
//! wrapper on both sides of `F()` itself), under `+S 1`.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const MODULE: &str = "etf_law_corpus";
const CORPUS: &str = r#"-module(etf_law_corpus).
-export([main/0, preempt/0]).

main() ->
    Parent = self(),
    spawn_opt(fun() -> run(), Parent ! done end,
              [{min_heap_size, 4000000}, {min_bin_vheap_size, 400000000}]),
    receive done -> ok end.

digest(M) when is_map(M) ->
    {map, map_size(M), erlang:phash2(lists:sort(maps:to_list(M)))};
digest(T) ->
    {term, erlang:phash2(T)}.

shapes() ->
    Small = 16,
    Large = 4000,
    [
     {list_small, lists:seq(1, Small), lists:seq(1, Large)},
      {list_big_ints, [(1 bsl 80) + I || I <- lists:seq(1, Small)],
                      [(1 bsl 80) + I || I <- lists:seq(1, Large)]},
     {tuples_of_two, [{I, I} || I <- lists:seq(1, Small)],
                     [{I, I} || I <- lists:seq(1, Large)]},
     {nested_tuple_chain, lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, Small)),
                          lists:foldl(fun(I, A) -> {I, A} end, nil, lists:seq(1, Large))},
     {string, lists:duplicate(Small, $a), lists:duplicate(5000, $a)},
     {binary, binary:copy(<<"x">>, Small), binary:copy(<<"x">>, 262144)},
     {list_atoms, lists:duplicate(Small, abc), lists:duplicate(Large, abc)},
     {list_floats, [I * 1.5 || I <- lists:seq(1, Small)],
                   [I * 1.5 || I <- lists:seq(1, Large)]},
     {map, maps:from_list([{I, I} || I <- lists:seq(1, Small)]),
           maps:from_list([{I, I} || I <- lists:seq(1, 1000)])},
     {list_binaries, [<<I:32>> || I <- lists:seq(1, Small)],
                     [<<I:32>> || I <- lists:seq(1, Large)]}
    ].

run() ->
    Reps = 10,
    lists:foreach(
      fun({Name, SmallTerm, LargeTerm}) ->
              SmallBin = term_to_binary(SmallTerm),
              LargeBin = term_to_binary(LargeTerm),
              SmallDecoded = binary_to_term(SmallBin),
              LargeDecoded = binary_to_term(LargeBin),
              true = (SmallDecoded =:= SmallTerm),
              true = (LargeDecoded =:= LargeTerm),
              erlang:garbage_collect(),
              SmallT2b = reds(fun() -> rep(Reps, fun() -> term_to_binary(SmallTerm) end) end) div Reps,
              erlang:garbage_collect(),
              LargeT2b = reds(fun() -> rep(Reps, fun() -> term_to_binary(LargeTerm) end) end) div Reps,
              erlang:garbage_collect(),
              SmallB2t = reds(fun() -> rep(Reps, fun() -> binary_to_term(SmallBin) end) end) div Reps,
              erlang:garbage_collect(),
              LargeB2t = reds(fun() -> rep(Reps, fun() -> binary_to_term(LargeBin) end) end) div Reps,
              io:format("ETFLAW ~w ~w ~w ~w ~w ~w~n",
                        [Name, SmallT2b, LargeT2b, SmallB2t, LargeB2t, digest(LargeDecoded)])
      end, shapes()).

reds(F) ->
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    R1 - R0.

rep(0, _) -> ok;
rep(N, F) -> _ = F(), rep(N - 1, F).

preempt() ->
    Huge = [{I, I} || I <- lists:seq(1, 200000)],
    HugeBin = term_to_binary(Huge),
    [run_preempt(t2b, fun() -> term_to_binary(Huge) end),
     run_preempt(b2t, fun() -> binary_to_term(HugeBin) end)],
    ok.

run_preempt(Name, F) ->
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
    io:format("PREEMPT ~w ~w~n", [Name, Ticks > 0]).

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
    small_t2b: i64,
    large_t2b: i64,
    small_b2t: i64,
    large_b2t: i64,
    digest: String,
}

fn run_eval(otp_root: &Path, entry: &str, single_sched: bool) -> (String, String) {
    let dir = tempdir("etf-reductions");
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
            let rest = line.strip_prefix("ETFLAW ")?;
            let mut fields = rest.splitn(6, ' ');
            let name = fields.next()?.to_owned();
            let small_t2b = fields.next()?.parse().ok()?;
            let large_t2b = fields.next()?.parse().ok()?;
            let small_b2t = fields.next()?.parse().ok()?;
            let large_b2t = fields.next()?.parse().ok()?;
            let digest = fields.next()?.to_owned();
            Some((
                name,
                Row {
                    small_t2b,
                    large_t2b,
                    small_b2t,
                    large_b2t,
                    digest,
                },
            ))
        })
        .collect()
}

#[test]
fn etf_codecs_round_trip_and_scale_monotonically() {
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
        "both engines must report every shape"
    );

    for (name, otp_row) in &otp_rows {
        let dream_row = &dream_rows[name];
        assert_eq!(
            dream_row.digest, otp_row.digest,
            "{name}: round-trip value digest diverged from OTP"
        );
        if name == "binary" {
            // OTP encodes a single contiguous binary in O(1) reductions while
            // decoding scales with byte length.
            assert!(
                otp_row.small_t2b >= 1 && otp_row.large_t2b >= 1,
                "{name}: OTP term_to_binary unexpected: {otp_row:?}"
            );
            assert!(
                dream_row.small_t2b >= 1 && dream_row.large_t2b >= 1,
                "{name}: DREAM term_to_binary unexpected: {dream_row:?}"
            );
        } else {
            assert!(
                otp_row.small_t2b >= 1 && otp_row.large_t2b > otp_row.small_t2b,
                "{name}: OTP term_to_binary scaling unexpected: {otp_row:?}"
            );
            assert!(
                dream_row.small_t2b >= 1 && dream_row.large_t2b > dream_row.small_t2b,
                "{name}: DREAM term_to_binary must scale monotonically: {dream_row:?}"
            );
        }
        assert!(
            otp_row.small_b2t >= 1 && otp_row.large_b2t > otp_row.small_b2t,
            "{name}: OTP binary_to_term scaling unexpected: {otp_row:?}"
        );
        assert!(
            dream_row.small_b2t >= 1 && dream_row.large_b2t > dream_row.small_b2t,
            "{name}: DREAM binary_to_term must scale monotonically: {dream_row:?}"
        );
    }
}

#[test]
fn etf_codecs_do_not_starve_a_sibling_on_huge_terms() {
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
    assert_eq!(
        otp_p.len(),
        2,
        "OTP printed both ETF preempt cases:\n{otp_out}"
    );
    assert!(
        otp_p.values().all(|v| v == "true"),
        "OTP sibling starved: {otp_p:?}"
    );
    assert_eq!(
        dream_p, otp_p,
        "DREAM sibling got no ticks in the measured window (from the worker's \
         `inside` marker to its `finished` marker, which wraps the huge ETF \
         codec call with a little slack on both sides):\n{dream_out}"
    );
}
