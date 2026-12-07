//! Regressions for the scheduler-cluster audit batch: kernel BIF projections and signal
//! ordering that a stock OTP node and DREAM must answer identically, plus the scheduling
//! and host wiring that only DREAM has.
//!
//! One probe module is compiled with the pinned OTP's `erlc`. Each `c(N)` returns `0` when
//! the observed behaviour is what OTP specifies and a small positive code naming the
//! failed step otherwise. Every check but the `DREAM_ONLY` ones runs on the pinned OTP as
//! the oracle and then on DREAM, and both must answer `0`. The `DREAM_ONLY` checks pin
//! DREAM's own scheduling or host wiring, which OTP leaves racy or has no host for. Every check is
//! its own test with its own bounded subprocesses, so a wedge reports the leg that stopped.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::{CoreSubsystemHooks, DetachedTerm};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

const PROBE_SRC: &str = r#"-module(cluster_w1_probe).
-export([c/1]).

c(N) -> try check(N) catch C:R:S -> erlang:display({C,R,S}), 99 end.

check(1) -> badopt_cause();
check(2) -> suspending_item();
check(3) -> gc_reply_after_trace();
check(4) -> self_gc_request();
check(5) -> overlong_port_text();
check(6) -> group_leader_of_dead_process();
check(7) -> async_dist_flag();
check(8) -> group_leader_request_replies();
check(9) -> group_leader_request_needs_a_reference();
check(10) -> self_gc_is_traced();
check(11) -> suspend_is_pending_until_applied();
check(12) -> connection_ids();
check(13) -> group_leader_request_follows_exit();
check(14) -> foreign_process_info_leaves_the_target_heap().

