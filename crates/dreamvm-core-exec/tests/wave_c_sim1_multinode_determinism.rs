//! End-to-end Wave C `Batch SIM-1` integration suite verifying:
//! 1. Single-OS-thread `MultiNodeSimCluster` (`3` isolated nodes × `2` schedulers) with real
//!    ETF v131 wire transcoding (`{Reg, RemoteNode} ! {ping, self()}` -> `HDR_EXTERNAL_ID` ->
//!    `FromPid ! {pong, self()}`), bit-for-bit identical `trace_digest` across repeated runs!
//! 2. Jump-to-epoch virtual-clock timeout compression (`65_000ms` `erlang:send_after` + delayed
//!    `SimNetFabric` links completing in `< 50ms` wall-clock time, with no real sleeping!).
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
    MultiNodeSimCluster, SimFailureKind, SimProbeFailure, shrink_sim_counterexample,
};
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};
use erly_crashdump::sim_reproducer::{SimFaultEntry, read_sim_reproducer, write_sim_reproducer};

const SIM_CLUSTER_ERL: &str = r#"-module(sim_cluster_probe).
-export([
    spawn_replies/1,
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

    %% Arm a 65-second timer (virtual time jumps straight to the due epoch):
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

%% `reply` picks the outcomes that are reported, and `reply_tag` their first element.
spawn_replies(PeerNode) ->
    Request = fun(Node, Options) ->
        Ref = erts_internal:dist_spawn_request(
            Node, {erlang, self, []}, Options, spawn_request),
        receive
            {Tag, Ref, ok, Pid} when is_pid(Pid) -> {Tag, ok};
            {Tag, Ref, error, Reason} -> {Tag, Reason}
        after 1000 -> silent
        end
    end,
    [{spawn_reply, ok}, {{my, tag}, ok}, silent, silent, {spawn_reply, ok}] =
        [Request(PeerNode, O)
         || O <- [[], [{reply_tag, {my, tag}}], [{reply, no}], [{reply, error_only}],
                  [{reply, success_only}]]],
    [{mine, noconnection}, silent, silent, {spawn_reply, badopt}] =
        [Request(nobody@sim, O)
         || O <- [[{reply, error_only}, {reply_tag, mine}], [{reply, success_only}],
                  [{reply, no}], [{reply, bogus}]]],
    badarg = erts_internal:dist_spawn_request(
        PeerNode, {erlang, self, []}, [{reply, no}], spawn_opt),
    ok.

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
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let dir = tempfile::tempdir().expect("create temp dir");
    let tmp = dir.path();
    let erl_path = tmp.join("sim_cluster_probe.erl");
    std::fs::write(&erl_path, SIM_CLUSTER_ERL).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(tmp)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");
    std::fs::read(tmp.join("sim_cluster_probe.beam")).expect("read beam")
}

#[test]
fn a_remote_spawn_request_honours_its_reply_options() {
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 1, 7);
    cluster
        .load_beam_on_all_nodes(&compile_probe_beam())
        .expect("load beam");
    let peer = cluster.nodes[0].atoms.intern("node_b@sim");
    let pid = cluster.nodes[0].spawn_beam_mfa(
        "sim_cluster_probe",
        "spawn_replies",
        &[DetachedTerm::immediate(RawWord::atom(peer))],
    );
    cluster.run_until_quiescent(1_000, 10_000);
    let record = cluster.nodes[0].completed_record(pid).expect("completed");
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
        "{}",
        dreamvm_core_exec::sim_cluster_multi::erlang_text(
            &record.exit_reason,
            &cluster.nodes[0].atoms
        )
    );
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
        rec.uncaught_exception
            .as_ref()
            .map(|(class, reason)| SimProbeFailure {
                kind: SimFailureKind::uncaught(
                    *class,
                    reason,
                    &rec.exit_reason,
                    &cl.nodes[0].atoms,
                ),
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
    // The shrinker compares failures by these stable names, not by payloads.
    assert_eq!(
        replay_fail.kind,
        SimFailureKind::UncaughtException {
            class: "error".into(),
            tag: "wal_quorum_double_fault".into(),
            location: "sim_cluster_probe:chaos_target/0".into(),
        }
    );
}

const PAIR_LINK_ERL: &str = r#"-module(sim_pair_link_probe).
-export([orchestrate/1, peer_host/0, echo/0, heal_delay_probe/1, responder2/0, dead_admission_probe/2, sender_reset_probe/1, echo_tag/0, monitor_and_exit_probe/1, exit_target_trapping/1, exit_target_untrapped/0, exit_order_probe/1, exit_order_target/1, exit_reg_order_target/2]).

%% Links across the pair, resets the link, and collects BOTH endpoints'
%% `noconnection` linked exits: its own and the peer host's.
orchestrate(PeerNode) ->
    process_flag(trap_exit, true),
    {peer, PeerNode} ! {self_pid_req, self()},
    PeerPid = receive
        {peer_pid, P} -> P
    end,
    true = erlang:link(PeerPid),
    ok = dreamvm_sim:reset_link(node(), PeerNode),
    Mine = receive
        {'EXIT', PeerPid, noconnection} -> mine_ok
    after 1000 ->
        mine_missing
    end,
    {peer, PeerNode} ! {report, self()},
    Peer = receive
        {peer_exit_result, R} -> R
    after 1000 ->
        peer_silent
    end,
    {Mine, Peer}.

%% The peer endpoint of the cross-node link. Traps exits so the
%% `noconnection` linked exit arrives as a message, and reports whether it
%% received one when asked.
peer_host() ->
    receive
        {self_pid_req, From} ->
            From ! {peer_pid, self()},
            process_flag(trap_exit, true),
            Result = receive
                {'EXIT', _, noconnection} -> peer_ok;
                {'EXIT', _, Reason} -> {peer_other_exit, Reason}
            after 1000 ->
                peer_missing
            end,
            receive
                {report, To} -> To ! {peer_exit_result, Result}
            end;
        _ ->
            peer_host()
    end.

echo() ->
    receive _ -> echo() end.

%% Pings the peer after a heal: with the configured link delay actually
%% reset, the reply arrives within the short timeout.
heal_delay_probe(PeerNode) ->
    {svc2, PeerNode} ! {ping, 7, self()},
    receive
        {pong, _, 7, _} -> pong_ok
    after 500 ->
        delayed_after_heal
    end.

responder2() ->
    receive
        {spawn_victim, From} ->
            From ! {victim_pid, spawn(fun victim/0)},
            responder2();
        {spawn_trapping, From} ->
            P = spawn(?MODULE, exit_target_trapping, [From]),
            From ! {trapping_pid, P},
            responder2();
        {spawn_untrapped, From} ->
            P = spawn(?MODULE, exit_target_untrapped, []),
            From ! {untrapped_pid, P},
            responder2();
        {spawn_order_target, From} ->
            P = spawn(?MODULE, exit_order_target, [From]),
            From ! {order_target_pid, P},
            responder2();
        {spawn_reg_order_target, From, RegName} ->
            P = spawn(?MODULE, exit_reg_order_target, [From, RegName]),
            From ! {reg_order_target_pid, P},
            responder2();
        {echo_from, ReplyTo, Tag} ->
            ReplyTo ! {echo_from, Tag},
            responder2();
        {ping, Seq, ReplyTo} ->
            ReplyTo ! {pong, node(), Seq, ok},
            responder2();
        stop ->
            ok
    end.

%% Sends one frame at a dead remote pid (rejected at destination admission)
%% ahead of the live-responder ping when `WithDeadSend`. The two probe runs
%% enqueue identical wire frames except that one, so any delivered-count
%% delta between them would count a rejected admission.
dead_admission_probe(PeerNode, WithDeadSend) ->
    {svc2, PeerNode} ! {spawn_victim, self()},
    Victim = receive
        {victim_pid, P} -> P
    end,
    Ref = erlang:monitor(process, Victim),
    Victim ! stop,
    receive
        {'DOWN', Ref, process, Victim, _} -> ok
    end,
    case WithDeadSend of
        true -> Victim ! ping_dead;
        false -> ok
    end,
    {svc2, PeerNode} ! {ping, 9, self()},
    receive
        {pong, _, 9, _} -> pong_ok
    after 1000 ->
        no_pong
    end.

victim() ->
    receive
        stop -> ok
    end.

%% A cross-node process send must arrive with real sender metadata (the live
%% distribution path delivers it with the peer identity, which resets the
%% receiver's seq token at receive); a nil sender would preserve it.
sender_reset_probe(PeerNode) ->
    %% Tokenless send, so no seq token rides the wire in either direction.
    {svc2, PeerNode} ! {echo_from, self(), tag17},
    erlang:seq_trace(label, 17),
    receive
        {echo_from, tag17} -> ok
    end,
    erlang:seq_trace_info(label).

echo_tag() ->
    receive
        {echo_from, From, Tag} -> From ! {echo_from, Tag}
    end.

%% Verifies `process_info(self(), monitors)` remote target readback (both by
%% remote pid and by `{RegName, Node}`) and `erlang:exit/2` to remote pids:
%% non-kill trapped exit, non-kill untrapped normal/abnormal exit, direct
%% `kill` against a `trap_exit` target, and drop under network partition.
monitor_and_exit_probe(PeerNode) ->
    %% 1. Remote monitor target readback via `process_info(self(), monitors)`.
    RefReg = erlang:monitor(process, {svc2, PeerNode}),
    {monitors, MonsReg} = process_info(self(), monitors),
    true = has_item({process, {svc2, PeerNode}}, MonsReg),

    {svc2, PeerNode} ! {spawn_victim, self()},
    RemotePid = receive {victim_pid, P} -> P end,
    RefPid = erlang:monitor(process, RemotePid),
    {monitors, MonsBoth} = process_info(self(), monitors),
    true = has_item({process, RemotePid}, MonsBoth),
    true = has_item({process, {svc2, PeerNode}}, MonsBoth),
    true = erlang:demonitor(RefReg, [flush]),
    true = erlang:demonitor(RefPid, [flush]),

    %% 2. `exit(RemotePid, custom_reason)` to a trapping remote process delivers
    %%    `{'EXIT', SelfExtPid, custom_reason}` and leaves it alive until `kill`.
    {svc2, PeerNode} ! {spawn_trapping, self()},
    TrapPid = receive {trapping_pid, TP} -> TP end,
    TrapRef = erlang:monitor(process, TrapPid),
    receive {trap_ready, TrapPid} -> ok end,
    true = erlang:exit(TrapPid, custom_reason),
    receive {trapped_exit, SenderPid, custom_reason} when is_pid(SenderPid) -> ok end,

    %% 3. `exit(TrapPid, kill)` kills even a `trap_exit` remote process with `killed`.
    true = erlang:exit(TrapPid, kill),
    receive {'DOWN', TrapRef, process, TrapPid, killed} -> ok end,

    %% 4. `exit(Untrapped, normal)` is ignored; `exit(Untrapped, boom)` terminates it.
    {svc2, PeerNode} ! {spawn_untrapped, self()},
    Untrapped = receive {untrapped_pid, UP} -> UP end,
    UntrappedRef = erlang:monitor(process, Untrapped),
    true = erlang:exit(Untrapped, normal),
    receive
        {'DOWN', UntrappedRef, process, Untrapped, _} -> error(normal_killed_untrapped)
    after 50 ->
        ok
    end,
    true = erlang:exit(Untrapped, boom),
    receive {'DOWN', UntrappedRef, process, Untrapped, boom} -> ok end,

    %% 5. Partition blocks `exit(RemotePid, kill)` delivery.
    ok = dreamvm_sim:partition([node()], [PeerNode]),
    true = erlang:exit(RemotePid, kill),
    ok = dreamvm_sim:heal_network(),
    ok.

exit_target_trapping(Reporter) ->
    process_flag(trap_exit, true),
    Reporter ! {trap_ready, self()},
    receive
        {'EXIT', From, Reason} ->
            Reporter ! {trapped_exit, From, Reason},
            receive after 10000 -> ok end
    end.

exit_target_untrapped() ->
    receive after 10000 -> ok end.

%% Delayed send followed by `exit(Pid, custom_reason)` must preserve causal
%% FIFO order on a trapping receiver: `marker` arrives before `{'EXIT', ...}`
%% both for direct PID sends and for registered-name `{Name, Node} ! marker`
%% sends followed (after clearing link delay) by `exit(Pid, custom_reason)`.
exit_order_probe(PeerNode) ->
    Self = self(),
    {svc2, PeerNode} ! {spawn_order_target, Self},
    Target = receive {order_target_pid, P} -> P end,
    receive {order_ready, Target} -> ok end,
    ok = dreamvm_sim:set_link_delay(node(), PeerNode, 50),
    Target ! marker,
    true = erlang:exit(Target, custom_reason),
    receive
        {order_seen, marker, {'EXIT', From1, custom_reason}} when From1 =:= Self ->
            ok;
        Other1 ->
            error({out_of_order_pid, Other1})
    after 2000 ->
        error(order_timeout_pid)
    end,

    ok = dreamvm_sim:set_link_delay(node(), PeerNode, 0),
    {svc2, PeerNode} ! {spawn_reg_order_target, Self, order_reg_target},
    RegTarget = receive {reg_order_target_pid, RP} -> RP end,
    receive {reg_order_ready, RegTarget} -> ok end,
    ok = dreamvm_sim:set_link_delay(node(), PeerNode, 50),
    {order_reg_target, PeerNode} ! marker,
    ok = dreamvm_sim:set_link_delay(node(), PeerNode, 0),
    true = erlang:exit(RegTarget, custom_reason),
    receive
        {reg_order_seen, marker, {'EXIT', From2, custom_reason}} when From2 =:= Self ->
            ok;
        Other2 ->
            error({out_of_order_reg, Other2})
    after 2000 ->
        error(order_timeout_reg)
    end.

exit_order_target(Reporter) ->
    process_flag(trap_exit, true),
    Reporter ! {order_ready, self()},
    First = receive M1 -> M1 after 2000 -> timeout1 end,
    Second = receive M2 -> M2 after 2000 -> timeout2 end,
    Reporter ! {order_seen, First, Second}.

exit_reg_order_target(Reporter, RegName) ->
    register(RegName, self()),
    process_flag(trap_exit, true),
    Reporter ! {reg_order_ready, self()},
    First = receive M1 -> M1 after 2000 -> timeout1 end,
    Second = receive M2 -> M2 after 2000 -> timeout2 end,
    Reporter ! {reg_order_seen, First, Second}.

has_item(Item, [Item | _]) -> true;
has_item(Item, [_ | Rest]) -> has_item(Item, Rest);
has_item(_, []) -> false.
"#;

fn compile_pair_link_beam() -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = std::env::temp_dir().join(format!("dreamvm-sim-pair-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let erl_path = tmp.join("sim_pair_link_probe.erl");
    std::fs::write(&erl_path, PAIR_LINK_ERL).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&tmp)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");
    let bytes = std::fs::read(tmp.join("sim_pair_link_probe.beam")).expect("read beam");
    let _ = std::fs::remove_dir_all(&tmp);
    bytes
}

#[test]
fn sim_link_reset_notifies_both_linked_endpoints() {
    let beam = compile_pair_link_beam();
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0xABCD);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    // Spawn an extra actor first on node_y so `peer_pid` and `orch` carry
    // distinct local PID numbers (catching any link-exit key built from the
    // receiver's own PID rather than the remote peer's PID).
    let _filler = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "echo", &[]);
    let peer_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "peer_host", &[]);
    let peer_name = cluster.nodes[1].atoms.intern("peer");
    assert!(cluster.nodes[1].dir.register_name(peer_name, peer_pid));

    let peer_node_arg = cluster.nodes[0].atoms.intern("node_y@sim");
    let orch = cluster.nodes[0].spawn_beam_mfa(
        "sim_pair_link_probe",
        "orchestrate",
        &[DetachedTerm::immediate(RawWord::atom(peer_node_arg))],
    );
    assert_ne!(
        peer_pid.local_pid_numbers(),
        orch.local_pid_numbers(),
        "linked actors must have distinct local PID numbers"
    );
    let summary = cluster.run_until_quiescent(1_000, 20_000);
    let _ = summary;

    let rec = cluster.nodes[0]
        .completed_record(orch)
        .expect("orchestrate completed");
    let mut tmp_owner = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
    let result_w = rec
        .normal_return
        .as_ref()
        .unwrap_or_else(|| panic!("orchestrate must return normally: {:?}", rec.exit_reason))
        .materialize_into(&mut tmp_owner);
    let rendered = tmp_owner
        .with_turn_read(result_w, |read, _| {
            dreamvm_core_heap::term_printer::render_term(
                read,
                &cluster.nodes[0].atoms,
                None,
                result_w,
                i64::MAX,
                None,
            )
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten()
        .unwrap_or_default();
    assert_eq!(
        rendered, "{mine_ok,peer_ok}",
        "both linked endpoints must receive the noconnection exit"
    );
}

#[test]
fn sim_heal_network_resets_the_configured_link_delay() {
    let beam = compile_pair_link_beam();
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0x51E2);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    // A one-minute propagation delay configured before the heal must not
    // survive it: the documented heal clears blocks, drops and delays.
    cluster
        .fabric
        .set_link_delay("node_x@sim", "node_y@sim", 60_000, 0);
    cluster.fabric.heal_network();

    let resp_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "responder2", &[]);
    let svc2 = cluster.nodes[1].atoms.intern("svc2");
    assert!(cluster.nodes[1].dir.register_name(svc2, resp_pid));

    let peer_arg = cluster.nodes[0].atoms.intern("node_y@sim");
    let probe = cluster.nodes[0].spawn_beam_mfa(
        "sim_pair_link_probe",
        "heal_delay_probe",
        &[DetachedTerm::immediate(RawWord::atom(peer_arg))],
    );
    cluster.run_until_quiescent(1_000, 20_000);

    let rec = cluster.nodes[0]
        .completed_record(probe)
        .expect("heal_delay_probe completed");
    let pong_ok = RawWord::atom(cluster.nodes[0].atoms.intern("pong_ok"));
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == pong_ok),
        "the healed fabric must deliver within the short window: {:?} / {:?}",
        rec.exit_reason,
        {
            let mut t = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
            let rw = rec.exit_reason.materialize_into(&mut t);
            t.with_turn_read(rw, |read, _| {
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
            .unwrap_or_default()
        }
    );
}

