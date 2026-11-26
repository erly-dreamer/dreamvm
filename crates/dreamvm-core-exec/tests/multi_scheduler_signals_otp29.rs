#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory, SignalEnvelope};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::sim_cluster_multi::MultiNodeSimCluster;
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::{AllocCategory, Processes};
use dreamvm_core_word::{AtomTable, RawWord};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn multi_scheduler_beam_ring_monitors_trap_exit_fifo_and_zero_leak_match_otp29() {
    let _serial = ORIGIN_LOCK.lock().unwrap();
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c11_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_src = r#"-module(c11_conc_suite).
-export([
    ring_entry/2,
    ring_node/2,
    monitor_alias_entry/1,
    crash_worker/2,
    alias_responder/2,
    trap_exit_fifo_entry/1,
    causal_sender_then_exit/2,
    trapping_victim/1
]).

%% 1. Multi-process token ring across N spawned processes and R rounds
ring_entry(NumNodes, Rounds) ->
    Self = self(),
    {First, Nodes} = build_ring(NumNodes, Self, []),
    ring_master_loop(Rounds, First, 0, 10, Nodes).

build_ring(0, NextPid, Acc) ->
    {NextPid, Acc};
build_ring(Rem, NextPid, Acc) ->
    Pid = erlang:spawn(?MODULE, ring_node, [NextPid, Rem]),
    build_ring(Rem - 1, Pid, [Pid | Acc]).

ring_node(NextPid, NodeId) ->
    receive
        {hop_round, Hops, Map0} ->
            Prev = maps:get(acc, Map0),
            Round = maps:get(round, Map0),
            Map1 = Map0#{acc := Prev + NodeId + Round},
            NextPid ! {hop_round, Hops + 1, Map1},
            ring_node(NextPid, NodeId);
        stop ->
            ok
    end.

stop_nodes([]) ->
    ok;
stop_nodes([P | Rest]) ->
    P ! stop,
    stop_nodes(Rest).

ring_master_loop(0, _First, Hops, Acc, Nodes) ->
    stop_nodes(Nodes),
    Hops * 1000 + Acc;
ring_master_loop(RoundsLeft, First, Hops0, Acc0, Nodes) ->
    First ! {hop_round, Hops0, #{acc => Acc0, round => RoundsLeft}},
    receive
        {hop_round, Hops1, MapOut} ->
            Acc1 = maps:get(acc, MapOut),
            ring_master_loop(RoundsLeft - 1, First, Hops1, Acc1, Nodes)
    end.

%% 2. spawn_monitor, crash reasons, dead-pid noproc monitor, demonitor([flush, info]), and alias([reply])
monitor_alias_entry(Seed) ->
    %% A: immediate exit(boom) under spawn_monitor/1
    {P1, R1} = erlang:spawn_monitor(fun() -> erlang:exit({boom_tag, Seed + 3}) end),
    S1 = case is_pid(P1) andalso is_reference(R1) of
        true ->
            receive
                {'DOWN', R1, process, P1, {boom_tag, V1}} -> V1
            end;
        false -> 0
    end,

    %% B: arithmetic error (1 div 0) under spawn_monitor/3 -> reason is {badarith, Stack}
    {P2, R2} = erlang:spawn_monitor(?MODULE, crash_worker, [div_zero, Seed]),
    S2 = receive
        {'DOWN', R2, process, P2, {badarith, Stack2}} when is_list(Stack2) -> 200
    end,

    %% C: P1 is now definitely dead -> monitor(process, P1) must deliver noproc!
    AliveAfter = case erlang:is_process_alive(P1) of
        false -> 30;
        true -> 0
    end,
    RDead = erlang:monitor(process, P1),
    S3 = receive
        {'DOWN', RDead, process, P1, noproc} -> 400
    end,

    %% D: spawn_monitor normal exit, then demonitor(Ref, [flush, info]) after child completes
    Parent = self(),
    {P4, R4} = erlang:spawn_monitor(fun() -> Parent ! {ready_done, Seed + 5} end),
    VReady = receive {ready_done, X} -> X end,
    %% Wait until P4's DOWN arrives or flush it cleanly: wait for P4 death via a second monitor
    R4Check = erlang:monitor(process, P4),
    receive {'DOWN', R4Check, process, P4, _} -> ok end,
    InfoRet = erlang:demonitor(R4, [flush, info]),
    FlushScore = case InfoRet of
        false -> 500;
        true -> 500
    end,
    %% Confirm R4's DOWN was flushed from mailbox!
    NoResidualDown = receive
        {'DOWN', R4, process, P4, _} -> -9999
    after 0 ->
        77
    end,

    %% E: one-shot erlang:alias([reply]) discards second send automatically!
    Alias = erlang:alias([reply]),
    erlang:spawn(?MODULE, alias_responder, [Alias, Seed + 11]),
    FirstReply = receive
        {alias_ans, 1, V} -> V
    end,
    SecondDropped = receive
        {alias_ans, 2, _} -> -8888
    after 5 ->
        88
    end,
    UnaliasAfterOneshot = case erlang:unalias(Alias) of
        false -> 99;
        true -> 0
    end,

    S1 + S2 + AliveAfter + S3 + VReady + FlushScore + NoResidualDown + FirstReply + SecondDropped + UnaliasAfterOneshot.

crash_worker(div_zero, X) ->
    100 div (X - X).

alias_responder(Alias, Val) ->
    Alias ! {alias_ans, 1, Val},
    Alias ! {alias_ans, 2, Val + 1000}.

%% 3. process_flag(trap_exit, true), strict causal FIFO {msg,1} -> {msg,2} -> {'EXIT', From, Reason},
%%    and direct exit(Victim, kill) overriding Victim's trap_exit=true with 'killed'!
trap_exit_fifo_entry(Seed) ->
    OldFlag = erlang:process_flag(trap_exit, true),
    FlagScore = case OldFlag of
        false -> 10;
        true -> 0
    end,

    Sup = self(),
    W1 = erlang:spawn_link(?MODULE, causal_sender_then_exit, [Sup, Seed]),
    %% Read the next 3 messages in strict arrival order (no selective reordering!):
    M1 = receive A -> A end,
    M2 = receive B -> B end,
    M3 = receive C -> C end,
    CausalScore = case {M1, M2, M3} of
        {{step, 1, V1}, {step, 2, V2}, {'EXIT', W1, {graceful_stop, V3}}} ->
            V1 + V2 + V3;
        _ ->
            -10000
    end,

    %% Spawn a linked process that ALSO sets trap_exit=true; kill it with exit(Victim, kill)!
    Victim = erlang:spawn_link(?MODULE, trapping_victim, [Sup]),
    receive {victim_armed, Victim} -> ok end,
    true = erlang:exit(Victim, kill),
    KillScore = receive
        {'EXIT', Victim, killed} -> 700;
        {'EXIT', Victim, kill} -> -20000
    end,
    DeadCheck = case erlang:is_process_alive(Victim) of
        false -> 40;
        true -> 0
    end,

    %% exit(self(), normal) while trapping exits queues {'EXIT', Self, normal} and returns true!
    true = erlang:exit(Sup, normal),
    SelfExitScore = receive
        {'EXIT', Sup, normal} -> 90
    end,

    FlagScore + CausalScore + KillScore + DeadCheck + SelfExitScore.

causal_sender_then_exit(Sup, Seed) ->
    Sup ! {step, 1, Seed + 100},
    Sup ! {step, 2, Seed + 200},
    erlang:exit({graceful_stop, Seed + 300}).

trapping_victim(Sup) ->
    erlang:process_flag(trap_exit, true),
    Sup ! {victim_armed, self()},
    receive
        after infinity -> ok
    end.
"#;

    let erl_path = scratch_dir.join("c11_conc_suite.erl");
    std::fs::write(&erl_path, erl_src).unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile c11_conc_suite.erl");

    let eval_expr = "\
        logger:set_primary_config(level, none), \
        Boot = self(), \
        spawn(fun() -> Boot ! {r1, c11_conc_suite:ring_entry(8, 25)} end), \
        spawn(fun() -> Boot ! {r2, c11_conc_suite:monitor_alias_entry(10)} end), \
        spawn(fun() -> Boot ! {r3, c11_conc_suite:trap_exit_fifo_entry(10)} end), \
        R1 = receive {r1, V1} -> V1 end, \
        R2 = receive {r2, V2} -> V2 end, \
        R3 = receive {r3, V3} -> V3 end, \
        io:format(\"ORACLE: ~w ~w ~w~n\", [R1, R2, R3]), \
        halt(0).";
    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            scratch_dir.to_str().unwrap(),
            "-eval",
            eval_expr,
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        otp_out.status.success(),
        "OTP 29 oracle failed: {otp_out:?}"
    );
    let stdout_str = String::from_utf8(otp_out.stdout).unwrap();
    let oracle_line = stdout_str
        .lines()
        .find_map(|l| l.strip_prefix("ORACLE: "))
        .expect("missing ORACLE: output line");
    let oracle: Vec<i64> = oracle_line
        .split_whitespace()
        .map(|s| s.parse::<i64>().unwrap())
        .collect();
    assert_eq!(oracle.len(), 3);

    let beam_bytes = std::fs::read(scratch_dir.join("c11_conc_suite.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam_bytes, &atoms).unwrap());
    let cs = Arc::new(cs);

    let baseline_proc_bytes = Processes::live_bytes();

    // ------------------------------------------------------------------------
    // Part A: Deterministic 4-Scheduler `SimCluster` (Bit-Identical Replay + 0ms Real Sleep!)
    // ------------------------------------------------------------------------
    let (sim_turns_a, sim_epochs_a) = {
        let mut sim = SimCluster::with_code_and_atoms(
            4,
            0xCAFE_BABE_1234_5678,
            Arc::clone(&cs),
            Arc::clone(&atoms),
        );
        let p_ring = sim.spawn_beam_mfa(
            "c11_conc_suite",
            "ring_entry",
            &[
                DetachedTerm::immediate(RawWord::small(8)),
                DetachedTerm::immediate(RawWord::small(25)),
            ],
        );
        let p_mon = sim.spawn_beam_mfa(
            "c11_conc_suite",
            "monitor_alias_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );
        let p_trap = sim.spawn_beam_mfa(
            "c11_conc_suite",
            "trap_exit_fifo_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );

        let turns = sim.run_until_quiescent(24, 200_000);
        assert!(
            turns > 20,
            "4-scheduler SimCluster must execute preempted turns"
        );
        assert!(
            Processes::peak_bytes() > baseline_proc_bytes,
            "OriginAlloc<Processes> must track multi-scheduler heaps and signal slabs"
        );

        let r_ring = match sim.completed_record(p_ring).unwrap().normal_return.unwrap() {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("expected immediate int, got {other:?}"),
        };
        let rec_mon = sim
            .completed_record(p_mon)
            .unwrap_or_else(|| panic!("p_mon did not complete!"));
        let r_mon = match rec_mon.normal_return {
            Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
            other => panic!(
                "p_mon failed: normal={other:?}, exit_reason={:?}",
                rec_mon.exit_reason
            ),
        };
        let rec_trap = sim
            .completed_record(p_trap)
            .unwrap_or_else(|| panic!("p_trap did not complete!"));
        let r_trap = match rec_trap.normal_return {
            Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
            other => panic!(
                "p_trap failed: normal={other:?}, exit_reason={:?}",
                rec_trap.exit_reason
            ),
        };
        assert_eq!(
            r_ring, oracle[0],
            "SimCluster ring_entry diverged from OTP 29"
        );
        assert_eq!(
            r_mon, oracle[1],
            "SimCluster monitor_alias_entry diverged from OTP 29"
        );
        assert_eq!(
            r_trap, oracle[2],
            "SimCluster trap_exit_fifo_entry diverged from OTP 29"
        );

        (turns, sim.wake_epochs_ms.clone())
    };
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "SimCluster leaked OriginAlloc<Processes> bytes after drop"
    );

    // Replay with the exact same seed -> must execute bit-identically!
    {
        let mut sim_b = SimCluster::with_code_and_atoms(
            4,
            0xCAFE_BABE_1234_5678,
            Arc::clone(&cs),
            Arc::clone(&atoms),
        );
        let _ = sim_b.spawn_beam_mfa(
            "c11_conc_suite",
            "ring_entry",
            &[
                DetachedTerm::immediate(RawWord::small(8)),
                DetachedTerm::immediate(RawWord::small(25)),
            ],
        );
        let _ = sim_b.spawn_beam_mfa(
            "c11_conc_suite",
            "monitor_alias_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );
        let _ = sim_b.spawn_beam_mfa(
            "c11_conc_suite",
            "trap_exit_fifo_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );
        let turns_b = sim_b.run_until_quiescent(24, 200_000);
        assert_eq!(
            turns_b, sim_turns_a,
            "same-seed SimCluster replay must execute identical turn count"
        );
        assert_eq!(
            sim_b.wake_epochs_ms, sim_epochs_a,
            "same-seed SimCluster replay must compress identical timer epochs"
        );
    }
    assert_eq!(Processes::live_bytes(), baseline_proc_bytes);

    // ------------------------------------------------------------------------
    // Part B: 4-OS-Thread `MultiSchedulerPool` Parallel Execution + Zero Leak!
    // ------------------------------------------------------------------------
    {
        let mut pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 32);
        let p_ring = pool.spawn_beam_mfa(
            "c11_conc_suite",
            "ring_entry",
            &[
                DetachedTerm::immediate(RawWord::small(8)),
                DetachedTerm::immediate(RawWord::small(25)),
            ],
        );
        let p_mon = pool.spawn_beam_mfa(
            "c11_conc_suite",
            "monitor_alias_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );
        let p_trap = pool.spawn_beam_mfa(
            "c11_conc_suite",
            "trap_exit_fifo_entry",
            &[DetachedTerm::immediate(RawWord::small(10))],
        );

        assert!(
            pool.wait_until_idle(Duration::from_secs(5)),
            "4-thread MultiSchedulerPool must reach idle quiescence within 5s"
        );

        let r_ring = match pool
            .completed_record(p_ring)
            .unwrap()
            .normal_return
            .unwrap()
        {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("expected immediate int, got {other:?}"),
        };
        let r_mon = match pool.completed_record(p_mon).unwrap().normal_return.unwrap() {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("expected immediate int, got {other:?}"),
        };
        let r_trap = match pool
            .completed_record(p_trap)
            .unwrap()
            .normal_return
            .unwrap()
        {
            DetachedTerm::Immediate(w) => w.as_small().unwrap(),
            other => panic!("expected immediate int, got {other:?}"),
        };
        assert_eq!(
            r_ring, oracle[0],
            "MultiSchedulerPool ring_entry diverged from OTP 29"
        );
        assert_eq!(
            r_mon, oracle[1],
            "MultiSchedulerPool monitor_alias_entry diverged from OTP 29"
        );
        assert_eq!(
            r_trap, oracle[2],
            "MultiSchedulerPool trap_exit_fifo_entry diverged from OTP 29"
        );

        pool.clear_completed_records();
        pool.shutdown_and_join();
    }
    assert_eq!(
        Processes::live_bytes(),
        baseline_proc_bytes,
        "MultiSchedulerPool leaked OriginAlloc<Processes> bytes after thread join & drop"
    );

    // ------------------------------------------------------------------------
    // Part C: Generational `PidSlot` Reuse Rejects Stale-Generation `Pid` Signals
    // ------------------------------------------------------------------------
    {
        let dir = PidSlotDirectory::new(2, 100, 101, 102);
        let (sched_a, pid_gen1, slot_a) = dir.reserve_pid_on(0);
        assert_eq!(sched_a, 0);
        assert!(dir.is_alive(pid_gen1));
        dir.release_pid(pid_gen1);
        assert!(!dir.is_alive(pid_gen1));

        // Next reservation on shard 0 pops the freed `slot_a` with incremented `generation`!
        let (_, pid_gen2, slot_b) = dir.reserve_pid_on(0);
        assert_eq!(slot_a, slot_b);
        assert_ne!(pid_gen1, pid_gen2);
        assert!(!dir.is_alive(pid_gen1));
        assert!(dir.is_alive(pid_gen2));

        // Sending to stale `pid_gen1` is rejected (`false`), while `pid_gen2` succeeds (`true`)!
        assert!(!dir.send_signal(
            pid_gen1,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload: DetachedTerm::immediate(RawWord::small(1)),
            },
        ));
        assert!(dir.send_signal(
            pid_gen2,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload: DetachedTerm::immediate(RawWord::small(2)),
            },
        ));
        dir.release_pid(pid_gen2);
    }
    assert_eq!(Processes::live_bytes(), baseline_proc_bytes);

    let _ = std::fs::remove_dir_all(&scratch_dir);
}

#[test]
fn multinode_priority_remote_link_exit_orders_ahead_and_clears_flag() {
    struct ScratchGuard(std::path::PathBuf);
    impl Drop for ScratchGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch_dir = std::env::temp_dir().join(format!(
        "dreamvm_multinode_prio_link_{}_{}",
        std::process::id(),
        dreamvm_core_actor::alloc_kernel_ref_id()
    ));
    std::fs::create_dir(&scratch_dir).unwrap();
    let _guard = ScratchGuard(scratch_dir.clone());

    let erl_src = r#"-module(remote_prio_link_probe).
-export([remote_worker/0, run_observer/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

remote_worker() ->
    receive
        {hello, Observer} ->
            Observer ! {worker_pid, self()},
            receive
                crash ->
                    erlang:exit(id({remote_boom, 42}))
            end
    end.

run_observer() ->
    false = erlang:process_flag(trap_exit, true),
    {priority_messages, false} = erlang:process_info(self(), priority_messages),
    {remote_worker, 'node_b@sim'} ! {hello, self()},
    RemotePid = receive
        {worker_pid, Pid} -> Pid
    end,
    true = erlang:link(RemotePid, [priority]),
    {priority_messages, true} = erlang:process_info(self(), priority_messages),
    self() ! {ordinary, 1},
    self() ! {ordinary, 2},
    RemotePid ! crash,
    %% Wait for the remote exit signal to arrive without consuming mailbox entries.
    receive after 50 -> ok end,
    M1 = receive A -> A end,
    M2 = receive B -> B end,
    M3 = receive C -> C end,
    {priority_messages, false} = erlang:process_info(self(), priority_messages),
    case {M1, M2, M3} of
        {{'EXIT', RemotePid, {remote_boom, 42}}, {ordinary, 1}, {ordinary, 2}} ->
            ok;
        Other ->
            {unexpected, Other}
    end.
"#;

    let src_path = scratch_dir.join("remote_prio_link_probe.erl");
    std::fs::write(&src_path, erl_src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "erlc must compile remote_prio_link_probe.erl"
    );
    let beam = std::fs::read(scratch_dir.join("remote_prio_link_probe.beam")).unwrap();
    let _ = std::fs::remove_dir_all(&scratch_dir);

    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0x9120_7144);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    let worker_pid =
        cluster.nodes[1].spawn_beam_mfa("remote_prio_link_probe", "remote_worker", &[]);
    let worker_name = cluster.nodes[1].atoms.intern("remote_worker");
    assert!(cluster.nodes[1].dir.register_name(worker_name, worker_pid));

    let observer_pid =
        cluster.nodes[0].spawn_beam_mfa("remote_prio_link_probe", "run_observer", &[]);
    let _summary = cluster.run_until_quiescent(1_000, 5_000);

    let rec = cluster.nodes[0]
        .completed_record(observer_pid)
        .expect("observer must complete");
    assert!(
        rec.uncaught_exception.is_none(),
        "run_observer crashed: {:?}",
        rec.exit_reason
    );
    assert!(
        matches!(
            rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(dreamvm_core_word::ATOM_OK)
        ),
        "expected ok from run_observer, got {:?}",
        rec.normal_return
    );
}
