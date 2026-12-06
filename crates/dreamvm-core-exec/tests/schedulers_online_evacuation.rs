#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::{AllocCategory, Processes, RegionOwner};
use dreamvm_core_word::AtomTable;

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

const EVAC_SUITE_SRC: &str = r#"-module(sched_evac_suite).
-export([
    run/0,
    churn_worker/2,
    pinned_worker/1,
    self_offline_worker/1
]).

run() ->
    Self = self(),
    0 = process_flag(scheduler, 1),

    %% 1. Verify dirty_cpu_schedulers_online proportional scaling across 4 -> 1 -> 2 -> 4
    InitOnline = erlang:system_info(schedulers_online),
    InitDirty = erlang:system_info(dirty_cpu_schedulers_online),
    4 = erlang:system_flag(schedulers_online, 1),
    D1 = {erlang:system_info(schedulers_online), await_dirty_online(1, 20)},
    1 = erlang:system_flag(schedulers_online, 2),
    D2 = {erlang:system_info(schedulers_online), await_dirty_online(2, 20)},
    2 = erlang:system_flag(schedulers_online, 4),
    D4 = {erlang:system_info(schedulers_online), await_dirty_online(4, 20)},
    ScalingVerdict = {InitOnline, InitDirty, D1, D2, D4},

    %% 2. Spawn 24 unbound churn workers across schedulers 1..4 + 1 pinned worker on scheduler 3
    Workers = spawn_churn_workers(24, Self, []),
    await_tags(24, worker_ready),

    Pinned = erlang:spawn(?MODULE, pinned_worker, [Self]),
    3 = receive {pinned_ready, SInit} -> SInit end,

    %% Keep all 24 workers actively runnable across schedulers 1..4 BEFORE dropping
    %% schedulers_online 4 -> 1 so offline shards evacuate live run-queue entries, and
    %% sample post-evacuation scheduler IDs only AFTER schedulers_online == 1 takes effect.
    broadcast(Workers, spin_until_stop),
    await_tags(24, spinning),
    4 = erlang:system_flag(schedulers_online, 1),
    broadcast(Workers, {stop_and_sample, phase_4_to_1, 12}),
    MaxSchedAt1 = collect_max_sched(24, phase_4_to_1, 0),

    %% Spawn 8 fresh unbound workers while schedulers_online == 1; all must run on scheduler 1
    FreshAt1 = spawn_churn_workers(8, Self, []),
    await_tags(8, worker_ready),
    broadcast(FreshAt1, {step, fresh_at_1, 6}),
    MaxFreshAt1 = collect_max_sched(8, fresh_at_1, 0),
    stop_all(FreshAt1),

    %% Pinned(3) must stay parked while schedulers_online == 1 and when raised 1 -> 2
    Pinned ! {ping_while_offline, 101},
    ParkedAt1 = receive
        {pinned_pong, 101, _} -> unexpected_awake_at_1
    after 30 ->
        parked_at_1
    end,

    1 = erlang:system_flag(schedulers_online, 2),
    DAt2 = await_dirty_online(2, 20),
    broadcast(Workers, {step, phase_1_to_2, 10}),
    MaxSchedAt2 = collect_max_sched(24, phase_1_to_2, 0),

    ParkedAt2 = receive
        {pinned_pong, 101, _} -> unexpected_awake_at_2
    after 30 ->
        parked_at_2
    end,

    %% Raise schedulers_online 2 -> 4: Pinned(3) must resume immediately on scheduler 3!
    2 = erlang:system_flag(schedulers_online, 4),
    DAt4 = await_dirty_online(4, 20),
    PinnedResumedSched = receive
        {pinned_pong, 101, SPinned} -> SPinned
    after 2000 ->
        timeout_resuming_pinned
    end,

    %% Unbind Pinned(3) via process_flag(scheduler, 0), then drop 4 -> 1 again:
    %% the formerly pinned actor must now evacuate to scheduler 1!
    Pinned ! {unbind_self, 202},
    {3, _} = receive {unbound_ack, 202, PrevB, CurS} -> {PrevB, CurS} end,
    4 = erlang:system_flag(schedulers_online, 1),
    Pinned ! {ping_while_offline, 303},
    UnboundEvacSched = receive
        {pinned_pong, 303, SEvac} -> SEvac
    after 2000 ->
        timeout_after_unbind
    end,
    Pinned ! stop,
    1 = erlang:system_flag(schedulers_online, 4),

    %% 3. An actor running on scheduler 3 calling system_flag(schedulers_online, 1) itself
    %% yields immediately onto scheduler 1.
    SelfOff = erlang:spawn(?MODULE, self_offline_worker, [Self]),
    SelfOffVerdict = receive
        {self_offline_done, V} -> V
    after 2000 ->
        timeout_self_offline
    end,
    1 = erlang:system_flag(schedulers_online, 4),

    stop_all(Workers),

    {
        ScalingVerdict,
        MaxSchedAt1 =:= 1,
        MaxFreshAt1 =:= 1,
        ParkedAt1,
        DAt2,
        MaxSchedAt2 >= 1 andalso MaxSchedAt2 =< 2,
        ParkedAt2,
        DAt4,
        PinnedResumedSched,
        UnboundEvacSched,
        SelfOffVerdict
    }.

