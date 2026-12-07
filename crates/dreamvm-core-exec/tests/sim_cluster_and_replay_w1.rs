//! Multi-node simulator behaviour that crosses the distribution boundary: what a remote
//! spawn hands its child, when the fabric stops watching a child's exit, and what a
//! remote `DOWN` leaves behind. Uses real `.beam` bytes compiled by the pinned OTP.

#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::time::Duration;

use dreamvm_core_exec::sim_cluster_multi::{MultiNodeSimCluster, erlang_text};

const PROBE_ERL: &str = r#"-module(w1_sim_probe).
-export([spawn_options/0, refused_options/0, repeated_heap_options/0, child_info/1, demonitor_before_exit/0,
         down_retires_monitor/0, child_wait/0, ordinary_monitor_cleanup/0,
         remonitor_after_sweep/0]).

-define(PEER, 'node_y@sim').

request(Options) ->
    Ref = erts_internal:dist_spawn_request(
        ?PEER, {?MODULE, child_info, [self()]}, Options, spawn_request),
    receive
        {spawn_reply, Ref, ok, _Pid} -> ok;
        {spawn_reply, Ref, error, Reason} -> {error, Reason}
    after 1000 -> silent
    end.

%% The child reports what the receiving node gave it.
child_info(Parent) ->
    {priority, Priority} = process_info(self(), priority),
    {message_queue_data, Queue} = process_info(self(), message_queue_data),
    {group_leader, Leader} = process_info(self(), group_leader),
    {min_heap_size, MinHeap} = process_info(self(), min_heap_size),
    Parent ! {child_info, Priority, Queue, node(Leader), MinHeap}.

spawn_options() ->
    ok = request([{priority, high}, {message_queue_data, off_heap}, {min_heap_size, 600}]),
    receive
        {child_info, Priority, Queue, LeaderNode, MinHeap} ->
            {Priority, Queue, LeaderNode, MinHeap}
    after 1000 -> no_child_info
    end.

%% The receiving node accepts only process-creation options.
refused_options() ->
    [request(Options)
     || Options <- [[bogus], [{bogus, 1}], [{scheduler, 99}], [{priority, urgent}],
                    [{max_heap_size, -1}], [{link, bogus}], [{link, true}],
                    [{scheduler, 99}, {scheduler, 1}], [{min_heap_size, -1}, {min_heap_size, 1}],
                    [{priority, urgent}, {priority, low}], [{link, [bogus]}]]]
    ++ [request([{link, []}]), request([{link, [priority]}])].

%% Only the final combined heap request is checked (`erl_process.c`), so an earlier
%% value that would be refused alone is overridden by a later valid one.
repeated_heap_options() ->
    [request([{max_heap_size, 1}, {max_heap_size, 10000}]),
     request([{max_heap_size, 10000}, {max_heap_size, 1}])].

child_wait() ->
    receive stop -> ok end.

spawn_monitored() ->
    Ref = erts_internal:dist_spawn_request(
        ?PEER, {?MODULE, child_wait, []}, [monitor], spawn_request),
    receive
        {spawn_reply, Ref, ok, Pid} -> {Ref, Pid}
    after 1000 -> erlang:error(no_spawn_reply)
    end.

%% A monitor set up with erlang:monitor/2 on a child nobody else watches.
spawn_plain() ->
    Ref = erts_internal:dist_spawn_request(
        ?PEER, {?MODULE, child_wait, []}, [], spawn_request),
    receive
        {spawn_reply, Ref, ok, Pid} -> Pid
    after 1000 -> erlang:error(no_spawn_reply)
    end.

ordinary_monitor_cleanup() ->
    Pid = spawn_plain(),
    Ref = erlang:monitor(process, Pid),
    true = erlang:demonitor(Ref, [flush]),
    receive after 20 -> ok end,
    Pid ! stop,
    receive after 20 -> ok end,
    ok.

%% Monitor, demonitor, let the fabric sweep, and monitor the same child again.
remonitor_after_sweep() ->
    {Ref, Pid} = spawn_monitored(),
    true = erlang:demonitor(Ref, [flush]),
    receive after 20 -> ok end,
    Again = erlang:monitor(process, Pid),
    true = erlang:demonitor(Again, [flush]),
    receive after 20 -> ok end,
    Pid ! stop,
    receive after 20 -> ok end,
    ok.

demonitor_before_exit() ->
    {Ref, Pid} = spawn_monitored(),
    true = erlang:demonitor(Ref, [flush]),
    receive after 20 -> ok end,
    Pid ! stop,
    receive after 20 -> ok end,
    ok.