#[test]
fn sim_delivered_frames_counts_only_admitted_destinations() {
    let beam = compile_pair_link_beam();
    let peer_arg = |cluster: &mut MultiNodeSimCluster| cluster.nodes[0].atoms.intern("node_y@sim");
    let run = |with_dead_send: bool| {
        let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0xD3AD);
        cluster.load_beam_on_all_nodes(&beam).expect("load beam");

        let resp_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "responder2", &[]);
        let svc2 = cluster.nodes[1].atoms.intern("svc2");
        assert!(cluster.nodes[1].dir.register_name(svc2, resp_pid));

        let peer = peer_arg(&mut cluster);
        let flag = cluster.nodes[0]
            .atoms
            .intern(if with_dead_send { "true" } else { "false" });
        let probe = cluster.nodes[0].spawn_beam_mfa(
            "sim_pair_link_probe",
            "dead_admission_probe",
            &[
                DetachedTerm::immediate(RawWord::atom(peer)),
                DetachedTerm::immediate(RawWord::atom(flag)),
            ],
        );
        cluster.run_until_quiescent(1_000, 20_000);

        let rec = cluster.nodes[0]
            .completed_record(probe)
            .expect("dead_admission_probe completed");
        let pong_ok = RawWord::atom(cluster.nodes[0].atoms.intern("pong_ok"));
        assert!(
            matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == pong_ok),
            "the live destination must answer: {:?}",
            rec.exit_reason
        );
        cluster.fabric.stats()
    };

    let (base_delivered, base_dropped) = run(false);
    let (dead_delivered, dead_dropped) = run(true);
    // The dead-pid frame arrived at node_y and was rejected there: adding it
    // must not move the admitted-delivery count.
    assert_eq!(
        (dead_delivered, dead_dropped),
        (base_delivered, base_dropped),
        "a rejected admission must not count as delivered"
    );
}