await_dirty_online(_Target, 0) ->
    erlang:system_info(dirty_cpu_schedulers_online);
await_dirty_online(Target, Retries) ->
    case erlang:system_info(dirty_cpu_schedulers_online) of
        Target -> Target;
        _ ->
            receive after 2 -> ok end,
            await_dirty_online(Target, Retries - 1)
    end.

spawn_churn_workers(0, _Parent, Acc) ->
    Acc;
spawn_churn_workers(N, Parent, Acc) ->
    P = erlang:spawn(?MODULE, churn_worker, [Parent, N]),
    spawn_churn_workers(N - 1, Parent, [P | Acc]).

await_tags(0, _Tag) ->
    ok;
await_tags(N, Tag) ->
    receive
        {Tag, _} -> await_tags(N - 1, Tag)
    end.

broadcast([], _Msg) ->
    ok;
broadcast([P | Rest], Msg) ->
    P ! Msg,
    broadcast(Rest, Msg).

stop_all([]) ->
    ok;
stop_all([P | Rest]) ->
    MRef = erlang:monitor(process, P),
    P ! stop,
    receive
        {'DOWN', MRef, process, P, _} -> stop_all(Rest)
    end.

collect_max_sched(0, _Phase, MaxS) ->
    MaxS;
collect_max_sched(N, Phase, MaxS) ->
    receive
        {phase_done, Phase, WorkerMax} ->
            NewMax = if WorkerMax > MaxS -> WorkerMax; true -> MaxS end,
            collect_max_sched(N - 1, Phase, NewMax)
    end.

churn_worker(Parent, Id) ->
    erlang:yield(),
    Parent ! {worker_ready, Id},
    churn_loop(Parent).

churn_loop(Parent) ->
    receive
        spin_until_stop ->
            Parent ! {spinning, self()},
            spin_active_loop(Parent);
        {step, Phase, Loops} ->
            %% Yield twice first so any in-flight evacuation settles before sampling scheduler_id
            erlang:yield(),
            erlang:yield(),
            MaxS = spin_yields(Loops, 0),
            Parent ! {phase_done, Phase, MaxS},
            churn_loop(Parent);
        stop ->
            ok
    end.

spin_active_loop(Parent) ->
    receive
        {stop_and_sample, Phase, Loops} ->
            erlang:yield(),
            erlang:yield(),
            MaxS = spin_yields(Loops, 0),
            Parent ! {phase_done, Phase, MaxS},
            churn_loop(Parent);
        stop ->
            ok
    after 0 ->
        erlang:yield(),
        spin_active_loop(Parent)
    end.

spin_yields(0, MaxS) ->
    MaxS;
spin_yields(K, MaxS) ->
    erlang:yield(),
    S = erlang:system_info(scheduler_id),
    NextMax = if S > MaxS -> S; true -> MaxS end,
    spin_yields(K - 1, NextMax).

pinned_worker(Parent) ->
    0 = process_flag(scheduler, 3),
    Parent ! {pinned_ready, erlang:system_info(scheduler_id)},
    pinned_loop(Parent).

pinned_loop(Parent) ->
    receive
        {ping_while_offline, Tag} ->
            erlang:yield(),
            Parent ! {pinned_pong, Tag, erlang:system_info(scheduler_id)},
            pinned_loop(Parent);
        {unbind_self, Tag} ->
            Prev = process_flag(scheduler, 0),
            Parent ! {unbound_ack, Tag, Prev, erlang:system_info(scheduler_id)},
            pinned_loop(Parent);
        stop ->
            ok
    end.

