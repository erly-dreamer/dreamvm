//! Regressions for the scheduler-cluster audit batch: kernel BIF projections and signal
//! ordering that a stock OTP node and DREAM must answer identically, plus the
//! process-limit contract of host-initiated spawns.
//!
//! One probe module is compiled with the pinned OTP's `erlc`. Each `cN/0` returns `0` when
//! the observed behaviour is what OTP specifies and a small positive code naming the
//! failed step otherwise. The probe runs on the pinned OTP as the oracle and then on
//! DREAM, and both must answer `0` for every check.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::{DetachedTerm, ProcessLimit, SpawnRefusal};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_word::{AtomTable, RawWord};

const PROBE_SRC: &str = r#"-module(cluster_w1_probe).
-export([c/1]).

c(N) -> try check(N) catch C:R:S -> erlang:display({C,R,S}), 99 end.

check(1) -> badopt_cause();
check(2) -> suspending_item();
check(3) -> gc_reply_after_trace();
check(4) -> self_gc_request();
check(5) -> overlong_port_text();
check(6) -> group_leader_of_dead_process();
check(7) -> async_dist_flag().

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
    P = spawn(fun() -> receive stop -> ok end end),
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
    P = spawn(fun() -> receive stop -> ok end end),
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

%% `async_dist` is stored: the setter returns the previous value and the flag reads back.
async_dist_flag() ->
    false = process_flag(async_dist, true),
    {async_dist, true} = process_info(self(), async_dist),
    true = process_flag(async_dist, false),
    {async_dist, false} = process_info(self(), async_dist),
    0.
"#;

const CHECKS: i64 = 7;

fn compile_probe() -> (
    std::path::PathBuf,
    Vec<u8>,
    dreamvm_test_toolchain::OtpInstallation,
) {
    let scratch = std::env::temp_dir().join(format!("dreamvm_cluster_w1_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let src = scratch.join("cluster_w1_probe.erl");
    std::fs::write(&src, PROBE_SRC).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args(["-o", scratch.to_str().unwrap(), src.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile cluster_w1_probe.erl");
    let beam = std::fs::read(scratch.join("cluster_w1_probe.beam")).unwrap();
    (scratch, beam, otp)
}

fn oracle_result(
    otp: &dreamvm_test_toolchain::OtpInstallation,
    scratch: &std::path::Path,
    check: i64,
) -> i64 {
    let erl = otp.executable("erl").expect("erl executable");
    let eval = format!("io:format(\"ORACLE: ~w~n\", [cluster_w1_probe:c({check})]), halt(0).");
    let out = Command::new(erl)
        .args(["-noshell", "-pa", scratch.to_str().unwrap(), "-eval", &eval])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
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

impl dreamvm_core_actor::CoreSubsystemHooks for NoPorts {}

fn dream_result(beam: &[u8], check: i64) -> i64 {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(beam, &atoms).unwrap());
    let mut pool = MultiSchedulerPool::new(2, Arc::new(cs), atoms, 32);
    if check == 1 {
        // Port BIFs only evaluate their arguments once a port subsystem is installed.
        pool.dir.set_subsystems(Some(Arc::new(NoPorts)));
    }
    let probe = pool.spawn_beam_mfa(
        "cluster_w1_probe",
        "c",
        &[DetachedTerm::immediate(RawWord::small(check))],
    );
    // The probe's own exit is what counts: processes it leaves behind after a failed
    // step must not hold the check open.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !pool.is_completed_waiter_ready(probe) {
        assert!(
            std::time::Instant::now() < deadline,
            "check {check} must finish"
        );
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

#[test]
fn kernel_bif_and_signal_behaviour_matches_the_pinned_otp() {
    let (scratch, beam, otp) = compile_probe();
    for check in 1..=CHECKS {
        assert_eq!(
            oracle_result(&otp, &scratch, check),
            0,
            "the pinned OTP must pass check {check}"
        );
        assert_eq!(dream_result(&beam, check), 0, "DREAM check {check}");
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Host-initiated spawns that report the process limit leave no process behind when
/// the table is full, while the VM-owned entry points keep admitting.
#[test]
fn limit_aware_host_spawns_refuse_at_the_process_limit() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let pool = MultiSchedulerPool::new(1, Arc::new(CodeServer::new()), atoms, 32);
    let limit = ProcessLimit::from_request(ProcessLimit::MIN_REQUEST).unwrap();
    pool.dir.set_process_limit(limit);
    let admitted = (0..limit.reported())
        .map(|_| pool.dir.try_reserve_pid_round_robin())
        .collect::<Vec<_>>();
    assert!(
        admitted.iter().all(Option::is_some),
        "table fills to its limit"
    );

    let live = pool.dir.process_count();
    assert_eq!(
        pool.try_spawn_beam_mfa("erlang", "self", &[]),
        Err(SpawnRefusal::ProcessLimit)
    );
    assert_eq!(
        pool.dir.process_count(),
        live,
        "a refusal creates no process"
    );
}