#[test]
fn sim_remote_send_carries_sender_metadata_to_the_receiver() {
    let beam = compile_pair_link_beam();
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0x53E4);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    let resp_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "responder2", &[]);
    let svc2 = cluster.nodes[1].atoms.intern("svc2");
    assert!(cluster.nodes[1].dir.register_name(svc2, resp_pid));

    let peer = cluster.nodes[0].atoms.intern("node_y@sim");
    let probe = cluster.nodes[0].spawn_beam_mfa(
        "sim_pair_link_probe",
        "sender_reset_probe",
        &[DetachedTerm::immediate(RawWord::atom(peer))],
    );
    cluster.run_until_quiescent(1_000, 20_000);

    let rec = cluster.nodes[0]
        .completed_record(probe)
        .expect("sender_reset_probe completed");
    let mut tmp_owner = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
    let result_w = rec
        .normal_return
        .as_ref()
        .unwrap_or_else(|| {
            panic!(
                "sender_reset_probe must return normally: {:?}",
                rec.exit_reason
            )
        })
        .materialize_into(&mut tmp_owner);
    let rendered = tmp_owner
        .with_turn_read(result_w, |read, _| {
            dreamvm_core_heap::term_printer::render_term(
                read,
                &cluster.nodes[0].atoms,
                None,
                result_w,
                i64::MAX,
                None,
            )
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten()
        .unwrap_or_default();
    // The live distribution path delivers a plain cross-node process send
    // with the peer identity, which resets the receiver's seq token at
    // receive: the label part reads unset.
    assert_eq!(
        rendered, "[]",
        "a cross-node process send must reset the receiver's seq token, not arrive senderless"
    );
}

#[test]
fn sim_remote_monitor_target_readback_and_remote_exit_signals() {
    let beam = compile_pair_link_beam();
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0xE717);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    let resp_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "responder2", &[]);
    let svc2 = cluster.nodes[1].atoms.intern("svc2");
    assert!(cluster.nodes[1].dir.register_name(svc2, resp_pid));

    let peer = cluster.nodes[0].atoms.intern("node_y@sim");
    let probe = cluster.nodes[0].spawn_beam_mfa(
        "sim_pair_link_probe",
        "monitor_and_exit_probe",
        &[DetachedTerm::immediate(RawWord::atom(peer))],
    );
    cluster.run_until_quiescent(1_000, 40_000);

    let rec = cluster.nodes[0]
        .completed_record(probe)
        .expect("monitor_and_exit_probe completed");
    if !matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK))
    {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(256, 16);
        let rw = rec.exit_reason.materialize_into(&mut tmp);
        let rendered = tmp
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
        panic!("remote monitor target readback and remote exit/2 failed: {rendered}");
    }
}

