//! Tracer custody of the `dist_spawn_seq_probe` fixture under the pinned OTP.
//!
//! Three socket-free properties over `Peer = node()`, all identified by the
//! tracer's initial call so unrelated process churn cannot mask a leak:
//!
//! * a failed remote-tracer acquisition (a peer that is not a node) leaves
//!   zero live probe tracers behind;
//! * the remote tracer is acquired before any local tracer exists -- a fake
//!   `erpc` module in the scratch directory shadows the kernel module and
//!   holds the remote spawn, so a local-first BEAM would already show a
//!   live tracer while the acquisition is blocked;
//! * a blocked remote setter call times out at the bounded 5000 ms erpc
//!   deadline, fails the entry with `{erpc, timeout}`, leaves zero live
//!   tracers, and performs both production resets -- a stub `seq_trace` in
//!   the scratch directory (installed over `code:unstick_mod/1`) blocks on
//!   its second tracer while accepting the first, and records every reset;
//! * an erpc spawn that times out can orphan the remote startup entry, so
//!   the entry holds a 5500 ms lease and self-terminates: the orphaning
//!   timeout leaves zero live tracers of either shape;
//! * a local tracer spawn that raises `system_limit` under a saturated
//!   process table preserves the system tracer the node already had and
//!   still exits the acquired remote tracer.

use crate::{compile_probe, require_pinned_otp, run_probe, run_probe_with_args, stage_fixtures};

const PROBE_MODULE: &str = "dist_spawn_seq_tracer_probe";
const SPAWN_SEQ_MODULE: &str = "dist_spawn_seq_probe";

const PROBE_SRC: &str = r#"-module(dist_spawn_seq_tracer_probe).
-export([tracer_guard/0, remote_first_acquisition/0, remote_setter_bounded/0,
         leased_remote_tracer/0, system_limit_preserves_foreign_tracer/0,
         parked_worker/0]).

%% A failed remote-tracer acquisition (a peer that is not a node) must leave
%% zero live probe tracers. Tracers are counted by their initial call, so
%% unrelated process churn cannot mask a leak.
tracer_guard() ->
    Caught = try dist_spawn_seq_probe:run_graph(42) of
        _ -> ran
    catch Class:Reason -> {Class, Reason}
    end,
    timer:sleep(200),
    {Caught, live_tracers()}.

%% While the remote tracer acquisition is held by the fake erpc (the local
%% spawn must wait for it), no tracer process may exist at the 100 ms mark:
%% the local tracer is only spawned after the remote acquisition succeeds.
%% The held acquisition then fails the entry.
remote_first_acquisition() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {module, erpc} = code:ensure_loaded(erpc),
    true = code:unstick_mod(erpc),
    {module, erpc} = code:load_abs(filename:join(Dir, "erpc")),
    persistent_term:put({erpc, mock}, hold_spawn),
    Parent = self(),
    spawn(fun() ->
        timer:sleep(100),
        Parent ! {at_100ms, live_tracers()}
    end),
    Outcome = try dist_spawn_seq_probe:run_graph(node()) of
        _ -> completed
    catch Class:Reason -> {raised, Class, reason_kind(Reason)}
    end,
    Found = receive {at_100ms, Count} -> Count after 2000 -> unseen end,
    {Found, Outcome}.

%% Both tracer shapes: the activated tracer/1 and the leased
%% remote_tracer/0 startup entry.
live_tracers() ->
    Tracer = {initial_call, {dist_spawn_seq_probe, tracer, 1}},
    Entry = {initial_call, {dist_spawn_seq_probe, remote_tracer, 0}},
    length([P || P <- erlang:processes(),
                 erlang:process_info(P, initial_call) =:= Tracer orelse
                     erlang:process_info(P, initial_call) =:= Entry]).

%% The stub seq_trace accepts the local tracer, blocks the second
%% set_system_tracer call (the remote tracer) forever, and accepts the
%% reset, so the bounded erpc call must time out at its own 5000 ms
%% deadline, fail the entry with {erpc, timeout}, leave zero live tracers,
%% and leave the tracer reset.
remote_setter_bounded() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {module, seq_trace} = code:ensure_loaded(seq_trace),
    true = code:unstick_mod(seq_trace),
    {module, seq_trace} = code:load_abs(filename:join(Dir, "seq_trace")),
    Started = erlang:monotonic_time(millisecond),
    Outcome = try dist_spawn_seq_probe:run_graph(node()) of
        _ -> completed
    catch Class:Reason -> {raised, Class, reason_kind(Reason)}
    end,
    Elapsed = erlang:monotonic_time(millisecond) - Started,
    Live = live_tracers(),
    %% The stub recorded both production resets -- the local reset and the
    %% remote erpc reset -- before run_graph finished.
    Resets = persistent_term:get({seq_trace_stub, false_resets}, 0),
    {Outcome, Elapsed < 6500, Live, Resets}.

