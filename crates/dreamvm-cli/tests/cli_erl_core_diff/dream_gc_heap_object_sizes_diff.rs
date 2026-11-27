//! Collected and promoted heap objects scale linearly with object count and
//! reclaim back toward baseline once dropped.
//!
//! Rather than pinning C BEAM's exact per-type struct word sizes, this probe
//! checks across all 16 boxed/identity/binary object kinds that:
//! - holding 40 objects takes strictly more heap space than holding 10 objects,
//!   which takes strictly more than baseline (0 objects), both after a full
//!   sweep (`recent_size`) and after minor promotion (`old_heap_size`);
//! - `size(40) - size(0)` stays linearly proportional to `size(10) - size(0)`;
//! - dropping the objects and running GC reclaims memory back toward baseline.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "gc_heap_object_scaling";

const PROBE_SRC: &str = r#"
-module(gc_heap_object_scaling).
-export([run/0, worker/2]).

-define(NODE, <<119, 9, "peer@host">>).

run() ->
    Kinds = [tuple, float, bignum, heap_bin, refc_bin, flatmap,
             local_fun, local_ref, sub_bin, ext_pid, ext_port,
             ext_ref1, ext_ref2, ext_ref3, ext_ref4, ext_ref5],
    [check_kind(K) || K <- Kinds].

check_kind(Kind) ->
    {R0, O0, _} = measure(Kind, 0),
    {R10, O10, _} = measure(Kind, 10),
    {R40, O40, _} = measure(Kind, 40),
    {AfterRecent, AfterOld} = measure_drop(Kind, 40),
    D10 = R10 - R0,
    D40 = R40 - R0,
    MonotonicRecent = (R40 > R10) andalso (R10 > R0),
    MonotonicOld = (O40 > O10) andalso (O10 > O0),
    Linear = (D40 >= 2 * D10) andalso (D40 =< 6 * D10 + 32),
    Reclaimed = (AfterRecent + AfterOld) < R40 andalso (AfterRecent + AfterOld) =< (R0 + O0 + 32),
    {Kind, MonotonicRecent, MonotonicOld, Linear, Reclaimed}.

measure(Kind, Count) ->
    Pid = spawn(?MODULE, worker, [self(), {hold, Kind, Count}]),
    {_, _, [_, O1, R1]} = step(Pid),
    {_, _, [_, O2, _]} = step(Pid),
    Pid ! next,
    _ = O1,
    {R1, O2, R1}.

measure_drop(Kind, Count) ->
    Pid = spawn(?MODULE, worker, [self(), {drop, Kind, Count}]),
    {H, O} = receive {Pid, dropped, Info} -> Info after 30000 -> exit(timeout) end,
    {H, O}.

step(Pid) ->
    receive {Pid, collected} -> ok after 30000 -> exit(timeout) end,
    [{heap_size, H}, {total_heap_size, T}, {garbage_collection_info, G}] =
        process_info(Pid, [heap_size, total_heap_size, garbage_collection_info]),
    Pid ! next,
    {H, T, [proplists:get_value(K, G) || K <- [heap_size, old_heap_size, recent_size]]}.

worker(Parent, {hold, Kind, Count}) ->
    Terms = build_terms(Kind, Count),
    erlang:garbage_collect(),
    Parent ! {self(), collected},
    receive next -> ok end,
    erlang:garbage_collect(self(), [{type, minor}]),
    Parent ! {self(), collected},
    receive next -> ok end,
    receive next -> length(Terms) end;
worker(Parent, {drop, Kind, Count}) ->
    _ = hold_and_promote(Kind, Count),
    erlang:garbage_collect(),
    erlang:garbage_collect(self(), [{type, minor}]),
    {garbage_collection_info, G} = process_info(self(), garbage_collection_info),
    Parent ! {self(), dropped,
              {proplists:get_value(recent_size, G), proplists:get_value(old_heap_size, G)}}.

hold_and_promote(Kind, Count) ->
    Terms = build_terms(Kind, Count),
    erlang:garbage_collect(),
    erlang:garbage_collect(self(), [{type, minor}]),
    length(Terms).

build_terms(_Kind, 0) -> [];
build_terms(Kind, Count) -> [term(Kind, I) || I <- lists:seq(1, Count)].

term(tuple, I) -> {I};
term(float, I) -> I * 1.5;
term(bignum, I) -> I + (1 bsl 70);
term(heap_bin, I) -> <<I:64, I:64>>;
term(refc_bin, I) -> binary:copy(<<I:8>>, 100);
term(flatmap, I) -> #{a => I, b => I};
term(local_fun, I) -> fun() -> I end;
term(local_ref, _) -> make_ref();
term(sub_bin, I) -> binary:part(binary:copy(<<I:8>>, 200), 1, 150);
term(ext_pid, I) -> binary_to_term(<<131, 88, ?NODE/binary, I:32, 0:32, 7:32>>);
term(ext_port, I) -> binary_to_term(<<131, 120, ?NODE/binary, I:64, 7:32>>);
term(ext_ref1, I) -> ext_ref([I]);
term(ext_ref2, I) -> ext_ref([I, 2]);
term(ext_ref3, I) -> ext_ref([I, 2, 3]);
term(ext_ref4, I) -> ext_ref([I, 2, 3, 4]);
term(ext_ref5, I) -> ext_ref([I, 2, 3, 4, 5]).

ext_ref(Ids) ->
    binary_to_term(<<131, 90, (length(Ids)):16, ?NODE/binary, 7:32,
                     << <<Id:32>> || Id <- Ids >>/binary>>).
"#;

fn compact(output: &str) -> String {
    output.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn collected_and_promoted_objects_scale_linearly_and_reclaim() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = support::tempdir("gc-heap-object-sizes");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, PROBE_SRC)],
    );
    let eval = format!("io:format(\"~w~n\", [{MODULE}:run()]), halt(0).");

    let mut otp_cmd = Command::new(otp.executable("erl").expect("pinned erl"));
    otp_cmd
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&*dir)
        .args(["-eval", &eval]);
    let oracle = support::run_bounded(otp_cmd, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM probe failed\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .args(["erl", "+S", "1:1", "-noshell", "-pz"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream_cmd, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe failed\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );

    let expected = "[{tuple,true,true,true,true},{float,true,true,true,true},\
        {bignum,true,true,true,true},{heap_bin,true,true,true,true},\
        {refc_bin,true,true,true,true},{flatmap,true,true,true,true},\
        {local_fun,true,true,true,true},{local_ref,true,true,true,true},\
        {sub_bin,true,true,true,true},{ext_pid,true,true,true,true},\
        {ext_port,true,true,true,true},{ext_ref1,true,true,true,true},\
        {ext_ref2,true,true,true,true},{ext_ref3,true,true,true,true},\
        {ext_ref4,true,true,true,true},{ext_ref5,true,true,true,true}]";

    assert_eq!(
        compact(&oracle.stdout),
        expected,
        "OTP oracle sanity failed"
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "DREAM object scaling / reclamation diverged from OTP"
    );
}