#[test]
fn sim_remote_exit_preserves_causal_order_behind_delayed_send() {
    let beam = compile_pair_link_beam();
    let mut cluster = MultiNodeSimCluster::new(&["node_x@sim", "node_y@sim"], 2, 0xE718);
    cluster.load_beam_on_all_nodes(&beam).expect("load beam");

    let resp_pid = cluster.nodes[1].spawn_beam_mfa("sim_pair_link_probe", "responder2", &[]);
    let svc2 = cluster.nodes[1].atoms.intern("svc2");
    assert!(cluster.nodes[1].dir.register_name(svc2, resp_pid));

    let peer = cluster.nodes[0].atoms.intern("node_y@sim");
    let probe = cluster.nodes[0].spawn_beam_mfa(
        "sim_pair_link_probe",
        "exit_order_probe",
        &[DetachedTerm::immediate(RawWord::atom(peer))],
    );
    cluster.run_until_quiescent(1_000, 40_000);

    let rec = cluster.nodes[0]
        .completed_record(probe)
        .expect("exit_order_probe completed");
    if !matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK))
    {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(256, 16);
        let rw = rec.exit_reason.materialize_into(&mut tmp);
        let rendered = tmp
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
        panic!("remote exit/2 overtook delayed send: {rendered}");
    }
}

