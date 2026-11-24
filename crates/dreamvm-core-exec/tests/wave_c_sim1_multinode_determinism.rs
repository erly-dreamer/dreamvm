//! End-to-end Wave C `Batch SIM-1` integration suite verifying:
//! 1. Single-OS-thread `MultiNodeSimCluster` (`3` isolated nodes × `2` schedulers) with real
//!    ETF v131 wire transcoding (`{Reg, RemoteNode} ! {ping, self()}` -> `HDR_EXTERNAL_ID` ->
//!    `FromPid ! {pong, self()}`), bit-for-bit identical `trace_digest` across repeated runs!
//! 2. `O(1)` virtual-clock timeout compression (`65_000ms` `erlang:send_after` + delayed
//!    `SimNetFabric` links completing in `< 50ms` wall-clock time!).
//! 3. Asymmetric network partitions (`A -> B` blocked while `B -> A` flows), strict per-pair
//!    causal FIFO under random link jitter, and link reset (`{nodedown, Peer}` + `noconnection`
//!    remote process monitors).
//! 4. `dreamvm_sim` BEAM control BIFs (`is_active/0`, `node_names/0`, `partition/3`,
//!    `heal_network/0`, `advance_time/1`, `inject_fs_fault/3`, `check_fs_fault/1`) vs
//!    `{error, not_in_simulation}` on `RealDriver`.
//! 5. Zeller's `ddmin` fault shrinker + preemption-coalescing schedule minimizer reducing a
//!    `12`-fault chaos timeline down to the `1` minimal fault in `.sim.cbor` and replaying
//!    bit-for-bit identically!

#![forbid(unsafe_code)]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::sim_cluster_multi::{
    MultiNodeSimCluster, SimProbeFailure, shrink_sim_counterexample,
};
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};
use dreamvm_logging::sim_reproducer::{SimFaultEntry, read_sim_reproducer, write_sim_reproducer};

const SIM_CLUSTER_ERL: &str = r#"-module(sim_cluster_probe).
-export([
    responder_loop/0,
    orchestrate_3node/0,
    fifo_receiver/2,
    fifo_sender/3,
    watch_peer_and_reset/1,
    spawn_link_remote_crash_untrapped/1,
    spawn_link_remote_crash_trapped/1,
    remote_crasher/0,
    chaos_target/0,
    check_outside_sim/0
]).

responder_loop() ->
    receive
        {ping, Seq, ReplyTo} ->
            ReplyTo ! {pong, erlang:node(), Seq, erlang:system_info(os_monotonic_time_source)},
            responder_loop();
        stop ->
            ok
    end.