self_offline_worker(Parent) ->
    0 = process_flag(scheduler, 3),
    3 = erlang:system_info(scheduler_id),
    3 = process_flag(scheduler, 0),
    4 = erlang:system_flag(schedulers_online, 1),
    SAfter = erlang:system_info(scheduler_id),
    Parent ! {self_offline_done, SAfter}.
"#;

fn render_completed_term(atoms: &AtomTable, term: &dreamvm_core_actor::DetachedTerm) -> String {
    let mut owner = RegionOwner::with_capacity(128, 16);
    let rw = term.materialize_into(&mut owner);
    owner
        .with_turn_read(rw, |read, _| {
            dreamvm_core_heap::term_printer::render_term(read, atoms, None, rw, 64, Some(4096))
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten()
        .expect("render completed term")
}

#[test]
fn schedulers_online_evacuation_and_pinned_offline_resume_match_otp29() {
    let _serial = ORIGIN_LOCK.lock().unwrap();
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_sched_evac_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_path = scratch_dir.join("sched_evac_suite.erl");
    std::fs::write(&erl_path, EVAC_SUITE_SRC).unwrap();

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let erlc_out = Command::new(erlc)
        .arg("-o")
        .arg(&scratch_dir)
        .arg(&erl_path)
        .output()
        .expect("erlc sched_evac_suite.erl");
    assert!(
        erlc_out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&erlc_out.stderr)
    );

    // 1. Live pinned OTP 29.1.2 oracle (`+S 4:4 +SDcpu 4:4`).
    let otp_out = Command::new(erl)
        .args(["+S", "4:4", "+SDcpu", "4:4", "-noshell", "-pa"])
        .arg(&scratch_dir)
        .args([
            "-eval",
            "io:format(\"~0p~n\", [sched_evac_suite:run()]), halt(0).",
        ])
        .output()
        .expect("erl oracle");
    assert!(
        otp_out.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&otp_out.stderr)
    );
    let otp_verdict = String::from_utf8_lossy(&otp_out.stdout).trim().to_owned();
    assert_eq!(
        otp_verdict, "{{4,4,{1,1},{2,2},{4,4}},true,true,parked_at_1,2,true,parked_at_2,4,3,1,1}",
        "unexpected OTP 29 oracle baseline: {otp_verdict}"
    );

    let beam_bytes = std::fs::read(scratch_dir.join("sched_evac_suite.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    let baseline_proc_bytes = Processes::live_bytes();

    // 2. Deterministic 4-scheduler `SimCluster` differential check + zero-leak check.
    {
        let mut sim =
            SimCluster::with_code_and_atoms(4, 0x51ce_2026, Arc::clone(&cs), Arc::clone(&atoms));
        let root_pid = sim.spawn_beam_mfa("sched_evac_suite", "run", &[]);
        let _ = sim.run_until_quiescent(64, 500_000);
        let rec = sim
            .completed_record(root_pid)
            .expect("SimCluster root actor must complete without stranding");
        let ret = rec.normal_return.unwrap_or_else(|| {
            panic!(
                "SimCluster sched_evac_suite:run/0 crashed: {:?}",
                rec.exit_reason
            )
        });
        let sim_verdict = render_completed_term(&atoms, &ret);
        assert_eq!(
            sim_verdict, otp_verdict,
            "SimCluster schedulers_online evacuation diverged from OTP 29"
        );
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "SimCluster leaked OriginAlloc<Processes> bytes"
    );

    // 3. Real 4-OS-thread `MultiSchedulerPool` differential check + zero-leak check.
    {
        let pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 64);
        let root_pid = pool.spawn_beam_mfa("sched_evac_suite", "run", &[]);
        assert!(
            pool.wait_for_target_or_halt(root_pid, Duration::from_secs(10)),
            "4-thread MultiSchedulerPool timed out: unbound actor stranded on offline scheduler!"
        );
        let rec = pool.completed_record(root_pid).expect("root completed");
        let ret = rec.normal_return.unwrap_or_else(|| {
            panic!(
                "MultiSchedulerPool sched_evac_suite:run/0 crashed: {:?}",
                rec.exit_reason
            )
        });
        let pool_verdict = render_completed_term(&atoms, &ret);
        assert_eq!(
            pool_verdict, otp_verdict,
            "MultiSchedulerPool schedulers_online evacuation diverged from OTP 29"
        );
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "MultiSchedulerPool leaked OriginAlloc<Processes> bytes"
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}

const UNBOUND_SPREAD_SRC: &str = r#"-module(unbound_spread_suite).
-export([run/0, report_sched/1]).

run() ->
    process_flag(trap_exit, true),
    Self = self(),
    %% Sequential synchronous spawns (waiting for each child before spawning the next,
    %% so the spawner's own run queue is empty at every spawn) must still spread across
    %% all 4 online schedulers rather than piling onto the spawner's scheduler.
    SeqScheds = spawn_seq(12, Self, []),
    UniqueScheds = lists:usort(SeqScheds),

    %% Explicit {scheduler, N} options must pin strictly to N (1..4).
    PinnedScheds = [spawn_pinned(N, Self) || N <- [1, 2, 3, 4, 2, 4, 1, 3]],
    {UniqueScheds, PinnedScheds}.

spawn_seq(0, _Self, Acc) ->
    lists:reverse(Acc);
spawn_seq(N, Self, Acc) when N rem 2 =:= 0 ->
    {Pid, Ref} = erlang:spawn_monitor(?MODULE, report_sched, [Self]),
    S = receive {child_sched, Pid, Sched} -> Sched end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    spawn_seq(N - 1, Self, [S | Acc]);
spawn_seq(N, Self, Acc) ->
    Pid = erlang:spawn_link(?MODULE, report_sched, [Self]),
    S = receive {child_sched, Pid, Sched} -> Sched end,
    receive {'EXIT', Pid, normal} -> ok end,
    spawn_seq(N - 1, Self, [S | Acc]).

spawn_pinned(SchedNo, Self) ->
    {Pid, Ref} = erlang:spawn_opt(?MODULE, report_sched, [Self], [monitor, {scheduler, SchedNo}]),
    S = receive {child_sched, Pid, Sched} -> Sched end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    S.

report_sched(Parent) ->
    Parent ! {child_sched, self(), erlang:system_info(scheduler_id)}.
"#;

#[test]
fn sequential_unbound_spawns_spread_across_online_schedulers_and_preserve_pinning() {
    let _serial = ORIGIN_LOCK.lock().unwrap();
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_unbound_spread_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_path = scratch_dir.join("unbound_spread_suite.erl");
    std::fs::write(&erl_path, UNBOUND_SPREAD_SRC).unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let mut erlc_cmd = Command::new(erlc);
    erlc_cmd.arg("-o").arg(&scratch_dir).arg(&erl_path);
    let erlc_out =
        dreamvm_test::toolchain::output_bounded(&mut erlc_cmd, std::time::Duration::from_secs(30));
    assert!(
        erlc_out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&erlc_out.stderr)
    );

    let beam_bytes = std::fs::read(scratch_dir.join("unbound_spread_suite.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let lists_beam = otp
        .root()
        .join("lib")
        .read_dir()
        .unwrap()
        .filter_map(Result::ok)
        .find_map(|entry| {
            let name = entry.file_name();
            name.to_string_lossy()
                .starts_with("stdlib-")
                .then(|| entry.path().join("ebin").join("lists.beam"))
        })
        .expect("stdlib lists.beam");
    cs.register_module(load_beam_module(&std::fs::read(lists_beam).unwrap(), &atoms).unwrap());
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    let expected = "{[1,2,3,4],[1,2,3,4,2,4,1,3]}";

    {
        let mut sim =
            SimCluster::with_code_and_atoms(4, 0x59a0_2026, Arc::clone(&cs), Arc::clone(&atoms));
        let root_pid = sim.spawn_beam_mfa("unbound_spread_suite", "run", &[]);
        let _ = sim.run_until_quiescent(64, 100_000);
        let rec = sim
            .completed_record(root_pid)
            .expect("SimCluster root completed");
        let ret = rec.normal_return.expect("normal return");
        assert_eq!(render_completed_term(&atoms, &ret), expected);
    }

    {
        let pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 64);
        let root_pid = pool.spawn_beam_mfa("unbound_spread_suite", "run", &[]);
        assert!(
            pool.wait_for_target_or_halt(root_pid, Duration::from_secs(10)),
            "4-thread MultiSchedulerPool timed out"
        );
        let rec = pool
            .completed_record(root_pid)
            .expect("pool root completed");
        let ret = rec.normal_return.expect("normal return");
        assert_eq!(render_completed_term(&atoms, &ret), expected);
    }

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
