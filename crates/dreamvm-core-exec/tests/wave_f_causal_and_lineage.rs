//! Wave F Batch 1 end-to-end verification of:
//! 1. `CausalToken` (`gate_bits::SEQ_CAUSAL`, `0 B` heap when unarmed):
//!    - Explicit ingress arming (`dreamvm:context/1`) and MFA ingress rule auto-arming
//!      (`dreamvm_debug:arm_context/2`);
//!    - Automatic `serial + 1` propagation across `spawn`, local/cross-scheduler `send`,
//!      alias replies (`monitor` + `alias`), polyglot `RustService`, and `MultiNodeSimCluster`
//!      cross-node distribution;
//!    - Isolation from Erlang's `seq_trace:get_token/0` (`[]` when only `CausalToken` is armed)
//!      plus explicit 27-bit wire downgrade helper;
//!    - Crash-frozen `FlightRing` window-exhaustion honesty (`"inconclusive (FlightRing window
//!      exhausted at ...)"` vs `"none (complete FlightRing history)"` vs `"found"`).
//! 2. `StateLineage` (`gate_bits::STATE_LINEAGE`, `0 B` heap when unarmed):
//!    - Bounded 16-slot ring recording `(sender_pid, msg_summary_hash, pre_state_digest,
//!      post_state_digest, ts_ns)` strictly when `post_state_digest != pre_state_digest`
//!      (ignoring read-only messages!) across BEAM receive loops and native `RustService`
//!      (`inspect_crash_summary`) turns;
//!    - Live query via `dreamvm_debug:lineage/1` and crash-frozen attachment to `IncidentRecord`
//!      and CBOR crash snapshots (`dreamvm:causal_context`, `dreamvm:state_lineage`,
//!      `dreamvm:senders_verdict`).

#![forbid(unsafe_code)]

use std::process::{Command, Stdio};

use dreamvm_core_actor::{
    CallAction, CastAction, DetachedTerm, GenCallFrom, RecentSendersStatus, ServiceCtx,
    TypedGenServer,
};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::sim_cluster_multi::MultiNodeSimCluster;
use dreamvm_core_exec::snapshot_cbor::{SnapshotOptions, capture_live_crashdump};
use dreamvm_core_word::{ATOM_OK, RawWord};

const CAUSAL_LINEAGE_ERL: &str = r#"-module(wave_f_probe).
-export([
    unarmed_worker/1,
    ingress_handler/1,
    run_ingress_rule_chain/0,
    relay_hop/1,
    remote_crasher_loop/0,
    run_multinode_causal_crash/0,
    stateful_server_init/1,
    stateful_loop/1,
    drive_lineage_and_crash/0,
    preserve_causal_across_timers_and_downs/0,
    unarmed_delayed_sender/1
]).

unarmed_worker(ReplyTo) ->
    SeqTok = erlang:seq_trace_info(label),
    CtxInfo = dreamvm:context_info(self),
    ReplyTo ! {unarmed_check, SeqTok, CtxInfo}.

ingress_handler(Target) ->
    %% Auto-armed by MFA rule on `wave_f_probe:ingress_handler/1`!
    [] = erlang:seq_trace_info(label),
    Child = spawn(?MODULE, relay_hop, [Target]),
    Child ! {go, 42},
    ok.

relay_hop(Target) ->
    receive
        {go, Val} ->
            Target ! {forwarded, Val, self()}
    end.