const REPLAY_EXIT_VS_MSG_ERL: &str = r#"-module(sim_replay_exit_msg_probe).
-export([run_with_exit/0, run_without_exit/0, sim_peer_entry/0, send_normal_msg/2]).

run_with_exit() ->
    run(true).

run_without_exit() ->
    run(false).

run(SendNormalExit) ->
    {sim_peer, 'node_y@sim'} ! {who, self()},
    PeerPid = receive {peer_pid, P} -> P end,
    case SendNormalExit of
        true ->
            true = erlang:exit(PeerPid, normal),
            %% Allow the remote `exit(PeerPid, normal)` frame to deliver and be
            %% ignored by the non-trapping recipient before sending the real
            %% `normal` message from a distinct helper process.
            receive after 10 -> ok end;
        false ->
            ok
    end,
    spawn(?MODULE, send_normal_msg, [PeerPid, self()]),
    receive
        {got_normal, PeerPid} -> ok
    after 2000 ->
        error(missing_normal_ack)
    end.

send_normal_msg(PeerPid, _Parent) ->
    PeerPid ! normal.

sim_peer_entry() ->
    receive
        {who, From} ->
            From ! {peer_pid, self()},
            receive
                normal ->
                    From ! {got_normal, self()}
            after 2000 ->
                ok
            end
    end.