%% An erpc spawn that times out can still have created the remote tracer
%% on the peer: the mock spawns dist_spawn_seq_probe:remote_tracer/0 for
%% real and then raises the timeout without ever returning the pid. The
%% leased startup entry must self-terminate inside its 5500 ms window, so
%% after settling past the lease no tracer process of either shape
%% remains.
leased_remote_tracer() ->
    Dir = filename:dirname(code:which(?MODULE)),
    {module, erpc} = code:ensure_loaded(erpc),
    true = code:unstick_mod(erpc),
    {module, erpc} = code:load_abs(filename:join(Dir, "erpc")),
    persistent_term:put({erpc, mock}, orphan_spawn),
    Outcome = try dist_spawn_seq_probe:run_graph(node()) of
        _ -> completed
    catch Class:Reason -> {raised, Class, reason_kind(Reason)}
    end,
    timer:sleep(5700),
    {Outcome, live_tracers()}.

reason_kind(acquire_blocked) -> acquire_blocked;
reason_kind(Other) -> Other.

%% With the process table exhausted, the local tracer spawn raises
%% system_limit AFTER the remote tracer was already acquired: the custody
%% must still exit the remote tracer and must not touch the system tracer
%% the node already had -- the remote reset belongs to the inner after,
%% which is never entered on this path.
system_limit_preserves_foreign_tracer() ->
    %% The saturated table makes every failed spawn report loudly; only
    %% the probe's verdict belongs on this leg's output.
    ok = logger:set_handler_config(default, level, none),
    Dir = filename:dirname(code:which(?MODULE)),
    {module, erpc} = code:ensure_loaded(erpc),
    true = code:unstick_mod(erpc),
    {module, erpc} = code:load_abs(filename:join(Dir, "erpc")),
    {module, dist_spawn_seq_probe} = code:ensure_loaded(dist_spawn_seq_probe),
    process_flag(priority, high),
    Sentinel = spawn(fun parked_worker/0),
    false = seq_trace:set_system_tracer(Sentinel),
    Workers = fill_to_limit(1100, []),
    [Victim | _] = Workers,
    VictimRef = monitor(process, Victim),
    exit(Victim, kill),
    receive
        {'DOWN', VictimRef, process, Victim, _} -> ok
    after 5000 ->
        erlang:error(victim_did_not_exit)
    end,
    Outcome = try dist_spawn_seq_probe:run_graph(node()) of
        _ -> completed
    catch
        error:system_limit:Stack ->
            case is_local_tracer_spawn_limit(Stack) of
                true -> {raised, error, local_tracer_system_limit};
                false -> {raised, error, {other_system_limit, Stack}}
            end;
        Class:Reason -> {raised, Class, reason_kind(Reason)}
    end,
    Preserved = seq_trace:get_system_tracer() =:= Sentinel andalso
                is_process_alive(Sentinel),
    {Outcome, Preserved, live_tracers()}.

is_local_tracer_spawn_limit([
    {erlang, spawn, [dist_spawn_seq_probe, tracer, [[]]], _},
    {dist_spawn_seq_probe, with_tracers, 2, _}
    | _
]) ->
    true;
is_local_tracer_spawn_limit(_) ->
    false.

%% Park workers until the process table is full; the spawn that raises
%% system_limit marks the boundary. Returns the parked workers so the
%% caller can free an exact number of slots.
fill_to_limit(0, Workers) -> Workers;
fill_to_limit(N, Workers) -> fill_to_limit(N, Workers, 3).
fill_to_limit(_N, Workers, 0) -> Workers;
fill_to_limit(N, Workers, Rounds) ->
    try spawn(fun parked_worker/0) of
        Pid -> fill_to_limit(N - 1, [Pid | Workers], Rounds)
    catch
        _:_ ->
            %% A raise can race a transient slot opening: settle, then keep
            %% probing so the table rests at a stable boundary.
            timer:sleep(100),
            fill_to_limit(N, Workers, Rounds - 1)
    end.

parked_worker() ->
    receive
    after infinity -> ok
    end.
"#;

/// A minimal `erpc` replacement whose one-shot hold fails the remote tracer
/// spawn 300 ms in, long after the watcher's 100 ms inspection. It is
/// loaded after boot from within the probe, so kernel startup never sees
/// it.
const ERPC_SRC: &str = r#"-module(erpc).
-export([call/4, call/5, reqids_new/0]).

reqids_new() -> [make_ref()].

call(Node, M, F, A) -> call(Node, M, F, A, 5000).