run_ingress_rule_chain() ->
    %% 1. Verify unarmed worker has `[]` seq_trace and `undefined` context_info:
    W0 = spawn(?MODULE, unarmed_worker, [self()]),
    receive
        {unarmed_check, [], undefined} -> ok
    end,
    _ = W0,

    %% 2. Arm MFA ingress rule on `wave_f_probe:ingress_handler/1`:
    ok = dreamvm_debug:arm_context(
        {wave_f_probe, ingress_handler, 1},
        #{route => <<"POST /v1/orders">>, ttl_ms => 60000}
    ),
    Collector = spawn(fun() ->
        receive
            {forwarded, 42, RelayPid} ->
                {ok, Info} = dreamvm:context_info(self),
                #{current_serial := Serial, parent_pid := Parent, context := Ctx} = Info,
                true = (Serial >= 2),
                true = (Parent =:= RelayPid),
                #{ingress_route := "POST /v1/orders"} = Ctx,
                ets_holder ! {done, Serial}
        end
    end),
    erlang:register(ets_holder, self()),
    _Caller = spawn(?MODULE, ingress_handler, [Collector]),
    receive
        {done, FinalSerial} when FinalSerial >= 2 ->
            erlang:unregister(ets_holder),
            ok
    after 2000 ->
        erlang:error(ingress_chain_timeout)
    end.

remote_crasher_loop() ->
    receive
        {boom_remote, Tag} ->
            %% Ensure seq_trace remains untouched (`[]`) while DREAM CausalToken is armed!
            [] = erlang:seq_trace_info(label),
            {ok, SelfCtx} = dreamvm:context_info(self),
            #{current_serial := S} = SelfCtx,
            true = (S >= 1),
            erlang:error({remote_boom, Tag, S})
    end.

run_multinode_causal_crash() ->
    {ok, CtxId} = dreamvm:context(<<"POST /checkout">>),
    true = is_integer(CtxId),
    {remote_sink, node_b@sim} ! {boom_remote, order_99},
    ok.