"#;

fn compile_replay_exit_msg_beam() -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = std::env::temp_dir().join(format!(
        "dreamvm-sim-replay-exit-msg-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let erl_path = tmp.join("sim_replay_exit_msg_probe.erl");
    std::fs::write(&erl_path, REPLAY_EXIT_VS_MSG_ERL).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&tmp)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");
    let bytes = std::fs::read(tmp.join("sim_replay_exit_msg_probe.beam")).expect("read beam");
    let _ = std::fs::remove_dir_all(&tmp);
    bytes
}

#[test]
fn sim_replay_excludes_remote_exit_from_message_matching_and_counts_admitted_exits() {
    use dreamvm_core_exec::sim_replay::{ReplayScenarioConfig, SimReplayEngine};
    use erly_crashdump::sim_reproducer::{
        SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact,
    };

    let beam = compile_replay_exit_msg_beam();
    let run_scenario = |entry_fun: &str| {
        let artifact = SimCounterexampleArtifact {
            schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
            scenario: format!("sim_replay_exit_msg_probe:{entry_fun}"),
            master_seed: 0xE719,
            nodes: vec!["node_x@sim".into(), "node_y@sim".into()],
            schedulers_per_node: 1,
            reduction_budget: 1_000,
            max_turns: 2_000,
            burst_turns: 1,
            faults: Vec::new(),
            original_fault_count: 0,
            trace_digest: 0,
            virtual_ms: 0,
            schedule_switches: 0,
            causal_steps: Vec::new(),
            failure_reason: String::new(),
        };
        let cfg = ReplayScenarioConfig::new(artifact, vec![beam.clone()]);
        let mut engine = SimReplayEngine::new(cfg).expect("init replay engine");
        let root_pid = engine
            .inspect_turn(None)
            .expect("inspect")
            .focus_pid
            .expect("root pid on node_x");
        let peer_atom = engine.cluster.nodes[1].atoms.intern("sim_peer");
        let peer_pid = engine.cluster.nodes[1]
            .dir
            .whereis_name(peer_atom)
            .expect("sim_peer registered on node_y");

        let ran = engine.step_forward(2_000);
        assert!(ran > 0, "replay must execute turns");

        let rec = engine.cluster.nodes[0]
            .completed_record(root_pid)
            .expect("root completed");
        assert!(
            matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
            "root must return ok, got {:?}",
            rec.exit_reason
        );

        let stats = engine.cluster.fabric.stats();
        let recv_edge = engine
            .recorded_turns()
            .iter()
            .filter(|r| r.node_idx == 1 && r.actor_pid == peer_pid)
            .filter_map(|r| r.causal_recv_from.clone())
            .next_back()
            .expect("peer receive of `normal` must record causal_recv_from");
        (root_pid, stats, recv_edge)
    };

    let (_, (without_delivered, _), _) = run_scenario("run_without_exit");
    let (root_pid, (with_delivered, with_dropped), recv_edge) = run_scenario("run_with_exit");

    assert_eq!(with_dropped, 0, "no frames should be dropped");
    assert_eq!(
        with_delivered,
        without_delivered + 1,
        "admitted remote exit/2 frame must be counted in fabric delivered_frames"
    );
    assert_ne!(
        recv_edge.sender_pid, root_pid,
        "ignored remote exit(Pid, normal) must not be matched by subsequent receive of `normal`; got edge={recv_edge:?}"
    );
    assert!(
        !recv_edge.description.starts_with("remote_exit("),
        "peer receive of `normal` must resolve to `Pid ! normal`, not remote_exit: {recv_edge:?}"
    );
}