down_retires_monitor() ->
    {Ref, Pid} = spawn_monitored(),
    Pid ! stop,
    receive
        {'DOWN', Ref, process, Pid, Reason} -> {Reason, erlang:demonitor(Ref, [info])}
    after 1000 -> no_down
    end.
"#;

fn compile_probe_beam() -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let dir = tempfile::tempdir().expect("create temp dir");
    let erl_path = dir.path().join("w1_sim_probe.erl");
    std::fs::write(&erl_path, PROBE_ERL).expect("write erl");
    let mut erlc = Command::new(otp.executable("erlc").expect("erlc"));
    erlc.env("ERL_CRASH_DUMP", "/dev/null")
        .arg("+deterministic")
        .arg("-o")
        .arg(dir.path())
        .arg(&erl_path)
        .stdin(Stdio::null());
    let out = dreamvm_test_toolchain::output_bounded(&mut erlc, Duration::from_secs(120));
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.path().join("w1_sim_probe.beam")).expect("read beam")
}

/// Runs `w1_sim_probe:entry/0` on `node_x@sim` against `node_y@sim` and returns the
/// cluster with the entry's returned term rendered.
fn run_entry(entry: &str) -> (MultiNodeSimCluster, String) {
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 1, 0x5EED);
    cluster
        .load_beam_on_all_nodes(&compile_probe_beam())
        .expect("load beam");
    let pid = cluster.nodes[0].spawn_beam_mfa("w1_sim_probe", entry, &[]);
    cluster.run_until_quiescent(1_000, 20_000);
    let record = cluster.nodes[0]
        .completed_record(pid)
        .unwrap_or_else(|| panic!("{entry} did not complete"));
    let returned = record.normal_return.as_ref().unwrap_or_else(|| {
        panic!(
            "{entry} crashed: {}",
            erlang_text(&record.exit_reason, &cluster.nodes[0].atoms)
        )
    });
    let text = erlang_text(returned, &cluster.nodes[0].atoms);
    (cluster, text)
}

#[test]
fn a_remote_child_gets_the_requested_spawn_options_and_the_requesters_group_leader() {
    let (_, text) = run_entry("spawn_options");
    assert_eq!(text, "{high,off_heap,'node_x@sim',610}");
}

#[test]
fn the_receiving_node_refuses_options_it_does_not_accept() {
    let (_, text) = run_entry("refused_options");
    // Each refused list holds an invalid element, even when a valid one follows it, and
    // `{link, Opts}` takes a list of link options like OTP's `erts_link_opts`.
    assert_eq!(
        text,
        "[{error,badopt},{error,badopt},{error,badopt},{error,badopt},{error,badopt},\
         {error,badopt},{error,badopt},{error,badopt},{error,badopt},{error,badopt},\
         {error,badopt},ok,ok]"
    );
}

#[test]
fn a_repeated_heap_option_is_judged_by_its_final_value() {
    let (_, text) = run_entry("repeated_heap_options");
    assert_eq!(text, "[ok,{error,badopt}]");
}

#[test]
fn a_demonitored_child_leaves_no_exit_record_behind() {
    let (cluster, text) = run_entry("demonitor_before_exit");
    assert_eq!(text, "ok");
    assert_eq!(
        cluster.nodes[1].result_watch_and_completed_counts(),
        (0, 0),
        "node_y still watches or holds the record of a child nobody observes"
    );
}

#[test]
fn a_remote_down_retires_the_monitor_and_its_child_record() {
    let (cluster, text) = run_entry("down_retires_monitor");
    assert_eq!(text, "{normal,false}", "the DOWN must consume the monitor");
    assert_eq!(
        cluster.nodes[1].result_watch_and_completed_counts(),
        (0, 0),
        "the completed child's record outlived the DOWN that reported it"
    );
}

#[test]
fn an_ordinary_remote_monitor_leaves_no_exit_watch_behind() {
    let (cluster, text) = run_entry("ordinary_monitor_cleanup");
    assert_eq!(text, "ok");
    assert_eq!(
        cluster.nodes[1].result_watch_and_completed_counts(),
        (0, 0),
        "node_y still watches or holds the record of a process nobody monitors"
    );
}

#[test]
fn a_monitor_set_again_after_the_sweep_is_cleaned_up_too() {
    let (cluster, text) = run_entry("remonitor_after_sweep");
    assert_eq!(text, "ok");
    assert_eq!(
        cluster.nodes[1].result_watch_and_completed_counts(),
        (0, 0),
        "the second monitor's exit watch outlived the monitor"
    );
}