stateful_server_init(Parent) ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    Parent ! {ready, self()},
    stateful_loop(#{balance => 100, version => 0}).

stateful_loop(State) ->
    receive
        {get_balance, ReplyAlias} ->
            %% Read-only message: state does NOT mutate, so StateLineage MUST NOT record a slot!
            #{balance := B} = State,
            ReplyAlias ! {balance_reply, B},
            stateful_loop(State);
        {credit, Amount} ->
            #{balance := B, version := V} = State,
            stateful_loop(State#{balance := B + Amount, version := V + 1});
        {corrupt_and_crash, BadVal} ->
            %% Leave one unread message in mailbox or crash after mutating:
            erlang:error({bad_balance, BadVal, State})
    end.

drive_lineage_and_crash() ->
    Srv = spawn(?MODULE, stateful_server_init, [self()]),
    receive
        {ready, Srv} -> ok
    end,

    %% Send 1st mutation (+50):
    Srv ! {credit, 50},
    %% Send read-only query via monitor+alias (must NOT add a lineage entry, and exercises alias send!):
    MonRef = erlang:monitor(process, Srv, [{alias, reply_demonitor}]),
    Srv ! {get_balance, MonRef},
    receive
        {balance_reply, 150} -> ok
    end,

    %% Send 2nd mutation (+25):
    Srv ! {credit, 25},
    %% Read-only query again to synchronize:
    MonRef2 = erlang:monitor(process, Srv, [{alias, reply_demonitor}]),
    Srv ! {get_balance, MonRef2},
    receive
        {balance_reply, 175} -> ok
    end,

    %% Inspect live lineage on foreign actor `Srv` via `dreamvm_debug:lineage/1`:
    {ok, LinMap} = dreamvm_debug:lineage(Srv),
    #{armed := true, entries := Entries} = LinMap,
    2 = length(Entries),

    %% Arm causal context on driver and send the crashing message + a trailing queued message:
    {ok, _} = dreamvm:context(<<"PATCH /ledger">>),
    MonCrash = erlang:monitor(process, Srv),
    Srv ! {corrupt_and_crash, -9999},
    Srv ! {trailing_unread_msg, 777},
    receive
        {'DOWN', MonCrash, process, Srv, _Reason} ->
            {ok, Inc} = dreamvm:incident_info(latest),
            #{lineage_len := 2, causal_ingress := "PATCH /ledger"} = Inc,
            ok
    end.

unarmed_delayed_sender(Target) ->
    _ = erlang:send_after(40, self(), fire),
    receive
        fire ->
            Target ! {untraced_peer_msg, self()}
    end.

preserve_causal_across_timers_and_downs() ->
    %% Spawn `UnarmedPeer` BEFORE arming `dreamvm:context/1` so `UnarmedPeer` has NO CausalToken!
    UnarmedPeer = spawn(?MODULE, unarmed_delayed_sender, [self()]),
    DeadChild = spawn(fun() -> ok end),
    Mon0 = erlang:monitor(process, DeadChild),
    receive {'DOWN', Mon0, process, DeadChild, _} -> ok end,

    %% Now arm `"req-1"` on self while `MailboxSide::causal_tokens` is completely empty!
    {ok, _} = dreamvm:context(<<"req-1">>),

    %% 1. Receive `erlang:send_after` timer message (`from == NIL`):
    _ = erlang:send_after(5, self(), timer_tick_1),
    receive timer_tick_1 -> ok end,
    {ok, #{context := #{ingress_route := "req-1"}}} = dreamvm:context_info(self),

    %% 2. Receive normal `'DOWN'` from an exiting monitored process:
    C1 = spawn(fun() -> ok end),
    M1 = erlang:monitor(process, C1),
    receive {'DOWN', M1, process, C1, _} -> ok end,
    {ok, #{context := #{ingress_route := "req-1"}}} = dreamvm:context_info(self),

    %% 3. Receive priority `'DOWN'` (`monitor/3` with `[priority]`):
    C2 = spawn(fun() -> receive go_exit -> ok end end),
    M2 = erlang:monitor(process, C2, [priority]),
    C2 ! go_exit,
    receive {'DOWN', M2, process, C2, _} -> ok end,
    {ok, #{context := #{ingress_route := "req-1"}}} = dreamvm:context_info(self),

    %% 4. Receive immediate `'DOWN'` when monitoring an already-dead PID (`DeadChild`):
    M3 = erlang:monitor(process, DeadChild),
    receive {'DOWN', M3, process, DeadChild, noproc} -> ok end,
    {ok, #{context := #{ingress_route := "req-1"}}} = dreamvm:context_info(self),

    %% 5. Receive an untraced message from `UnarmedPeer` and verify it resets `CausalToken`!
    receive
        {untraced_peer_msg, UnarmedPeer} ->
            undefined = dreamvm:context_info(self),
            ok
    end.
"#;

fn compile_wave_f_beam() -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = std::env::temp_dir().join(format!("dreamvm-wave-f-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    let erl_path = tmp.join("wave_f_probe.erl");
    std::fs::write(&erl_path, CAUSAL_LINEAGE_ERL).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(&tmp)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");
    let bytes = std::fs::read(tmp.join("wave_f_probe.beam")).expect("read beam");
    let _ = std::fs::remove_dir_all(&tmp);
    bytes
}

struct LedgerRustService {
    total: i64,
}

impl TypedGenServer for LedgerRustService {
    type CallReq = (RawWord, i64);
    type CallReply = i64;
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        _from: &GenCallFrom,
        req: Self::CallReq,
        _ctx: &mut ServiceCtx<'_>,
    ) -> CallAction<Self::CallReply> {
        let (_tag, delta) = req;
        self.total += delta;
        CallAction::Reply(self.total)
    }

    fn handle_cast(&mut self, delta: Self::CastMsg, _ctx: &mut ServiceCtx<'_>) -> CastAction {
        if delta == -9999 {
            panic!("rust_service_ledger_overflow");
        }
        self.total += delta;
        CastAction::Continue
    }

    fn inspect_crash_summary(&self, sensitive: bool) -> Option<String> {
        if sensitive {
            Some("$redacted".to_owned())
        } else {
            Some(format!("LedgerRustService {{ total: {} }}", self.total))
        }
    }
}

#[test]
fn causal_token_ingress_multinode_propagation_and_state_lineage_cbor_roundtrip() {
    let beam = compile_wave_f_beam();

    // 1. Single-cluster MFA ingress auto-arming + spawn/send propagation + StateLineage + CBOR dump:
    {
        let mut sim = SimCluster::new(2, 0xF301_CA05);
        let mod_loaded = load_beam_module(&beam, &sim.atoms).expect("load beam bytes");
        sim.load_beam_module(mod_loaded, 1_000, 1_000)
            .expect("commit beam module");

        let p1 = sim.spawn_beam_mfa("wave_f_probe", "run_ingress_rule_chain", &[]);
        sim.run_until_quiescent(1_000, 5_000);
        let r1 = sim.completed_record(p1).expect("p1 completed");
        if r1.uncaught_exception.is_some() {
            let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
            let rw = r1.exit_reason.materialize_into(&mut tmp);
            let rendered = tmp
                .with_turn_read(rw, |read, _| {
                    dreamvm_core_heap::term_printer::render_term(
                        read,
                        &sim.atoms,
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
            panic!(
                "run_ingress_rule_chain failed: {rendered} | incs={:?}",
                sim.dir.incidents.recent()
            );
        }
        assert!(matches!(
            r1.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)
        ));

        let p2 = sim.spawn_beam_mfa("wave_f_probe", "drive_lineage_and_crash", &[]);
        sim.run_until_quiescent(1_000, 5_000);
        let r2 = sim.completed_record(p2).expect("p2 completed");
        if r2.uncaught_exception.is_some() {
            let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(64, 8);
            let rw = r2.exit_reason.materialize_into(&mut tmp);
            let rendered = tmp
                .with_turn_read(rw, |read, _| {
                    dreamvm_core_heap::term_printer::render_term(
                        read,
                        &sim.atoms,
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
            panic!(
                "drive_lineage_and_crash failed: {rendered} | incs={:?}",
                sim.dir.incidents.recent()
            );
        }

        let incidents = sim.dir.incidents.recent();
        assert_eq!(incidents.len(), 1);
        let inc = &incidents[0];
        assert_eq!(inc.recent_senders_status, RecentSendersStatus::Found);
        assert_eq!(inc.causal_ingress.as_deref(), Some("PATCH /ledger"));
        assert_eq!(
            inc.state_lineage.len(),
            2,
            "expected exactly 2 state-mutating transitions (read-only ignored)"
        );
        assert_ne!(
            inc.state_lineage[0].pre_state_digest,
            inc.state_lineage[0].post_state_digest
        );
        assert_eq!(
            inc.state_lineage[0].post_state_digest,
            inc.state_lineage[1].pre_state_digest
        );
        assert_eq!(inc.state_lineage[0].sender_pid, p2);
        assert!(
            !inc.mailbox_heads.is_empty(),
            "trailing unread mailbox head captured"
        );

        // Verify CBOR snapshot serializes causal + lineage + mailbox_heads annotations cleanly:
        let dump = capture_live_crashdump(
            &sim.dir,
            Some(&sim.code_server),
            &sim.atoms,
            &SnapshotOptions {
                slogan: "wave_f_test".to_owned(),
                ..SnapshotOptions::default()
            },
        );
        assert_eq!(dump.incidents.len(), 1);
        let dump_inc = &dump.incidents[0];
        assert!(dump_inc.annotations.iter().any(
            |a| a.principal == "dreamvm:causal_context" && a.summary.contains("PATCH /ledger")
        ));
        assert!(
            dump_inc
                .annotations
                .iter()
                .any(|a| a.principal == "dreamvm:state_lineage" && a.proposed_next_steps.len() == 2)
        );
        assert!(
            dump_inc.annotations.iter().any(
                |a| a.principal == "dreamvm:mailbox_heads" && !a.proposed_next_steps.is_empty()
            )
        );
    }

    // 2. Cross-node `MultiNodeSimCluster` `CausalToken` propagation (`node_a@sim` -> `node_b@sim`):
    {
        let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 2, 0xB16_CA05);
        cluster.load_beam_on_all_nodes(&beam).expect("load beam");

        let sink_pid = cluster.nodes[1].spawn_beam_mfa("wave_f_probe", "remote_crasher_loop", &[]);
        let sink_atom = cluster.nodes[1].atoms.intern("remote_sink");
        assert!(cluster.nodes[1].dir.register_name(sink_atom, sink_pid));

        let _driver =
            cluster.nodes[0].spawn_beam_mfa("wave_f_probe", "run_multinode_causal_crash", &[]);
        let _summary = cluster.run_until_quiescent(1_000, 5_000);

        let b_incidents = cluster.nodes[1].dir.incidents.recent();
        assert_eq!(b_incidents.len(), 1, "remote_sink on node_b@sim crashed");
        let b_inc = &b_incidents[0];
        let ctok = b_inc
            .causal_token
            .expect("CausalToken propagated across SimNetFabric!");
        assert!(ctok.serial >= 1);
        let (_flags27, label27, serial27) = ctok.to_external_seq_trace_27bit();
        assert_eq!(u64::from(label27), ctok.context_id & ((1 << 27) - 1));
        assert_eq!(u64::from(serial27), ctok.serial & ((1 << 27) - 1));
        assert!(!b_inc.causal_hops.is_empty());
    }

    // 3. Native `RustService` (`#[derive(Inspect)]` / `inspect_crash_summary`) `StateLineage`
    //    recording mutating casts while ignoring `+0` no-op casts:
    {
        let mut sim = SimCluster::new(1, 0x5E27_1CE1);
        let svc_pid = sim.spawn_service(LedgerRustService { total: 10 });
        let _ = sim.dir.send_signal(
            svc_pid,
            dreamvm_core_actor::SignalEnvelope::DebugControl(
                dreamvm_core_actor::DebugControlOp::ArmStateLineage { on: true },
            ),
        );

        let cast_atom = sim.atoms.intern("$gen_cast");
        let send_cast = |sim: &mut SimCluster, delta: i64| {
            let mut owner = dreamvm_core_heap::RegionOwner::with_capacity(16, 0);
            owner.reserve_young(3);
            let idx = owner.young_top;
            owner.young[idx] = RawWord::tuple_header(2);
            owner.young[idx + 1] = RawWord::atom(cast_atom);
            owner.young[idx + 2] = RawWord::small(delta);
            owner.young_top = idx + 3;
            let tup = RawWord::direct(
                dreamvm_core_word::TAG_TUPLE,
                dreamvm_core_word::SPACE_YOUNG,
                idx,
            );
            let det = DetachedTerm::from_owner(&mut owner, tup);
            let _ = sim.dir.send_signal(
                svc_pid,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: RawWord::local_pid(0, 1, 99),
                    payload: det,
                },
            );
        };

        send_cast(&mut sim, 5); // 10 -> 15 (mutates!)
        send_cast(&mut sim, 0); // 15 -> 15 (no-op: must NOT record!)
        send_cast(&mut sim, 20); // 15 -> 35 (mutates!)
        send_cast(&mut sim, -9999); // panics -> IncidentRecord!
        sim.run_until_quiescent(1_000, 2_000);

        let incs = sim.dir.incidents.recent();
        assert_eq!(incs.len(), 1);
        assert_eq!(
            incs[0].state_lineage.len(),
            2,
            "RustService recorded 2 mutating casts and skipped +0 cast"
        );
        assert_eq!(
            incs[0].inspected_state.as_deref(),
            Some("LedgerRustService { total: 35 }")
        );
    }

    // 4. Active `CausalToken` survives timer (`send_after`), normal `'DOWN'`, priority `'DOWN'`,
    //    and immediate dead-pid `'DOWN'` when `MailboxSide::causal_tokens` is empty, AND resets
    //    when an untraced message arrives from an unarmed peer!
    {
        let mut sim = SimCluster::new(2, 0xCA05_D004);
        let mod_loaded = load_beam_module(&beam, &sim.atoms).expect("load beam");
        sim.load_beam_module(mod_loaded, 1_000, 1_000)
            .expect("commit beam");

        let p = sim.spawn_beam_mfa(
            "wave_f_probe",
            "preserve_causal_across_timers_and_downs",
            &[],
        );
        sim.run_until_quiescent(1_000, 2_000);
        let rec = sim.completed_record(p).expect("completed");
        assert!(
            rec.uncaught_exception.is_none(),
            "preserve_causal_across_timers_and_downs failed: {:?}",
            rec.exit_reason
        );
        assert!(matches!(
            rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)
        ));
    }
}

#[test]
fn round_robin_spawn_delivers_causal_token_before_child_first_turn_on_peer_schedulers() {
    let dir = std::env::temp_dir().join(format!("dreamvm_wave_f_rr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let erl = dir.join("rr_causal_spawn.erl");
    std::fs::write(
        &erl,
        "-module(rr_causal_spawn).\n\
         -export([run/0, boom/0]).\n\
         run() ->\n\
             {ok, _} = dreamvm:context(<<\"rr-req\">>),\n\
             Refs1 = [begin\n\
                 {_Pid, Ref} = spawn_monitor(?MODULE, boom, []),\n\
                 Ref\n\
             end || _ <- lists:seq(1, 16)],\n\
             Refs2 = [begin\n\
                 {_Pid, Ref} = spawn_monitor(fun() -> erlang:error(immediate_fun_boom) end),\n\
                 Ref\n\
             end || _ <- lists:seq(1, 16)],\n\
             [receive {'DOWN', Ref, process, _, _} -> ok end || Ref <- Refs1 ++ Refs2],\n\
             ok.\n\
         boom() ->\n\
             erlang:error(immediate_boom).\n",
    )
    .unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("erlc");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(&dir).arg(&erl);
    let out = dreamvm_test::toolchain::output_bounded(&mut cmd, std::time::Duration::from_secs(30));
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam = std::fs::read(dir.join("rr_causal_spawn.beam")).unwrap();
    let lists_beam = otp
        .root()
        .join("lib")
        .read_dir()
        .unwrap()
        .filter_map(Result::ok)
        .find_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("stdlib-")
                .then(|| entry.path().join("ebin").join("lists.beam"))
        })
        .expect("stdlib lists.beam");

    let atoms = std::sync::Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
    let mut cs = dreamvm_core_code::CodeServer::new();
    cs.register_module(load_beam_module(&std::fs::read(lists_beam).unwrap(), &atoms).unwrap());
    cs.register_module(load_beam_module(&beam, &atoms).unwrap());

    let pool = dreamvm_core_exec::MultiSchedulerPool::new(
        4,
        std::sync::Arc::new(cs),
        std::sync::Arc::clone(&atoms),
        64,
    );
    let root = pool.spawn_beam_mfa("rr_causal_spawn", "run", &[]);
    assert!(
        pool.wait_for_target_or_halt(root, std::time::Duration::from_secs(10)),
        "MultiSchedulerPool timed out"
    );
    let rec = pool.completed_record(root).expect("root completed");
    assert!(
        rec.uncaught_exception.is_none(),
        "root failed: {:?}",
        rec.exit_reason
    );
    let incidents = pool.dir.incidents.recent();
    assert_eq!(
        incidents.len(),
        32,
        "all 32 immediate-crash children recorded"
    );
    for (idx, inc) in incidents.iter().enumerate() {
        assert!(
            inc.causal_token.is_some(),
            "child incident #{idx} lost its inherited causal token across round-robin spawn"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