%% A rejected port command option list keeps `badarg` as the reason and carries
%% `cause => badopt` in the frame's error_info.
badopt_cause() ->
    try erlang:port_command(no_such_port_name, <<>>, [bogus]) of
        _ -> 1
    catch
        error:badarg:Stack ->
            case Stack of
                [{erlang, port_command, _, [{error_info, #{cause := badopt}}]} | _] -> 0;
                _ -> 2
            end;
        _:_:_ -> 3
    end.

%% `process_info(self(), suspending)` lists each held suspendee with its active and
%% outstanding counts, and drops it again on resume.
suspending_item() ->
    P = spawn_parked(),
    {suspending, []} = process_info(self(), suspending),
    suspend(P),
    Held = process_info(self(), suspending),
    suspend(P),
    Twice = process_info(self(), suspending),
    true = erlang:resume_process(P),
    true = erlang:resume_process(P),
    Released = process_info(self(), suspending),
    P ! stop,
    case {Held, Twice, Released} of
        {{suspending, [{P, 1, 0}]}, {suspending, [{P, 2, 0}]}, {suspending, []}} -> 0;
        _ -> 1
    end.

%% A process that is waiting in its `receive`, so nothing it sends or handles later can
%% reach the caller's mailbox ahead of what a check is waiting for.
spawn_parked() ->
    Me = self(),
    P = spawn(fun() -> Me ! {parked, self()}, receive stop -> ok end end),
    receive {parked, P} -> ok after 5000 -> error(spawn_timeout) end,
    wait_waiting(P, 100000).

wait_waiting(P, 0) -> error({never_waiting, P});
wait_waiting(P, N) ->
    case process_info(P, status) of
        {status, waiting} -> P;
        _ -> erlang:yield(), wait_waiting(P, N - 1)
    end.

%% The suspend request as `erlang:suspend_process/1` makes it: `true` at once, or a
%% reference whose `{Ref, true}` reply follows.
suspend(P) ->
    case erts_internal:suspend_process(P, []) of
        true -> ok;
        Ref when is_reference(Ref) ->
            receive {Ref, true} -> ok after 5000 -> error(suspend_timeout) end
    end.

%% An asynchronous major collection of a traced process traces its own start and end
%% before the correlated reply reaches the requester.
gc_reply_after_trace() ->
    P = spawn_parked(),
    1 = erlang:trace(P, true, [garbage_collection, {tracer, self()}]),
    Ref = make_ref(),
    ok = erts_internal:request_system_task(P, normal, {garbage_collect, Ref, major}),
    M1 = next(),
    M2 = next(),
    M3 = next(),
    P ! stop,
    case {M1, M2, M3} of
        {{trace, P, gc_major_start, _}, {trace, P, gc_major_end, _},
         {garbage_collect, Ref, true}} -> 0;
        _ -> 1
    end.

next() ->
    receive M -> M after 5000 -> timeout end.

%% A process that requests an asynchronous collection of itself is answered `true`
%% by its own collection.
self_gc_request() ->
    Ref = make_ref(),
    ok = erts_internal:request_system_task(self(), normal, {garbage_collect, Ref, major}),
    receive
        {garbage_collect, Ref, true} -> 0
    after 5000 -> 1
    end.

%% `list_to_port/1` reads at most 38 characters: longer text is `badarg`, however
%% long it is.
overlong_port_text() ->
    try erlang:list_to_port(dup(200000)) of
        _ -> 1
    catch
        error:badarg -> 0
    end.

dup(0) -> [];
dup(N) -> [$1 | dup(N - 1)].

%% Setting the group leader of a process that is gone is `badarg`.
group_leader_of_dead_process() ->
    P = spawn(fun() -> ok end),
    wait_dead(P),
    try group_leader(self(), P) of
        _ -> 1
    catch
        error:badarg -> 0
    end.

wait_dead(Pid) ->
    case is_process_alive(Pid) of
        true -> wait_dead(Pid);
        false -> ok
    end.

%% `erts_internal:group_leader/3` answers `{Ref, true}` once the target has the new leader,
%% and `{Ref, badarg}` for a process that is gone.
group_leader_request_replies() ->
    P = spawn_parked(),
    Ref = make_ref(),
    ok = erts_internal:group_leader(self(), P, Ref),
    Applied = receive {Ref, R1} -> R1 after 5000 -> timeout end,
    {group_leader, Leader} = process_info(P, group_leader),
    P ! stop,
    wait_dead(P),
    Gone = make_ref(),
    ok = erts_internal:group_leader(self(), P, Gone),
    Refused = receive {Gone, R2} -> R2 after 5000 -> timeout end,
    Me = self(),
    case {Applied, Leader, Refused} of
        {true, Me, badarg} -> 0;
        _ -> 1
    end.

%% The acknowledged form takes a reference of this node, and nothing else, as its tag.
group_leader_request_needs_a_reference() ->
    try erts_internal:group_leader(self(), self(), not_a_reference) of
        _ -> 1
    catch
        error:badarg -> 0
    end.

%% A group leader request is signalled behind the `exit/2` before it, so the target is
%% already exiting when it arrives: `{Ref, badarg}`.
group_leader_request_follows_exit() ->
    P = spawn_parked(),
    Ref = make_ref(),
    true = exit(P, kill),
    ok = erts_internal:group_leader(self(), P, Ref),
    case receive {Ref, R} -> R after 5000 -> timeout end of
        badarg -> 0;
        _ -> 1
    end.

%% Another process's `max_heap_size` and `garbage_collection` read its settings without
%% collecting it, whatever room its young heap has left: its heap size and collection
%% count are the same after as before.
foreign_process_info_leaves_the_target_heap() ->
    case [N || N <- range(70, 120), not untouched_by_process_info(N)] of
        [] -> 0;
        _ -> 1
    end.

untouched_by_process_info(N) ->
    Me = self(),
    P = spawn(fun() ->
                  L = range(1, N),
                  Me ! {parked, self()},
                  receive stop -> L end
              end),
    receive {parked, P} -> ok after 5000 -> error(spawn_timeout) end,
    wait_waiting(P, 100000),
    Probe = [heap_size, garbage_collection],
    [{heap_size, H0}, {garbage_collection, G0}] = process_info(P, Probe),
    [{heap_size, _}, {max_heap_size, #{size := _}}, {heap_size, _}] =
        process_info(P, [heap_size, max_heap_size, heap_size]),
    [{heap_size, H3}, {garbage_collection, G3}] = process_info(P, Probe),
    P ! stop,
    {H0, minor_gcs(G0)} =:= {H3, minor_gcs(G3)}.

minor_gcs(G) -> {minor_gcs, N} = lists:keyfind(minor_gcs, 1, G), N.

range(From, To) when From > To -> [];
range(From, To) -> [From | range(From + 1, To)].

%% A requested major collection of the requester itself runs, and is traced like any other.
self_gc_is_traced() ->
    Me = self(),
    Tracer = spawn(fun() -> tracer_loop(Me, [], false) end),
    1 = erlang:trace(self(), true, [garbage_collection, {tracer, Tracer}]),
    Ref = make_ref(),
    ok = erts_internal:request_system_task(self(), normal, {garbage_collect, Ref, major}),
    receive {garbage_collect, Ref, true} -> ok after 5000 -> error(no_reply) end,
    erlang:trace(self(), false, [garbage_collection]),
    Tracer ! {done, Me},
    Events = receive {events, Es} -> Es after 5000 -> [] end,
    case lists:member(gc_major_start, Events) andalso lists:member(gc_major_end, Events) of
        true -> 0;
        false -> 1
    end.

tracer_loop(Me, Seen, Done) ->
    receive
        {trace, _, Tag, _} -> tracer_loop(Me, [Tag | Seen], Done);
        {done, Me} -> tracer_loop(Me, Seen, true)
    after
        case Done of true -> 100; false -> 10000 end ->
            Me ! {events, Seen}
    end.

%% DREAM: a hold is outstanding until the suspendee has applied it. On the one
%% scheduler of this check the suspendee cannot run before its suspender does.
suspend_is_pending_until_applied() ->
    P = spawn_parked(),
    Ref = make_ref(),
    true = erts_internal:suspend_process(P, [{asynchronous, Ref}]),
    Pending = process_info(self(), suspending),
    receive {Ref, suspended} -> ok after 5000 -> error(suspend_timeout) end,
    Active = process_info(self(), suspending),
    true = erlang:resume_process(P),
    P ! stop,
    case {Pending, Active} of
        {{suspending, [{P, 0, 1}]}, {suspending, [{P, 1, 0}]}} -> 0;
        _ -> 1
    end.

%% DREAM: with 64 connected nodes whose ids run from the first boxed integer up to the
%% largest 64-bit one, every row of `nodes/2` keeps its own id across the collections
%% that building the list takes.
connection_ids() ->
    Rows = erlang:nodes(visible, #{connection_id => true}),
    64 = length(Rows),
    check_ids(Rows, 0).

check_ids([], 64) -> 0;
check_ids([{Node, #{connection_id := Id}} | Rest], I) ->
    Want = case I of
               63 -> 16#FFFFFFFFFFFFFFFF;
               _ -> (1 bsl 60) + I
           end,
    case {is_atom(Node), Id} of
        {true, Want} -> check_ids(Rest, I + 1);
        _ -> {bad_row, I, Node, Id}
    end.

%% `async_dist` is stored: the setter returns the previous value and the flag reads back.
async_dist_flag() ->
    false = process_flag(async_dist, true),
    {async_dist, true} = process_info(self(), async_dist),
    true = process_flag(async_dist, false),
    {async_dist, false} = process_info(self(), async_dist),
    0.
"#;

/// Checks that pin DREAM's own scheduling or host wiring; the rest must also hold on the
/// pinned OTP.
const DREAM_ONLY: [i64; 2] = [11, 12];

/// Bounds of the tests' legs, each well inside nextest's per-test cap.
const COMPILE_WALL: Duration = Duration::from_secs(20);
const ORACLE_WALL: Duration = Duration::from_secs(20);
const DREAM_WALL: Duration = Duration::from_secs(10);

/// An Erlang or OTP tool child: no crash dump, and its own process group.
fn run_tool(
    otp: &OtpInstallation,
    tool: &str,
    args: &[&str],
    wall: Duration,
) -> std::process::Output {
    let program = otp.executable(tool).expect("pinned OTP tool");
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null());
    output_bounded(&mut cmd, wall)
}

fn compile_probe(dir: &Path, otp: &OtpInstallation) -> Vec<u8> {
    let src = dir.join("cluster_w1_probe.erl");
    std::fs::write(&src, PROBE_SRC).unwrap();
    let out = run_tool(
        otp,
        "erlc",
        &["-o", dir.to_str().unwrap(), src.to_str().unwrap()],
        COMPILE_WALL,
    );
    assert!(
        out.status.success(),
        "erlc must compile cluster_w1_probe.erl: {out:?}"
    );
    std::fs::read(dir.join("cluster_w1_probe.beam")).unwrap()
}

fn oracle_result(otp: &OtpInstallation, dir: &Path, check: i64) -> i64 {
    let eval = format!("io:format(\"ORACLE: ~w~n\", [cluster_w1_probe:c({check})]), halt(0).");
    let out = run_tool(
        otp,
        "erl",
        &["-noshell", "-pa", dir.to_str().unwrap(), "-eval", &eval],
        ORACLE_WALL,
    );
    assert!(out.status.success(), "OTP oracle failed: {out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("ORACLE: "))
        .expect("missing ORACLE: line")
        .trim()
        .parse()
        .unwrap()
}

/// A port subsystem with no ports: every hook keeps its default refusal.
struct NoPorts;

impl CoreSubsystemHooks for NoPorts {}

/// A distribution subsystem that reports 64 connected nodes, `n0@h` to `n63@h`, whose
/// connection ids start at the first boxed integer and end at `u64::MAX`.
struct ManyNodes;

impl ManyNodes {
    const FIRST_BOXED: u64 = 1 << 60;

    fn id_of(index: u64) -> u64 {
        if index == 63 {
            u64::MAX
        } else {
            Self::FIRST_BOXED + index
        }
    }
}

impl CoreSubsystemHooks for ManyNodes {
    fn dist_nodes(
        &self,
        _filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        Ok((0..64).map(|i| atoms.intern(&format!("n{i}@h"))).collect())
    }

    fn dist_connection_id(&self, node_atom: u32, atoms: &AtomTable) -> Option<u64> {
        let name = atoms.resolve(node_atom)?;
        let (index, _) = name.strip_prefix('n')?.split_once('@')?;
        Some(Self::id_of(index.parse().ok()?))
    }
}

fn dream_result(beam: &[u8], check: i64) -> i64 {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(beam, &atoms).unwrap());
    // One scheduler makes a process's run order its spawner's, which the DREAM-only
    // checks rely on; the others do not mind.
    let mut pool = MultiSchedulerPool::new(1, Arc::new(cs), atoms, 32);
    match check {
        // Port BIFs only evaluate their arguments once a port subsystem is installed.
        1 => pool.dir.set_subsystems(Some(Arc::new(NoPorts))),
        12 => pool.dir.set_subsystems(Some(Arc::new(ManyNodes))),
        _ => {}
    }
    let probe = pool.spawn_beam_mfa(
        "cluster_w1_probe",
        "c",
        &[DetachedTerm::immediate(RawWord::small(check))],
    );
    // The probe's own exit is what counts: processes it leaves behind after a failed
    // step must not hold the check open.
    let deadline = Instant::now() + DREAM_WALL;
    while !pool.is_completed_waiter_ready(probe) {
        assert!(Instant::now() < deadline, "check {check} must finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    let record = pool.completed_record(probe).expect("probe must complete");
    let result = match record.normal_return {
        Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
        other => panic!(
            "check {check} failed: normal={other:?}, exit_reason={:?}",
            record.exit_reason
        ),
    };
    pool.clear_completed_records();
    assert_eq!(pool.shutdown_and_join(), 0, "no scheduler thread panicked");
    result
}

fn run_check(check: i64) {
    let dir = tempfile::tempdir().unwrap();
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let beam = compile_probe(dir.path(), &otp);
    if !DREAM_ONLY.contains(&check) {
        assert_eq!(
            oracle_result(&otp, dir.path(), check),
            0,
            "the pinned OTP must pass check {check}"
        );
    }
    assert_eq!(dream_result(&beam, check), 0, "DREAM check {check}");
}

macro_rules! probe_checks {
    ($($name:ident = $check:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                run_check($check);
            }
        )*
    };
}

probe_checks! {
    port_command_option_error_carries_badopt = 1,
    suspending_lists_active_holds = 2,
    gc_reply_follows_its_trace_events = 3,
    a_process_answers_its_own_gc_request = 4,
    overlong_port_text_is_badarg = 5,
    group_leader_of_a_dead_process_is_badarg = 6,
    async_dist_is_stored = 7,
    group_leader_request_replies_after_applying = 8,
    group_leader_request_needs_a_reference = 9,
    a_self_gc_request_collects = 10,
    a_suspend_hold_is_pending_until_applied = 11,
    nodes_keep_each_connection_id_across_collections = 12,
    a_group_leader_request_follows_the_exit_before_it = 13,
    foreign_process_info_does_not_collect_the_target = 14,
}
