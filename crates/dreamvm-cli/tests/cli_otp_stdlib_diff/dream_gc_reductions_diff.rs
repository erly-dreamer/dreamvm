//! Behavioral bounds on garbage-collection reductions and `hibernate/3`.
//!
//! Collections charge at least 1 reduction, collecting a large live set charges
//! strictly more than collecting an empty heap, and `hibernate/3` compacts the
//! heap and wakes cleanly with its preserved arguments.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::process::Command;
use support::tempdir;

const MODULE: &str = "gc_law_corpus";
const CORPUS: &str = r#"-module(gc_law_corpus).
-export([main/0, woke/2]).

main() ->
    Cases = [
        {major_self, fun major_self/1, 3000},
        {minor_self, fun minor_self/1, 3000},
        {hibernate, fun hibernate/1, 2000},
        {remote_major, fun remote_major/1, 3000},
        {remote_minor, fun remote_minor/1, 3000},
        {literal_copy, fun literal_copy/1, 3000}
    ],
    lists:foreach(
      fun({Name, F, Len}) ->
              Empty = F([]),
              Large = F(lists:seq(1, Len)),
              io:format("GCLAW ~w ~w ~w~n", [Name, Empty, Large])
      end, Cases),
    hibernate_compact_and_wake().

major_self(Keep0) ->
    run(fun() ->
                Keep = copy(Keep0),
                erlang:garbage_collect(),
                erlang:yield(),
                {reductions, R0} = process_info(self(), reductions),
                erlang:garbage_collect(),
                {reductions, R1} = process_info(self(), reductions),
                {R1 - R0, Keep}
        end).

minor_self(Keep0) ->
    run(fun() ->
                _ = process_flag(min_heap_size, 16000),
                erlang:garbage_collect(),
                Keep = copy(Keep0),
                erlang:yield(),
                {reductions, R0} = process_info(self(), reductions),
                erlang:garbage_collect(self(), [{type, minor}]),
                {reductions, R1} = process_info(self(), reductions),
                {R1 - R0, Keep}
        end).

hibernate(Keep0) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = copy(Keep0),
                        erlang:garbage_collect(),
                        Parent ! {ready, self()},
                        receive go -> ok end,
                        erlang:hibernate(?MODULE, woke, [Keep, Parent])
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    Pid ! go,
    timer:sleep(50),
    wait_waiting(Pid),
    {reductions, R1} = process_info(Pid, reductions),
    exit(Pid, kill),
    R1 - R0.

woke(Keep, Parent) ->
    receive
        {wake, Tag} -> Parent ! {woke, self(), Tag, Keep};
        stop -> ok
    end.

remote_major(Keep) -> remote_cost(Keep, []).
remote_minor(Keep) -> remote_cost(Keep, [{type, minor}]).

remote_cost(Keep0, Opts) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        Keep = copy(Keep0),
                        erlang:garbage_collect(),
                        Parent ! {ready, self()},
                        receive stop -> length(Keep) end
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    true = erlang:garbage_collect(Pid, Opts),
    {reductions, R1} = process_info(Pid, reductions),
    Pid ! stop,
    R1 - R0.

literal_copy(Keep) ->
    persistent_term:put(gc_law_corpus, {Keep}),
    Parent = self(),
    Pid = spawn(fun() ->
                        Held = persistent_term:get(gc_law_corpus),
                        Parent ! {ready, self()},
                        receive stop -> tuple_size(Held) end
                end),
    receive {ready, Pid} -> ok end,
    wait_waiting(Pid),
    {reductions, R0} = process_info(Pid, reductions),
    persistent_term:erase(gc_law_corpus),
    timer:sleep(200),
    {reductions, R1} = process_info(Pid, reductions),
    Pid ! stop,
    R1 - R0.

hibernate_compact_and_wake() ->
    Parent = self(),
    Expected = lists:seq(1, 200),
    Pid = spawn(fun() ->
                        %% Build transient garbage so the heap grows before hibernation.
                        Garbage = lists:seq(1, 20000),
                        _ = length(Garbage),
                        {heap_size, Before} = process_info(self(), heap_size),
                        Keep = copy(Expected),
                        Parent ! {pre_hib, self(), Before},
                        receive go -> ok end,
                        erlang:hibernate(?MODULE, woke, [Keep, Parent])
                end),
    BeforeHeap = receive {pre_hib, Pid, H} -> H end,
    wait_waiting(Pid),
    Pid ! go,
    timer:sleep(50),
    wait_waiting(Pid),
    {total_heap_size, HibTotal} = process_info(Pid, total_heap_size),
    Pid ! {wake, ok},
    WokeOk = receive
                 {woke, Pid, ok, Got} -> Got =:= Expected
             after 5000 -> false
             end,
    io:format("HIBERNATE ~w ~w~n", [HibTotal < BeforeHeap, WokeOk]).

copy(List) -> [X || X <- List].

wait_waiting(Pid) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> timer:sleep(1), wait_waiting(Pid)
    end.

run(F) ->
    Parent = self(),
    Pid = spawn(fun() -> Parent ! {self(), F()} end),
    receive {Pid, {R, _Keep}} -> R end.
"#;

/// `(empty_reds, large_reds)` by case name.
fn rows(output: &[u8]) -> BTreeMap<String, (i64, i64)> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let mut fields = line.strip_prefix("GCLAW ")?.split_whitespace();
            let case = fields.next()?.to_owned();
            let empty = fields.next()?.parse().ok()?;
            let large = fields.next()?.parse().ok()?;
            Some((case, (empty, large)))
        })
        .collect()
}

fn check_gc_laws(label: &str, output: &[u8]) {
    let text = String::from_utf8_lossy(output);
    let parsed = rows(output);
    assert_eq!(parsed.len(), 6, "{label}: expected 6 GC cases:\n{text}");
    for (case, (empty, large)) in &parsed {
        if case != "literal_copy" {
            assert!(
                *empty >= 1,
                "{label} {case}: collecting an empty heap must charge >= 1 reduction, got {empty}\n{text}"
            );
        }
        assert!(
            *large > *empty,
            "{label} {case}: collecting a large live set ({large}) must charge strictly more than empty ({empty})\n{text}"
        );
    }
    assert!(
        text.lines().any(|l| l == "HIBERNATE true true"),
        "{label}: hibernate must compact the heap and wake cleanly:\n{text}"
    );
}

#[test]
fn collections_charge_bounded_reductions_and_hibernate_compacts_and_wakes() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let otp_root = otp.root();
    let dir = tempdir("gc-reductions");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let wall = std::time::Duration::from_secs(30);
    let expected = support::output_bounded(
        Command::new(support::tool_bin(otp_root, "erl"))
            .args(["+S", "1:1", "-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval]),
        wall,
    );
    assert!(
        expected.status.success(),
        "OTP probe failed: {:?}",
        expected
    );
    check_gc_laws("OTP", &expected.stdout);

    let actual = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("erl")
            .args(["-noshell", "-pa"])
            .arg(&*dir)
            .args(["-eval", &eval])
            .env("DREAMVM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
        wall,
    );
    assert!(actual.status.success(), "DREAM probe failed: {:?}", actual);
    check_gc_laws("DREAM", &actual.stdout);
}
