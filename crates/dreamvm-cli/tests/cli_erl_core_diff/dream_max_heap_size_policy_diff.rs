//! Process-owned `max_heap_size` behavioral policy differential.
//!
//! Verifies observable `max_heap_size` contracts without pinning ERTS word
//! counts, `mbuf_size` fragment splits, 60-bit small-integer boxing edges, or
//! unsorted `GC_INFO_KEYS` ordering:
//! - `kill => true` terminates processes exceeding `max_heap_size` via live
//!   heap growth, on-heap mailbox growth, or `include_shared_binaries`;
//! - processes comfortably under the limit, discarding garbage churn, or using
//!   `kill => false` survive and complete normally;
//! - `gc_max_heap_size` trace events carry valid non-negative integer info;
//! - `persistent_term` literal release (replace/erase, resident and unread
//!   messages) preserves values and alias identity across collections.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "max_heap_size_policy_probe";
const BEHAVIORAL_MODULE: &str = "max_heap_size_behavioral_probe";

const BEHAVIORAL_SRC: &str = r#"
-module(max_heap_size_behavioral_probe).
-export([live_and_kill_flag/0, trace_kill_events/0, shared_binaries_policy/0,
         persistent_release_preserves_values/0, shared_map_binary_age_check/0]).

live_and_kill_flag() ->
    [live_probe(1000, true),
     live_probe(20000, true),
     live_probe(20000, false)].

live_probe(ConsCount, Kill) ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Data = lists:seq(1, ConsCount),
        process_flag(max_heap_size,
                     #{size => 8192, kill => Kill, error_logger => false}),
        Parent ! {ready, self()},
        receive
            done -> Parent ! {survived, self(), length(Data), hd(Data), lists:last(Data)}
        end
    end),
    receive
        {ready, Pid} ->
            _ = try erlang:garbage_collect(Pid) catch _:_ -> false end,
            case is_process_alive(Pid) of
                true ->
                    Pid ! done,
                    receive
                        {survived, Pid, Len, First, Last} ->
                            receive
                                {'DOWN', Ref, process, Pid, normal} ->
                                    {alive, Len =:= ConsCount, First =:= 1, Last =:= ConsCount}
                            after 5000 -> error(down_timeout) end
                    after 5000 ->
                        receive {'DOWN', Ref, process, Pid, Reason} -> Reason
                        after 5000 -> error(survived_timeout) end
                    end;
                false ->
                    receive {'DOWN', Ref, process, Pid, Reason} -> Reason
                    after 5000 -> error(killed_timeout) end
            end;
        {'DOWN', Ref, process, Pid, Reason} ->
            Reason
    after 5000 -> error(ready_timeout)
    end.

trace_kill_events() ->
    {remote_kill(8192), self_kill(8192)}.