call(_Node, M, F, A, _Timeout) ->
    case {persistent_term:get({erpc, mock}, none), {M, F}} of
        {hold_spawn, {erlang, spawn}} ->
            persistent_term:put({erpc, mock}, none),
            timer:sleep(300),
            erlang:error(acquire_blocked);
        {orphan_spawn, {erlang, spawn}} ->
            persistent_term:put({erpc, mock}, none),
            Pid = erlang:apply(erlang, spawn, A),
            timer:sleep(100),
            erlang:error({erpc, timeout}),
            Pid;
        _ ->
            erlang:apply(M, F, A)
    end.
"#;

/// A `seq_trace` stub covering the surface the leg touches: the first
/// tracer call passes, a second tracer call blocks forever, and the reset
/// passes.
const SEQ_TRACE_SRC: &str = r#"-module(seq_trace).
-export([set_token/1, set_token/2, get_token/0, set_system_tracer/1]).

set_token(_) -> true.
set_token(_, _) -> true.
get_token() -> false.

set_system_tracer(Tracer) when is_pid(Tracer) ->
    case persistent_term:get({seq_trace_stub, set_count}, 0) of
        0 ->
            persistent_term:put({seq_trace_stub, set_count}, 1),
            false;
        _ ->
            receive after infinity -> ok end
    end;
set_system_tracer(false) ->
    Resets = persistent_term:get({seq_trace_stub, false_resets}, 0),
    persistent_term:put({seq_trace_stub, false_resets}, Resets + 1),
    false;
set_system_tracer(_) -> false.
"#;

/// A failed remote-tracer acquisition in `run_graph/1` must leave zero live
/// probe tracers behind.
#[test]
fn failed_remote_tracer_acquisition_leaves_no_probe_tracer() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[SPAWN_SEQ_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "tracer_guard");
    assert_eq!(
        stdout.trim_end(),
        "{{error,{erpc,badarg}},0}",
        "run_graph(42) leaked a probe tracer\nstdout:\n{stdout}"
    );
}

/// The remote tracer must be acquired before the local tracer exists:
/// while the remote spawn is held, no tracer process may exist, and the
/// held acquisition fails the entry.
#[test]
fn remote_acquisition_completes_before_any_local_tracer_is_spawned() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, "erpc", ERPC_SRC);
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[SPAWN_SEQ_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "remote_first_acquisition");
    assert_eq!(
        stdout.trim_end(),
        "{0,{raised,error,acquire_blocked}}",
        "remote-first acquisition drifted\nstdout:\n{stdout}"
    );
}

/// A blocked remote setter call must time out at the bounded erpc deadline,
/// fail the entry with `{erpc, timeout}`, leave zero live tracers, and
/// leave the tracer reset.
#[test]
fn a_blocked_remote_setter_times_out_at_the_bounded_deadline() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, "seq_trace", SEQ_TRACE_SRC);
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[SPAWN_SEQ_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "remote_setter_bounded");
    assert_eq!(
        stdout.trim_end(),
        "{{raised,error,{erpc,timeout}},true,0,2}",
        "bounded remote setter drifted\nstdout:\n{stdout}"
    );
}

/// An erpc spawn timeout can orphan the remote startup entry: the leased
/// entry must self-terminate inside its window, leaving no tracer of
/// either shape.
#[test]
fn a_timed_out_remote_spawn_orphan_self_terminates_within_its_lease() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, "erpc", ERPC_SRC);
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[SPAWN_SEQ_MODULE]);
    let stdout = run_probe(&otp, dir, PROBE_MODULE, "leased_remote_tracer");
    assert_eq!(
        stdout.trim_end(),
        "{{raised,error,{erpc,timeout}},0}",
        "leased remote tracer drifted\nstdout:\n{stdout}"
    );
}

/// A local tracer spawn that raises `system_limit` (saturated process
/// table) must preserve the foreign system tracer the node already had and
/// still exit the acquired remote tracer.
#[test]
fn a_system_limit_local_spawn_preserves_the_foreign_tracer() {
    let Some(otp) = require_pinned_otp() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let dir = scratch.path();
    compile_probe(&otp, dir, "erpc", ERPC_SRC);
    compile_probe(&otp, dir, PROBE_MODULE, PROBE_SRC);
    stage_fixtures(dir, &[SPAWN_SEQ_MODULE]);
    let stdout = run_probe_with_args(
        &otp,
        dir,
        PROBE_MODULE,
        "system_limit_preserves_foreign_tracer",
        &["+P", "1024", "+S", "1:1"],
    );
    assert_eq!(
        stdout.trim_end(),
        "{{raised,error,local_tracer_system_limit},true,0}",
        "system-limit foreign-tracer custody drifted\nstdout:\n{stdout}"
    );
}