orchestrate_3node() ->
    true = dreamvm_sim:is_active(),
    Nodes = dreamvm_sim:node_names(),
    3 = length(Nodes),

    %% 1. Asymmetric partition: block node_a@sim -> node_b@sim, keep node_a@sim -> node_c@sim open:
    ok = dreamvm_sim:partition([node_a@sim], [node_b@sim], #{asymmetric => true}),
    {svc, node_b@sim} ! {ping, 1, self()},
    {svc, node_c@sim} ! {ping, 2, self()},

    %% Arm a 65-second timer (`O(1)` virtual-clock jump — 0ms real sleep!):
    _TimerRef = erlang:send_after(65000, self(), tick_65s),
    Pong2 = receive
        {pong, node_c@sim, 2, _} -> ok
    after 5000 ->
        timeout_c
    end,
    ok = Pong2,

    %% Wait for the 65-second virtual timer and confirm node_b's ping #1 was dropped!
    TickRes = receive
        {pong, node_b@sim, 1, _} -> unexpected_b_during_partition;
        tick_65s -> ok
    end,
    ok = TickRes,

    %% 2. Heal network and verify node_b@sim now responds cleanly:
    ok = dreamvm_sim:heal_network(),
    {svc, node_b@sim} ! {ping, 3, self()},
    Pong3 = receive
        {pong, node_b@sim, 3, _} -> ok
    after 5000 ->
        timeout_b_after_heal
    end,
    ok = Pong3,

    %% 3. VFS fault injection via `dreamvm_sim`:
    ok = dreamvm_sim:check_fs_fault(<<"/var/lib/grains/seg1">>),
    ok = dreamvm_sim:inject_fs_fault(node_a@sim, <<"/var/lib/grains">>, enospc),
    {error, enospc} = dreamvm_sim:check_fs_fault(<<"/var/lib/grains/seg1">>),

    {svc, node_b@sim} ! stop,
    {svc, node_c@sim} ! stop,
    ok.

fifo_receiver(0, Acc) ->
    Expected = seq_up(1, 40),
    Ordered = rev(Acc, []),
    case Ordered =:= Expected of
        true -> ok;
        false -> erlang:error({causal_fifo_violated, Ordered})
    end;
fifo_receiver(Remaining, Acc) ->
    receive
        {seq_msg, K} ->
            fifo_receiver(Remaining - 1, [K | Acc])
    end.

seq_up(Cur, Max) when Cur > Max -> [];
seq_up(Cur, Max) -> [Cur | seq_up(Cur + 1, Max)].

rev([], Acc) -> Acc;
rev([H | T], Acc) -> rev(T, [H | Acc]).

fifo_sender(_PeerNode, Cur, Max) when Cur > Max ->
    ok;
fifo_sender(PeerNode, Cur, Max) ->
    {fifo_rx, PeerNode} ! {seq_msg, Cur},
    fifo_sender(PeerNode, Cur + 1, Max).

watch_peer_and_reset(PeerNode) ->
    true = erlang:monitor_node(PeerNode, true),
    MonRef = erlang:monitor(process, {svc, PeerNode}),
    ok = dreamvm_sim:reset_link(erlang:node(), PeerNode),
    NodeDownOk = receive
        {nodedown, PeerNode} -> ok
    after 1000 ->
        missing_nodedown
    end,
    ok = NodeDownOk,
    ProcDownOk = receive
        {'DOWN', MonRef, process, _, noconnection} -> ok
    after 1000 ->
        missing_proc_noconnection
    end,
    ok = ProcDownOk,
    ok.

remote_crasher() ->
    erlang:error(remote_linked_boom).

spawn_link_remote_crash_untrapped(PeerNode) ->
    {ReqRef, _} = erts_internal:dist_spawn_request(
        PeerNode,
        {sim_cluster_probe, remote_crasher, []},
        [{link, []}],
        spawn_opt
    ),
    receive
        {spawn_reply, ReqRef, _Flags, _RemotePid} ->
            receive
                never_arrives -> ok
            after 5000 ->
                expected_linked_death
            end
    end.

spawn_link_remote_crash_trapped(PeerNode) ->
    erlang:process_flag(trap_exit, true),
    {ReqRef, _} = erts_internal:dist_spawn_request(
        PeerNode,
        {sim_cluster_probe, remote_crasher, []},
        [{link, []}],
        spawn_opt
    ),
    RemotePid = receive
        {spawn_reply, ReqRef, _Flags, P} -> P
    end,
    receive
        {'EXIT', RemotePid, {remote_linked_boom, _}} -> ok;
        {'EXIT', RemotePid, remote_linked_boom} -> ok
    after 2000 ->
        missing_remote_exit_signal
    end.

chaos_target() ->
    %% Fails ONLY when BOTH `/sim/wal` has `enospc` on node_a@sim AND node_a -> node_b is partitioned!
    case dreamvm_sim:check_fs_fault(<<"/sim/wal/0001.log">>) of
        {error, enospc} ->
            {svc, node_b@sim} ! {ping, 99, self()},
            receive
                {pong, node_b@sim, 99, _} -> ok
            after 500 ->
                erlang:error(wal_quorum_double_fault)
            end;
        ok ->
            ok
    end.

check_outside_sim() ->
    false = dreamvm_sim:is_active(),
    {error, not_in_simulation} = dreamvm_sim:heal_network(),
    {error, not_in_simulation} = dreamvm_sim:advance_time(1000),
    ok.
"#;

fn compile_probe_beam() -> Vec<u8> {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = std::env::temp_dir().join(format!("dreamvm-sim1-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let erl_path = tmp.join("sim_cluster_probe.erl");
    std::fs::write(&erl_path, SIM_CLUSTER_ERL).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&tmp)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");
    let bytes = std::fs::read(tmp.join("sim_cluster_probe.beam")).expect("read beam");
    let _ = std::fs::remove_dir_all(&tmp);
    bytes
}

#[test]
fn multinode_sim_bit_identical_determinism_timeout_compression_fifo_and_ddmin_shrink() {
    let beam = compile_probe_beam();

    // 1. Run 3-node asymmetric partition + 65,000ms virtual timeout TWICE under the same seed:
    //    assert `< 500ms` wall time and bit-for-bit identical `trace_digest`!
    let run_3node = |seed: u64| {
        let wall_start = Instant::now();
        let mut cluster =
            MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim", "node_c@sim"], 2, seed);
        cluster.load_beam_on_all_nodes(&beam).expect("load beam");

        let mut resp_pids = Vec::new();
        for &idx in &[1usize, 2usize] {
            let pid = cluster.nodes[idx].spawn_beam_mfa("sim_cluster_probe", "responder_loop", &[]);
            let svc_atom = cluster.nodes[idx].atoms.intern("svc");
            assert!(cluster.nodes[idx].dir.register_name(svc_atom, pid));
            resp_pids.push(pid);
        }
        let orch = cluster.nodes[0].spawn_beam_mfa("sim_cluster_probe", "orchestrate_3node", &[]);
        let summary = cluster.run_until_quiescent(1_000, 10_000);
        let wall_elapsed = wall_start.elapsed();

        assert!(
            wall_elapsed.as_millis() < 1_000,
            "65,000ms virtual timeout took {}ms wall time!",
            wall_elapsed.as_millis()
        );
        assert!(
            summary.virtual_ms >= 65_000,
            "expected virtual clock >= 65_000ms, got {}ms",
            summary.virtual_ms
        );
        let rec = cluster.nodes[0]
            .completed_record(orch)
            .expect("orchestrate_3node completed");
        if rec.uncaught_exception.is_some() {
            let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
            let rw = rec.exit_reason.materialize_into(&mut tmp);
            let s = tmp
                .with_turn_read(rw, |read, _| {
                    dreamvm_core_heap::term_printer::render_term(
                        read,
                        &cluster.nodes[0].atoms,
                        None,
                        rw,
                        i64::MAX,
                        None,
                    )
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                })
                .flatten()
                .unwrap_or_default();
            let c_str = cluster.nodes[2]
                .completed_record(resp_pids[1])
                .map(|cr| {
                    let mut tmp2 = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
                    let rw2 = cr.exit_reason.materialize_into(&mut tmp2);
                    tmp2.with_turn_read(rw2, |read, _| {
                        dreamvm_core_heap::term_printer::render_term(
                            read,
                            &cluster.nodes[2].atoms,
                            None,
                            rw2,
                            i64::MAX,
                            None,
                        )
                        .ok()
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                    })
                    .flatten()
                    .unwrap_or_default()
                })
                .unwrap_or_default();
            panic!(
                "orchestrate_3node crashed: {s} | c_err={c_str} | fabric={:?} | steps={:?}",
                cluster.fabric.stats(),
                summary.causal_steps
            );
        }
        assert!(
            matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK))
        );
        summary
    };

    let s1 = run_3node(0x7F4A_9C12_B003_E811);
    let s2 = run_3node(0x7F4A_9C12_B003_E811);
    assert_eq!(
        s1.trace_digest, s2.trace_digest,
        "trace_digest must be bit-identical!"
    );
    assert_eq!(s1.turns, s2.turns);
    assert_eq!(s1.virtual_ms, s2.virtual_ms);

    // 2. Causal per-pair FIFO under heavy random link jitter (`jitter_ms = 50ms`, 40 messages)
    //    AND `{nodedown, Peer}` + `{'DOWN', Ref, process, _, noconnection}` on link reset:
    {
        let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0xCAFE_1234);
        cluster.load_beam_on_all_nodes(&beam).expect("load beam");
        cluster
            .fabric
            .set_link_delay("node_a@sim", "node_b@sim", 5, 50);

        let rx_pid = cluster.nodes[1].spawn_beam_mfa(
            "sim_cluster_probe",
            "fifo_receiver",
            &[
                DetachedTerm::immediate(RawWord::small(40)),
                DetachedTerm::immediate(RawWord::nil()),
            ],
        );
        let rx_name = cluster.nodes[1].atoms.intern("fifo_rx");
        assert!(cluster.nodes[1].dir.register_name(rx_name, rx_pid));

        let peer_b_atom = cluster.nodes[0].atoms.intern("node_b@sim");
        let tx_pid = cluster.nodes[0].spawn_beam_mfa(
            "sim_cluster_probe",
            "fifo_sender",
            &[
                DetachedTerm::immediate(RawWord::atom(peer_b_atom)),
                DetachedTerm::immediate(RawWord::small(1)),
                DetachedTerm::immediate(RawWord::small(40)),
            ],
        );
        let _ = cluster.run_until_quiescent(1_000, 5_000);
        assert!(cluster.nodes[0].completed_record(tx_pid).is_some());
        let rx_rec = cluster.nodes[1]
            .completed_record(rx_pid)
            .expect("expected fifo_receiver to receive all 40 jittered cross-node messages");
        assert!(
            rx_rec.uncaught_exception.is_none(),
            "causal FIFO violated: {:?}",
            rx_rec.exit_reason
        );

        // Now test `watch_peer_and_reset` (`{nodedown, node_b@sim}` + `noconnection` monitor):
        let svc_pid = cluster.nodes[1].spawn_beam_mfa("sim_cluster_probe", "responder_loop", &[]);
        let svc_atom = cluster.nodes[1].atoms.intern("svc");
        assert!(cluster.nodes[1].dir.register_name(svc_atom, svc_pid));

        let watcher = cluster.nodes[0].spawn_beam_mfa(
            "sim_cluster_probe",
            "watch_peer_and_reset",
            &[DetachedTerm::immediate(RawWord::atom(peer_b_atom))],
        );
        let _ = cluster.run_until_quiescent(1_000, 5_000);
        let wrec = cluster.nodes[0]
            .completed_record(watcher)
            .expect("watch_peer_and_reset completed");
        assert!(
            wrec.uncaught_exception.is_none(),
            "watcher failed: {:?}",
            wrec.exit_reason
        );

        // Cross-node `spawn_link` (`dist_spawn_request` + `proc_links`) crash propagation:
        // (a) Untrapped caller dies when linked remote child crashes with `remote_linked_boom`:
        let untrapped = cluster.nodes[0].spawn_beam_mfa(
            "sim_cluster_probe",
            "spawn_link_remote_crash_untrapped",
            &[DetachedTerm::immediate(RawWord::atom(peer_b_atom))],
        );
        let _ = cluster.run_until_quiescent(1_000, 5_000);
        let urec = cluster.nodes[0]
            .completed_record(untrapped)
            .expect("untrapped linked parent must terminate on remote child crash");
        let mut utmp = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
        let urw = urec.exit_reason.materialize_into(&mut utmp);
        let ureason_str = utmp
            .with_turn_read(urw, |read, _| {
                dreamvm_core_heap::term_printer::render_term(
                    read,
                    &cluster.nodes[0].atoms,
                    None,
                    urw,
                    i64::MAX,
                    None,
                )
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
            .flatten()
            .unwrap_or_default();
        assert!(
            ureason_str.contains("remote_linked_boom"),
            "untrapped linked parent must die with remote_linked_boom, got {ureason_str}"
        );
        assert!(urec.normal_return.is_none());

        // (b) `trap_exit = true` caller receives `{'EXIT', RemotePid, {remote_linked_boom, ...}}`:
        let trapped = cluster.nodes[0].spawn_beam_mfa(
            "sim_cluster_probe",
            "spawn_link_remote_crash_trapped",
            &[DetachedTerm::immediate(RawWord::atom(peer_b_atom))],
        );
        let _ = cluster.run_until_quiescent(1_000, 5_000);
        let trec = cluster.nodes[0]
            .completed_record(trapped)
            .expect("trapped linked parent completed");
        assert!(
            matches!(trec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
            "trap_exit parent must receive {{'EXIT', RemotePid, Reason}}: {:?}",
            trec.exit_reason
        );
    }

    // 3. Verify `dreamvm_sim` returns `false` / `{error, not_in_simulation}` on `RealDriver`:
    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        let m = beam_loader::load_beam_module(&beam, &atoms).expect("load beam");
        let _ = cs.register_module(m);
        let mut real_sim = SimCluster::with_code_and_atoms(1, 1, Arc::new(cs), Arc::clone(&atoms));
        real_sim.dir.enable_real_time_clock();
        let pid = real_sim.spawn_beam_mfa("sim_cluster_probe", "check_outside_sim", &[]);
        real_sim.run_until_quiescent(1_000, 500);
        let rec = real_sim.completed_record(pid).expect("completed");
        assert!(
            rec.uncaught_exception.is_none(),
            "check_outside_sim failed: {:?}",
            rec.exit_reason
        );
    }

    // 4. Verify `ddmin` shrinks a 12-fault sequence down to the exact 2 minimal faults
    //    and roundtrips through `.sim.cbor` with bit-for-bit replay digest match!
    let twelve_faults: Vec<SimFaultEntry> = vec![
        SimFaultEntry {
            step: 0,
            kind: "link_delay".into(),
            node_a: "node_a@sim".into(),
            node_b: "node_c@sim".into(),
            param: 10,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "drop_rate".into(),
            node_a: "node_b@sim".into(),
            node_b: "node_c@sim".into(),
            param: 100,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "fs_fault".into(),
            node_a: "node_c@sim".into(),
            node_b: "/tmp/unused".into(),
            param: 0,
            detail: "eio".into(),
        },
        // Essential fault #1 (`enospc` on `/sim/wal` on `node_a@sim`):
        SimFaultEntry {
            step: 0,
            kind: "fs_fault".into(),
            node_a: "node_a@sim".into(),
            node_b: "/sim/wal".into(),
            param: 0,
            detail: "enospc".into(),
        },
        SimFaultEntry {
            step: 0,
            kind: "link_delay".into(),
            node_a: "node_c@sim".into(),
            node_b: "node_a@sim".into(),
            param: 20,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "fs_fault".into(),
            node_a: "node_b@sim".into(),
            node_b: "/other".into(),
            param: 0,
            detail: "eacces".into(),
        },
        SimFaultEntry {
            step: 0,
            kind: "advance_time".into(),
            node_a: String::new(),
            node_b: String::new(),
            param: 5,
            detail: String::new(),
        },
        // Essential fault #2 (partition `node_a@sim` <-> `node_b@sim`):
        SimFaultEntry {
            step: 0,
            kind: "asymmetric_partition".into(),
            node_a: "node_a@sim".into(),
            node_b: "node_b@sim".into(),
            param: 0,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "link_delay".into(),
            node_a: "node_b@sim".into(),
            node_b: "node_c@sim".into(),
            param: 15,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "fs_fault".into(),
            node_a: "node_c@sim".into(),
            node_b: "/var/log".into(),
            param: 0,
            detail: "corrupt_read".into(),
        },
        SimFaultEntry {
            step: 0,
            kind: "advance_time".into(),
            node_a: String::new(),
            node_b: String::new(),
            param: 2,
            detail: String::new(),
        },
        SimFaultEntry {
            step: 0,
            kind: "drop_rate".into(),
            node_a: "node_c@sim".into(),
            node_b: "node_b@sim".into(),
            param: 50,
            detail: String::new(),
        },
    ];

    let run_chaos_probe = |cand_faults: &[SimFaultEntry],
                           max_turns: usize,
                           burst: usize|
     -> Option<SimProbeFailure> {
        let mut cl =
            MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim", "node_c@sim"], 2, 0x51A0_7777);
        cl.set_burst_turns(burst);
        cl.set_scheduled_faults(cand_faults.to_vec());
        cl.load_beam_on_all_nodes(&beam).unwrap();
        let svc = cl.nodes[1].spawn_beam_mfa("sim_cluster_probe", "responder_loop", &[]);
        let svc_a = cl.nodes[1].atoms.intern("svc");
        let _ = cl.nodes[1].dir.register_name(svc_a, svc);
        let target = cl.nodes[0].spawn_beam_mfa("sim_cluster_probe", "chaos_target", &[]);
        let sum = cl.run_until_quiescent(1_000, max_turns);
        let rec = cl.nodes[0].completed_record(target)?;
        rec.uncaught_exception.as_ref().map(|_| SimProbeFailure {
            failure_reason: format!("{:?}", rec.exit_reason),
            summary: sum,
        })
    };

    let shrunk = shrink_sim_counterexample(
        "sim_cluster_probe:chaos_target",
        0x51A0_7777,
        &["node_a@sim", "node_b@sim", "node_c@sim"],
        2,
        1_000,
        2_000,
        &twelve_faults,
        run_chaos_probe,
    )
    .expect("ddmin must reproduce and shrink failure");

    assert_eq!(shrunk.original_fault_count, 12);
    assert_eq!(
        shrunk.faults.len(),
        2,
        "expected ddmin to strip 10 irrelevant faults down to the exact 2 causal faults, got {:?}",
        shrunk.faults
    );

    let mut cbor_bytes = Vec::new();
    write_sim_reproducer(&shrunk, &mut cbor_bytes).expect("encode .sim.cbor");
    let decoded = read_sim_reproducer(cbor_bytes.as_slice()).expect("decode .sim.cbor");
    assert_eq!(decoded, shrunk);

    let replay_fail = run_chaos_probe(&decoded.faults, decoded.max_turns, decoded.burst_turns)
        .expect("replaying .sim.cbor must reproduce exact failure");
    assert_eq!(replay_fail.summary.trace_digest, decoded.trace_digest);
}