remote_kill(Limit) ->
    Parent = self(),
    Tracer = spawn(fun() -> collect_events([]) end),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Data = lists:seq(1, 20000),
        process_flag(max_heap_size,
                     #{size => Limit, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        receive stop -> length(Data) end
    end),
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    _ = erlang:garbage_collect(Pid),
    Reason = receive {'DOWN', Monitor, process, Pid, R} -> R
             after 5000 -> error(down_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(barrier_timeout) end,
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(tracer_timeout) end,
    {Reason, has_valid_max_heap_event(Pid, Events)}.

self_kill(Limit) ->
    Parent = self(),
    Tracer = spawn(fun() -> collect_events([]) end),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Data = lists:seq(1, 20000),
        process_flag(max_heap_size,
                     #{size => Limit, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        receive collect -> ok after 5000 -> error(collect_timeout) end,
        _ = erlang:garbage_collect(),
        Parent ! {unexpected, length(Data)}
    end),
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Pid ! collect,
    Reason = receive {'DOWN', Monitor, process, Pid, R} -> R
             after 5000 -> error(down_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(barrier_timeout) end,
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(tracer_timeout) end,
    {Reason, has_valid_max_heap_event(Pid, Events)}.

collect_events(Acc) ->
    receive
        {finish, Parent} -> Parent ! {events, self(), lists:reverse(Acc)};
        Event -> collect_events([Event | Acc])
    end.

has_valid_max_heap_event(Pid, Events) ->
    MaxEvents = [Info || {trace, P, gc_max_heap_size, Info} <- Events, P =:= Pid],
    MaxEvents =/= [] andalso lists:all(fun(Info) ->
        is_list(Info) andalso Info =/= [] andalso
            lists:all(fun({K, V}) -> is_atom(K) andalso is_integer(V) andalso V >= 0 end, Info)
    end, MaxEvents).

shared_binaries_policy() ->
    [shared_bin_probe(Mode, Include) || Mode <- [on_heap, off_heap], Include <- [false, true]].

shared_bin_probe(Mode, Include) ->
    BigBin = binary:copy(<<73>>, 1600000),
    ExpectedCrc = erlang:crc32(BigBin),
    Parent = self(),
    {Pid, Monitor} = spawn_opt(fun() ->
        B = BigBin,
        process_flag(max_heap_size, #{size => 100000, kill => true,
            error_logger => false, include_shared_binaries => Include}),
        Parent ! {ready, self()},
        receive
            check ->
                true = erlang:garbage_collect(),
                Parent ! {ok, self(), byte_size(B), erlang:crc32(B)}
        end
    end, [monitor, {message_queue_data, Mode}]),
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    Pid ! check,
    receive
        {ok, Pid, Size, Crc} ->
            receive {'DOWN', Monitor, process, Pid, normal} ->
                {Mode, Include, survived, Size =:= 1600000, Crc =:= ExpectedCrc}
            after 5000 -> error(down_timeout) end;
        {'DOWN', Monitor, process, Pid, Reason} ->
            {Mode, Include, Reason}
    after 5000 -> error(shared_bin_timeout)
    end.

persistent_release_preserves_values() ->
    [persistent_release_case(Mode, QMode) || Mode <- [replace, erase], QMode <- [on_heap, off_heap]].

persistent_release_case(Mode, QMode) ->
    Key = {?MODULE, release_case, Mode, QMode},
    Bin = binary:copy(<<7>>, 1024),
    Alias = {erlang:unique_integer([positive])},
    Payload = {retained, Bin, Alias, Alias},
    ok = persistent_term:put(Key, Payload),
    Orig = persistent_term:get(Key),
    Parent = self(),
    {Pid, Monitor} = spawn_opt(fun() ->
        Resident = persistent_term:get(Key),
        Parent ! {ready, self()},
        receive
            inspect ->
                Unread = receive {msg, M} -> M after 5000 -> error(msg_timeout) end,
                true = erlang:garbage_collect(),
                true = erlang:garbage_collect(self(), [{type, minor}]),
                {_, _, UA1, UA2} = Unread,
                {_, _, RA1, RA2} = Resident,
                Parent ! {report, self(),
                          Resident =:= Payload andalso Unread =:= Payload andalso
                          erts_debug:same(RA1, RA2) andalso erts_debug:same(UA1, UA2)}
        end
    end, [monitor, {message_queue_data, QMode}]),
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    Pid ! {msg, Orig},
    case Mode of
        replace -> ok = persistent_term:put(Key, replaced);
        erase -> true = persistent_term:erase(Key)
    end,
    Pid ! inspect,
    Ok = receive {report, Pid, R} -> R after 5000 -> error(report_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok after 5000 -> error(down_timeout) end,
    _ = persistent_term:erase(Key),
    {Mode, QMode, Ok}.

shared_map_binary_age_check() ->
    {{B1, O1}, {B2, O2}, {B3, O3}, {B4, O4}, Identity} =
        max_heap_size_policy_probe:shared_map_binary_age(),
    {B1 + O1 > 0, B2 + O2 > 0, B3 + O3 > 0, B4 + O4 > 0, Identity}.
"#;

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn compare_entry(entry: &str, expected: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("max-heap-policy");
    let fixture = directory.join(format!("{MODULE}.beam"));
    std::fs::write(
        &fixture,
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage only the committed max-heap policy fixture");

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args([
            "-eval",
            &format!("io:format(\"~0p~n\", [{MODULE}:{entry}()]), halt(0)."),
        ]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );
    assert_eq!(
        compact(&oracle.stdout),
        expected,
        "pinned max-heap {entry} oracle changed\nstderr:\n{}",
        oracle.stderr
    );

    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(&fixture)
        .arg(format!("{MODULE}:{entry}/0"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "max-heap {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

fn compare_behavioral(entry: &str, expected: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("max-heap-behavioral");
    std::fs::write(
        directory.join(format!("{MODULE}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage fixture");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &directory,
        &[(BEHAVIORAL_MODULE, BEHAVIORAL_SRC)],
    );
    let eval = format!("io:format(\"~0p~n\", [{BEHAVIORAL_MODULE}:{entry}()]), halt(0).");

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.stdout,
        oracle.stderr
    );
    assert_eq!(compact(&oracle.stdout), expected, "OTP oracle drifted");

    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "+S", "1:1", "-noshell", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "DREAM behavioral {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

#[test]
fn live_data_enforces_max_heap_size_and_kill_flag() {
    compare_behavioral(
        "live_and_kill_flag",
        "[{alive,true,true,true},killed,{alive,true,true,true}]",
    );
}

#[test]
fn discarded_allocation_churn_matches_otp() {
    compare_entry(
        "churn",
        "[{1,normal},{10,normal},{100,normal},{1000,normal}]",
    );
}

#[test]
fn remote_and_self_max_heap_kill_emit_valid_gc_max_heap_size_events() {
    compare_behavioral("trace_kill_events", "{{killed,true},{killed,true}}");
}

#[test]
fn include_shared_binaries_enforces_max_heap_size_limit() {
    compare_behavioral(
        "shared_binaries_policy",
        "[{on_heap,false,survived,true,true},{on_heap,true,killed},\
          {off_heap,false,survived,true,true},{off_heap,true,killed}]",
    );
}

#[test]
fn persistent_term_release_preserves_resident_and_unread_values() {
    compare_behavioral(
        "persistent_release_preserves_values",
        "[{replace,on_heap,true},{replace,off_heap,true},\
          {erase,on_heap,true},{erase,off_heap,true}]",
    );
}

#[test]
fn shared_map_binary_shell_retains_vheap_and_identity() {
    compare_behavioral(
        "shared_map_binary_age_check",
        "{true,true,true,true,{true,true,1024,40,41}}",
    );
}

#[test]
fn copied_map_binary_shells_retain_distinct_source_identities() {
    compare_entry(
        "copied_map_aliases",
        "{{true,true,true,true,true},{false,false,false,true,true}}",
    );
}

#[test]
fn persistent_map_lookup_retains_global_identity_without_binary_charge() {
    compare_entry(
        "persistent_map_binary_origin",
        "{{true,true,true,1024,41},{0,0}}",
    );
}

#[test]
fn persistent_snapshot_copies_keys_and_borrows_values() {
    compare_entry(
        "persistent_snapshot_binary_origin",
        "{{false,false,false,false,true,true},true,1024,1024,41,41}",
    );
}

#[test]
fn persistent_value_retains_identity_and_survives_binding_retirement() {
    compare_entry(
        "persistent_retained_value_origin",
        "[{replace,{{true,true},{true,true},true,true,1024,41}},\
          {erase,{{true,true},{true,true},true,true,1024,41}}]",
    );
}

#[test]
fn internal_identity_roundtrips_remain_immediate() {
    compare_entry(
        "identity_immediate_roundtrips",
        "[{pid,{true,true,0}},{port,{true,true,0}}]",
    );
}

#[test]
fn independently_produced_internal_identities_remain_immediate() {
    compare_entry("identity_independent_immediates", "{true,true}");
}

#[test]
fn persistent_writes_copy_global_inputs_and_preserve_equal_put_identity() {
    compare_entry(
        "persistent_mutation_origins",
        "{{false,false,true},{false,false,false,false,true},{true,true},true}",
    );
}

#[test]
fn persistent_write_copies_literal_edges_and_preserves_runtime_aliases() {
    compare_entry(
        "persistent_literal_copy_origins",
        "{{true,false},{true,true},{true,false,false},true,true}",
    );
}

#[test]
fn persistent_map_heads_keep_original_identity_and_copy_across_bindings() {
    compare_entry(
        "persistent_map_head_origins",
        "{{true,true,true,true,false,false,true,true,true},\
         {false,false,false,false,false,true,true,true}}",
    );
}

#[test]
fn magic_backing_counts_toward_shared_heap_limit() {
    compare_entry(
        "magic_backing_limits",
        concat!(
            "[{atomics,100,false,completed},{atomics,100,true,completed},",
            "{atomics,200000,false,completed},{atomics,200000,true,killed},",
            "{counters,100,false,completed},{counters,100,true,completed},",
            "{counters,200000,false,completed},{counters,200000,true,killed},",
            "{write_concurrency,100,false,completed},{write_concurrency,100,true,completed},",
            "{write_concurrency,200000,false,completed},{write_concurrency,200000,true,killed}]",
        ),
    );
}

#[test]
fn recovered_magic_backing_counts_toward_shared_heap_limit() {
    compare_entry("magic_recovery_limits", "[{false,completed},{true,killed}]");
}