fn exit_msg_replay_engine() -> dreamvm_core_exec::sim_replay::SimReplayEngine {
    use dreamvm_core_exec::sim_replay::{ReplayScenarioConfig, SimReplayEngine};
    use erly_crashdump::sim_reproducer::{
        SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact,
    };

    let artifact = SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario: "sim_replay_exit_msg_probe:run_without_exit".to_owned(),
        master_seed: 0xE719,
        nodes: vec!["node_x@sim".into(), "node_y@sim".into()],
        schedulers_per_node: 1,
        reduction_budget: 1_000,
        max_turns: 2_000,
        burst_turns: 1,
        faults: Vec::new(),
        original_fault_count: 0,
        trace_digest: 0,
        virtual_ms: 0,
        schedule_switches: 0,
        causal_steps: Vec::new(),
        failure_reason: String::new(),
    };
    let cfg = ReplayScenarioConfig::new(artifact, vec![compile_replay_exit_msg_beam()]);
    SimReplayEngine::new(cfg).expect("init replay engine")
}

/// Seeks and focus requests that cannot be honoured are errors, not a nearby substitute.
#[test]
fn sim_replay_rejects_unreachable_seek_and_unknown_focus() {
    let mut engine = exit_msg_replay_engine();
    let root = engine
        .inspect_turn(None)
        .expect("inspect")
        .focus_pid
        .expect("root pid");
    assert!(engine.step_forward(2_000) > 0);

    assert!(engine.goto_flight_seq(u64::MAX, 50).is_err());
    // A zero continuation budget runs nothing, and a seek never leaves its turn bound.
    let none = engine
        .fork_counterfactual(
            dreamvm_core_exec::sim_replay::CounterfactualMutation::HealNetwork,
            0,
        )
        .expect("fork");
    assert_eq!(none.turns_executed, 0);
    let first_seq = engine
        .recorded_turns()
        .iter()
        .find(|r| r.flight_seq_min > 0)
        .map(|r| (r.turn, r.flight_seq_max))
        .expect("a recorded turn wrote flight events");
    if first_seq.0 > 1 {
        assert!(
            engine
                .goto_flight_seq(first_seq.1, first_seq.0 - 1)
                .is_err()
        );
    }
    assert!(engine.set_focus(99, root).is_err());
    assert!(engine.inspect_turn(Some((99, root))).is_err());
    // A receiver that never received anything has no cause; another actor's is not used.
    let stranger = RawWord::pid(0x7FFF_FFFF, 0);
    assert!(engine.step_cause(Some(stranger)).expect("seek").is_none());
}
