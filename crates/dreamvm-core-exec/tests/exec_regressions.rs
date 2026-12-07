//! Regression probes through the real BEAM loader and interpreter.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dreamvm_core_actor::{
    ActorStatus, DebugControlOp, DetachedTerm, ExecutionHome, SignalEnvelope,
};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::runtime::{SchedulerRuntime, SimDriver};
use dreamvm_core_exec::snapshot_cbor::{SnapshotOptions, capture_live_crashdump};
use dreamvm_core_exec::{DREAMVM_USER_IO_BEAM, SimCluster};
use dreamvm_core_word::{ATOM_TRUE, RawWord};
use dreamvm_test_toolchain::output_bounded;
use erly_crashdump::cbor::{NodeInfo, PeerInfo};

const MODULE: &str = "exec_regression_probe";
const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn scratch() -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("dreamvm_exec_regressions_{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn compile(dir: &Path, files: &[&str], export_all: bool) {
    let mut command = Command::new("mise");
    command
        .current_dir(CRATE_DIR)
        .args(["exec", "--", "erlc", "+deterministic"]);
    if export_all {
        command.arg("+export_all");
    }
    let output = output_bounded(
        command
            .arg("-o")
            .arg(dir)
            .args(files)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(3),
    );
    assert!(output.status.success(), "{output:?}");
}

fn otp(dir: &Path, eval: &str) -> std::process::Output {
    output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "exec",
                "--",
                "bash",
                "-c",
                "cd \"$1\" && exec erl +S 2 -noshell -pa . -eval \"$2\"",
                "erl",
            ])
            .arg(dir)
            .arg(eval),
        Duration::from_secs(4),
    )
}

fn probe() -> &'static [u8] {
    static PROBE: OnceLock<Vec<u8>> = OnceLock::new();
    PROBE.get_or_init(|| {
        let dir = scratch();
        compile(&dir, &["tests/exec_regression_probe.erl"], false);
        std::fs::read(dir.join("exec_regression_probe.beam")).unwrap()
    })
}

fn sim() -> SimCluster {
    let mut sim = SimCluster::new(1, 42);
    let module = load_beam_module(probe(), &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    sim
}

fn assert_true(sim: &SimCluster, pid: RawWord) {
    let result = sim.completed_record(pid).expect("actor must complete");
    assert!(
        matches!(result.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "unexpected result: {result:?}"
    );
}

fn resume_with_full_nursery(sim: &mut SimCluster, pid: RawWord) {
    sim.run_until_quiescent(1_000, 100);
    let (_, _, slot) = pid.as_pid().unwrap();
    let actor = sim.shards[0]
        .slots
        .get_mut(slot as usize)
        .unwrap()
        .as_mut()
        .unwrap();
    assert_eq!(actor.hot.status, ActorStatus::WaitingRecv);
    let heap = &mut actor.exec.heap;
    heap.young[heap.young_top..].fill(RawWord::NIL);
    heap.young_top = heap.young_alloc_limit();
    let go = RawWord::atom(sim.atoms.intern("go"));
    assert!(sim.send_external(pid, DetachedTerm::immediate(go)));
    sim.run_until_quiescent(1_000, 100);
}

#[test]
fn debugger_errors_name_the_called_mfa() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "debug_frames", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn context_ids_round_trip_through_context_info() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "context_round_trip", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn invalid_arming_options_are_rejected() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "arm_context_options", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn incident_info_selects_latest_and_by_id() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "incident_lookup", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn emulator_reports_fall_back_from_an_exited_system_logger() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "system_logger_fallback", &[]);
    sim.run_until_quiescent(1_000, 2_000);
    assert_true(&sim, pid);
}

#[test]
fn receive_trace_budget_counts_staged_events() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "receive_trace_budget", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn shared_tracer_budget_counts_the_events_one_receive_builds() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "shared_tracer_budget", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn a_host_watched_crash_leaves_an_exited_system_logger_set() {
    let mut sim = sim();
    let setup = sim.spawn_beam_mfa(MODULE, "retire_system_logger", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, setup);
    // The host observes this crash itself, so no emulator report is sent.
    let watched = sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert!(
        sim.completed_record(watched)
            .is_some_and(|r| r.uncaught_exception.is_some())
    );
    let check = sim.spawn_beam_mfa(MODULE, "system_logger_retired", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, check);
}

#[test]
fn debugger_text_limit_matches_for_binary_and_charlist() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "debug_labels", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn fun_info_keeps_a_heap_owned_capture_live() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(
        MODULE,
        "fun_capture",
        &[DetachedTerm::immediate(RawWord::small(51))],
    );
    resume_with_full_nursery(&mut sim, pid);
    assert_true(&sim, pid);
}

#[test]
fn refused_system_task_replies_with_the_original_heap_owned_id() {
    let mut sim = sim();
    let dead = sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    let pid = sim.spawn_beam_mfa(
        MODULE,
        "task_id_on_refusal",
        &[DetachedTerm::immediate(dead)],
    );
    resume_with_full_nursery(&mut sim, pid);
    assert_true(&sim, pid);
}

#[test]
fn fun_and_system_task_results_match_otp() {
    probe();
    let result = otp(
        &scratch(),
        r#"
        self() ! go,
        true = exec_regression_probe:fun_capture(51),
        {Dead, Ref} = spawn_monitor(fun() -> ok end),
        receive {'DOWN', Ref, process, Dead, normal} -> ok end,
        self() ! go,
        true = exec_regression_probe:task_id_on_refusal(Dead),
        io:format("OTP fun capture and system task reply match~n"), halt().
    "#,
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"OTP fun capture and system task reply match\n"
    );
}

#[test]
fn alias_replies_end_their_monitor_like_otp() {
    let mut sim = sim();
    for function in ["self_alias_reply", "alias_reply_demonitors"] {
        let pid = sim.spawn_beam_mfa(MODULE, function, &[]);
        sim.run_until_quiescent(1_000, 200);
        assert_true(&sim, pid);
    }
    let result = otp(
        &scratch(),
        "true = exec_regression_probe:self_alias_reply(),
         true = exec_regression_probe:alias_reply_demonitors(),
         halt().",
    );
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn single_steps_run_on_the_virtual_clock_and_fire_bif_timers() {
    let mut sim = sim();
    let timer = sim.spawn_beam_mfa(MODULE, "start_timer", &[]);
    let clock = sim.spawn_async_future(|_| async {
        RawWord::atom(if dreamvm_core_heap::clock::is_virtual_clock_active() {
            ATOM_TRUE
        } else {
            dreamvm_core_word::ATOM_FALSE
        })
    });
    for _ in 0..100 {
        if !sim.step_one_cluster_turn(1_000) {
            break;
        }
    }
    assert_true(&sim, clock);
    assert_true(&sim, timer);
}

#[test]
fn check_process_code_interns_no_module_name() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "wait", &[]);
    sim.run_until_quiescent(1_000, 100);
    let name = "check_process_code_names_no_atom";
    assert!(!sim.check_process_code(pid, name, dreamvm_core_code::CodeGen::Old));
    assert_eq!(sim.atoms.lookup(name), None);
}

#[test]
fn a_busy_port_wait_is_not_a_receive_wait() {
    struct BusyPort;

    impl dreamvm_core_actor::CoreSubsystemHooks for BusyPort {
        fn port_command(
            &self,
            _port: RawWord,
            _caller: RawWord,
            _data: Option<&[u8]>,
            _flags: u32,
            _traces: &mut dyn dreamvm_core_actor::port_trace::PortTraceSink,
        ) -> Result<dreamvm_core_actor::io_port_driver::PortCmdResult, u32> {
            Ok(dreamvm_core_actor::io_port_driver::PortCmdResult::BusySuspend)
        }
    }

    let mut sim = sim();
    sim.dir.set_subsystems(Some(Arc::new(BusyPort)));
    let port =
        DetachedTerm::immediate(dreamvm_core_word::erly_bridge::local_port_to_raw_word(1, 1));
    let pid = sim.spawn_beam_mfa(MODULE, "command_port", &[port]);
    sim.run_until_quiescent(1_000, 100);
    let slot = sim.dir.slot_for_pid(pid).expect("the process waits");
    let waits = slot.wait_profile_snapshot(u64::MAX);
    assert!(waits.trap_offload_wait_ns > 0, "{waits:?}");
    assert_eq!(waits.receive_wait_ns, 0);
    sim.dir.set_subsystems(None);
}

#[test]
fn headless_io_startup_and_requests() {
    let dir = scratch();
    compile(
        &dir,
        &["sources/dreamvm_user_io.erl", "tests/headless_io_tests.erl"],
        true,
    );
    let result = otp(
        &dir,
        r#"
        lists:foreach(fun(F) ->
            ok = apply(headless_io_tests, F, []), io:format("~p ok~n", [F])
        end, [registration, preloaded, eof, split_utf8, batch, encoding,
              setopts_validation]), halt().
    "#,
    );
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn exiting_application_controller_clears_the_marker() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "application_controller_exit", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
    assert!(!sim.code_server.has_real_application_controller());
}

#[test]
fn dead_local_send_keeps_the_causal_serial() {
    let mut sim = sim();
    let dead = sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    let pid = sim.spawn_beam_mfa(
        MODULE,
        "dead_send_context",
        &[DetachedTerm::immediate(dead)],
    );
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn lineage_does_not_treat_payload_pids_as_senders() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "unknown_lineage_sender", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn process_info_fallback_uses_only_published_target_data() {
    let mut sim = SimCluster::new(2, 42);
    let module = load_beam_module(probe(), &sim.atoms).unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    let target = sim.spawn_beam_mfa(MODULE, "wait", &[]);
    let caller = sim.spawn_beam_mfa(
        MODULE,
        "inspect_foreign_telemetry",
        &[DetachedTerm::immediate(target)],
    );
    sim.run_until_quiescent(1_000, 100);
    let (target_shard, _, _) = target.as_pid().unwrap();
    let (caller_shard, _, caller_slot) = caller.as_pid().unwrap();
    assert_ne!(target_shard, caller_shard);
    let actor = sim.shards[caller_shard as usize]
        .slots
        .get_mut(caller_slot as usize)
        .unwrap()
        .as_mut()
        .unwrap();
    assert_eq!(actor.hot.status, ActorStatus::WaitingRecv);
    // A home that cannot answer returns this empty telemetry fallback marker.
    actor
        .exec
        .cold_suspended
        .as_mut()
        .unwrap()
        .process_info_reply = Some(DetachedTerm::immediate(RawWord::NIL));
    assert!(sim.dir.send_signal(
        target,
        SignalEnvelope::DebugControl(DebugControlOp::ArmStateLineage { on: false })
    ));
    assert_eq!(
        sim.dir.slot_for_pid(target).unwrap().pending_signal_len(),
        1
    );
    assert!(sim.send_external(
        caller,
        DetachedTerm::immediate(RawWord::atom(sim.atoms.intern("go")))
    ));
    assert!(sim.shards[caller_shard as usize].step_one_turn(1_000));
    assert_true(&sim, caller);
}

#[test]
fn cooperative_cross_module_turn_retains_the_entered_image() {
    let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
    let target = runtime
        .code_server
        .register_module(load_beam_module(DREAMVM_USER_IO_BEAM, &runtime.atoms).unwrap());
    let entry = runtime
        .code_server
        .register_module(load_beam_module(probe(), &runtime.atoms).unwrap());
    let pid = runtime.spawn_beam(entry, RawWord::NIL, 32, 64);
    let id = runtime.atoms.intern(MODULE);
    let fun = runtime.atoms.intern("module_switch");
    let (module_id, pc) = runtime.code_server.resolve_export(id, fun, 0).unwrap();
    let actor = runtime.actors.get_mut(pid).unwrap();
    actor.hot.pc = pc;
    let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
        unreachable!()
    };
    beam.active_mod_id = module_id;
    runtime.run_until_quiescent(100, 1);
    let actor = runtime.actors.get(pid).unwrap();
    assert_eq!(actor.hot.status, ActorStatus::WaitingRecv);
    let ExecutionHome::Beam(beam) = &actor.exec.home else {
        unreachable!()
    };
    assert!(Arc::ptr_eq(&beam.module, &target));
}

#[test]
fn refused_loading_batch_preserves_the_prepared_image() {
    let mut sim = sim();
    let mut heap = dreamvm_core_heap::RegionOwner::with_capacity(16, 0);
    let (bytes, overflow) = heap
        .with_heap_mut(|heap| {
            dreamvm_core_heap::binary::alloc_binary_raw(heap, DREAMVM_USER_IO_BEAM)
        })
        .unwrap();
    assert!(overflow.is_none());
    let image = DetachedTerm::from_owner(&mut heap, bytes);
    let pid = sim.spawn_beam_mfa(MODULE, "load_after_refusal", &[image]);
    assert!(sim.shards[0].step_one_turn(1_000));
    let load = sim.code_server.pop_staged_binary_load().unwrap_or_else(|| {
        panic!(
            "retry must queue an image, outcome {:?}",
            sim.completed_record(pid)
        )
    });
    let dreamvm_core_code::StagedBinaryLoad::Prepared { code, .. } = load else {
        panic!("`finish_loading/1` queues its prepared code");
    };
    assert!(code.len() == 1 && !code[0].is_loaded());
}

/// An incident freezes an abnormal exit. `normal`, `shutdown`, and
/// `{shutdown, _}` are the reasons OTP treats as normal
/// (`proc_lib:crash_report/4`); a result-carrying exit such as `{ok, _}` is
/// abnormal, as a linked process would see.
#[test]
fn incidents_skip_normal_shutdown_and_shutdown_tuple_exits() {
    let mut sim = sim();
    let pid = sim.spawn_beam_mfa(MODULE, "exits", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
    let reasons: Vec<String> = sim
        .dir
        .incidents
        .recent()
        .into_iter()
        .map(|i| i.exit_reason)
        .collect();
    assert_eq!(reasons, ["{ok,result}", "boom"]);
}

#[test]
fn incident_exports_the_observed_budget_and_rejects_other_faults() {
    use dreamvm_core_exec::incident_export::reconstruct_sim_scenario_from_incident as export;

    let mut sim = sim();
    sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    let mut dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions {
            slogan: "unrelated partition".into(),
            ..SnapshotOptions::default()
        },
    );
    let incident = dump.incidents.last().unwrap().clone();
    let mut other = incident.clone();
    other.incident_id += 1;
    other.exit_reason = "enospc".into();
    dump.incidents.push(other);
    dump.node = Some(NodeInfo {
        name: "node_a@sim".into(),
        creation: None,
        peers: vec![peer(0)],
    });
    let beam = [probe().to_vec()];
    let scenario = export(
        &dump,
        Some(incident.incident_id),
        &beam,
        Some((MODULE, "fault")),
        false,
    )
    .unwrap();
    assert_eq!(scenario.max_turns, 2_000);
    assert!(scenario.faults.is_empty());
    assert!(
        export(
            &dump,
            Some(incident.incident_id),
            &beam,
            Some((MODULE, "other_fault")),
            true
        )
        .is_err()
    );
    let err = export(
        &dump,
        Some(incident.incident_id),
        &[],
        Some((MODULE, "fault")),
        false,
    )
    .unwrap_err();
    assert!(
        err.contains("exec_regression_probe:fault/0 is missing"),
        "{err}"
    );
}

#[test]
fn incident_fingerprint_survives_a_pid_change_in_the_reason() {
    use dreamvm_core_exec::incident_export::reconstruct_sim_scenario_from_incident as export;

    let mut sim = sim();
    sim.spawn_beam_mfa(MODULE, "wait", &[]);
    sim.spawn_beam_mfa(MODULE, "fault_with_pid", &[]);
    sim.run_until_quiescent(1_000, 100);
    let mut dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions::default(),
    );
    let incident = dump.incidents.last().unwrap();
    assert_ne!(incident.fingerprint, 0);
    let beam = [probe().to_vec()];
    let entry = Some((MODULE, "fault_with_pid"));
    let artifact = export(&dump, None, &beam, entry, true).unwrap();
    assert_ne!(
        artifact.failure_reason,
        format!("incident:{}", incident.exit_reason)
    );

    // A dump without a fingerprint still needs a matching reason.
    dump.incidents.last_mut().unwrap().fingerprint = 0;
    assert!(export(&dump, None, &beam, entry, false).is_err());
}

#[test]
fn incident_rejects_unsupported_node_count_and_missing_entry_arguments() {
    use dreamvm_core_exec::incident_export::reconstruct_sim_scenario_from_incident as export;
    let mut sim = sim();
    sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    let mut dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions::default(),
    );
    let inc = dump.incidents.last_mut().unwrap();
    inc.stitched_stack = vec![format!("{MODULE}:fault/1")];
    dump.processes.clear();
    let err = export(&dump, None, &[probe().to_vec()], None, false).unwrap_err();
    assert!(err.contains("requires arguments"), "{err}");
    dump.node = Some(NodeInfo {
        name: "node_a@sim".into(),
        creation: None,
        peers: (0..dreamvm_core_exec::sim_cluster_multi::MAX_SIM_NODES)
            .map(peer)
            .collect(),
    });
    let err = export(
        &dump,
        None,
        &[probe().to_vec()],
        Some((MODULE, "fault")),
        false,
    )
    .unwrap_err();
    assert!(err.contains("node count"), "{err}");
}

fn peer(index: usize) -> PeerInfo {
    PeerInfo {
        name: format!("peer{index}@sim"),
        visibility: "visible".into(),
        creation: None,
    }
}

#[test]
fn forced_port_command_on_live_pid_returns_badarg_not_notsup() {
    struct NoForceHooks;
    impl dreamvm_core_actor::CoreSubsystemHooks for NoForceHooks {}

    let mut sim = sim();
    sim.dir.set_subsystems(Some(Arc::new(NoForceHooks)));
    let pid = sim.spawn_beam_mfa(MODULE, "port_command_force_live_pid", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn embedded_dreamvm_user_io_beam_honors_device_setopts_and_encoding() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    const DRIVER_SRC: &str = r#"-module(embedded_user_io_probe).
-export([run/0, id/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

req(Dev, Req) ->
    Tag = make_ref(),
    Dev ! {io_request, self(), Tag, Req},
    receive
        {io_reply, Tag, Reply} -> Reply;
        {'DOWN', _, process, Dev, Reason} -> error({device_died, Req, Reason})
    after 2000 ->
        error({timeout, Req})
    end.

run() ->
    {Out, OutMon} = spawn_monitor(dreamvm_user_io, loop, [[{encoding, latin1}], dreamvm_host_stdout]),
    {Err, ErrMon} = spawn_monitor(dreamvm_user_io, loop, [[{encoding, latin1}], dreamvm_host_stderr]),
    try
        ok = req(Out, {put_chars, latin1, <<233>>}),
        ok = req(Out, {put_chars, latin1, ?MODULE, id, [<<233>>]}),
        ok = req(Out, {put_chars, unicode, [8364]}),
        ok = req(Out, {put_chars, unicode, [<<195>>, <<169>>]}),
        ok = req(Out, {setopts, [{binary, false}, {binary, true}]}),
        false = proplists:get_value(binary, req(Out, getopts)),
        ok = req(Out, {setopts, [unicode, {list, false}, echo, {log, all}]}),
        OutOpts = req(Out, getopts),
        unicode = proplists:get_value(encoding, OutOpts),
        true = proplists:get_value(binary, OutOpts),
        true = proplists:get_value(echo, OutOpts),
        all = proplists:get_value(log, OutOpts),
        {error, enotsup} = req(Out, {setopts, [{echo, maybe_val}]}),
        {error, enotsup} = req(Out, {setopts, [{onlcr, true}]}),
        {error, hd} = req(Out, {put_chars, unicode, erlang, hd, [[]]}),
        ok = req(Out, {put_chars, latin1, <<233>>}),
        ok = req(Out, {put_chars, latin1, ?MODULE, id, [<<233>>]}),

        ok = req(Err, {setopts, [{onlcr, true}, latin1]}),
        ok = req(Err, {put_chars, unicode, [16#010A, $\n, 16#20AC]}),
        ok = req(Err, {setopts, [{onlcr, true}, unicode, {log, output}]}),
        {error, enotsup} = req(Err, {setopts, [binary]}),
        {error, {request, {setopts, bad_nonlist}}} = req(Err, {setopts, bad_nonlist}),
        {error, put_chars} = req(Err, {put_chars, unicode, erlang, hd, [[]]}),
        ok = req(Err, {put_chars, unicode, <<"a\nb">>}),
        ok = req(Err, {put_chars, latin1, <<"c\nd">>}),
        ok = req(Err, {put_chars, latin1, <<233>>}),
        {error, put_chars} = req(Err, {put_chars, latin1, [256]}),
        true
    after
        demonitor(OutMon, [flush]),
        demonitor(ErrMon, [flush]),
        exit(Out, kill),
        exit(Err, kill)
    end.
"#;

    let dir = scratch();
    let driver_erl = dir.join("embedded_user_io_probe.erl");
    std::fs::write(&driver_erl, DRIVER_SRC).unwrap();
    let driver_str = driver_erl.to_string_lossy().into_owned();
    compile(&dir, &[&driver_str], false);
    let driver_beam = std::fs::read(dir.join("embedded_user_io_probe.beam")).unwrap();

    let stdlib_out = otp(
        &dir,
        r#"io:format("~s", [code:lib_dir(stdlib, ebin)]), halt()."#,
    );
    assert!(stdlib_out.status.success(), "{stdlib_out:?}");
    let stdlib_ebin = PathBuf::from(String::from_utf8_lossy(&stdlib_out.stdout).trim());

    let mut sim = SimCluster::new(1, 42);
    type HostWrites = Vec<(bool, Vec<u8>)>;
    let writes = Arc::new(std::sync::Mutex::new(HostWrites::new()));
    let writes_sink = Arc::clone(&writes);
    sim.code_server
        .set_host_writer(Arc::new(move |is_err, bytes| {
            writes_sink.lock().unwrap().push((is_err, bytes.to_vec()));
            Ok(())
        }));

    for mod_name in ["lists", "proplists"] {
        let beam_bytes = std::fs::read(stdlib_ebin.join(format!("{mod_name}.beam"))).unwrap();
        let m = load_beam_module(&beam_bytes, &sim.atoms).unwrap();
        sim.load_beam_module(m, 4_000, 400_000).unwrap();
    }
    let user_io = load_beam_module(DREAMVM_USER_IO_BEAM, &sim.atoms).unwrap();
    sim.load_beam_module(user_io, 4_000, 400_000).unwrap();
    let driver = load_beam_module(&driver_beam, &sim.atoms).unwrap();
    sim.load_beam_module(driver, 4_000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("embedded_user_io_probe", "run", &[]);
    sim.run_until_quiescent(4_000, 400_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    if rec.uncaught_exception.is_some() {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(256, 16);
        let rw = rec.exit_reason.materialize_into(&mut tmp);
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
        panic!("embedded_user_io_probe failed: {rendered}");
    }
    assert_true(&sim, pid);

    let otp_stderr_latin1 = otp(
        &dir,
        r#"io:setopts(standard_error, [latin1, {onlcr, true}]), io:put_chars(standard_error, [16#010A, $\n, 16#20AC]), halt()."#,
    );
    assert!(otp_stderr_latin1.status.success(), "{otp_stderr_latin1:?}");
    assert_eq!(
        otp_stderr_latin1.stderr, b"\\x{10A}\r\n\\x{20AC}",
        "pinned OTP 29.1.2 standard_error latin1+onlcr reference bytes"
    );

    let captured = writes.lock().unwrap().clone();
    assert_eq!(
        captured,
        vec![
            (false, vec![233]),
            (false, vec![233]),
            (false, b"\\x{20AC}".to_vec()),
            (false, vec![233]),
            (false, vec![0xC3, 0xA9]),
            (false, vec![0xC3, 0xA9]),
            (true, otp_stderr_latin1.stderr),
            (true, b"a\r\nb".to_vec()),
            (true, b"c\nd".to_vec()),
            (true, vec![0xC3, 0xA9]),
        ]
    );
}

#[test]
fn embedded_dreamvm_user_io_propagates_host_write_errors() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    const DRIVER_SRC: &str = r#"-module(embedded_user_io_err_probe).
-export([run/0, id/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

req(Dev, Req) ->
    Tag = make_ref(),
    Dev ! {io_request, self(), Tag, Req},
    receive
        {io_reply, Tag, Reply} -> Reply;
        {'DOWN', _, process, Dev, Reason} -> error({device_died, Req, Reason})
    after 2000 ->
        error({timeout, Req})
    end.

assert_put_chars_epipe(Dev) ->
    try io:put_chars(Dev, <<"hi">>) of
        Other -> error({unexpected_put_chars_ok, Other})
    catch
        error:badarg:Stack ->
            [{io, put_chars, [Dev, <<"hi">>], Info} | _] = Stack,
            #{cause := {device, epipe}} = proplists:get_value(error_info, Info),
            ok
    end.

run() ->
    {Out, OutMon} = spawn_monitor(dreamvm_user_io, loop, [[{encoding, unicode}], dreamvm_host_stdout]),
    {Err, ErrMon} = spawn_monitor(dreamvm_user_io, loop, [[{encoding, unicode}], dreamvm_host_stderr]),
    try
        {error, epipe} = dreamvm_user_io:host_write(dreamvm_host_stdout, <<"hi">>),
        {error, epipe} = dreamvm_user_io:host_write(dreamvm_host_stderr, <<"hi">>),
        {error, epipe} = req(Out, {put_chars, unicode, <<"hi">>}),
        {error, epipe} = req(Out, {put_chars, unicode, ?MODULE, id, [<<"hi">>]}),
        {error, epipe} = req(Err, {put_chars, unicode, <<"hi">>}),
        {error, epipe} = req(Err, {put_chars, latin1, <<"hi">>}),
        {error, epipe} = io:request(Out, {put_chars, unicode, <<"hi">>}),
        {error, epipe} = io:request(Err, {put_chars, unicode, <<"hi">>}),
        ok = assert_put_chars_epipe(Out),
        ok = assert_put_chars_epipe(Err),
        true = is_process_alive(Out),
        true = is_process_alive(Err),
        true
    after
        demonitor(OutMon, [flush]),
        demonitor(ErrMon, [flush]),
        exit(Out, kill),
        exit(Err, kill)
    end.
"#;

    let dir = scratch();
    let driver_erl = dir.join("embedded_user_io_err_probe.erl");
    std::fs::write(&driver_erl, DRIVER_SRC).unwrap();
    let driver_str = driver_erl.to_string_lossy().into_owned();
    compile(&dir, &[&driver_str], false);
    let driver_beam = std::fs::read(dir.join("embedded_user_io_err_probe.beam")).unwrap();

    let stdlib_out = otp(
        &dir,
        r#"io:format("~s", [code:lib_dir(stdlib, ebin)]), halt()."#,
    );
    assert!(stdlib_out.status.success(), "{stdlib_out:?}");
    let stdlib_ebin = PathBuf::from(String::from_utf8_lossy(&stdlib_out.stdout).trim());

    let mut sim = SimCluster::new(1, 43);
    sim.code_server
        .set_host_writer(Arc::new(move |_is_err, _bytes| {
            #[cfg(unix)]
            {
                Err(std::io::Error::from_raw_os_error(
                    rustix::io::Errno::PIPE.raw_os_error(),
                ))
            }
            #[cfg(not(unix))]
            {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "broken pipe",
                ))
            }
        }));

    for mod_name in ["lists", "proplists", "io"] {
        let beam_bytes = std::fs::read(stdlib_ebin.join(format!("{mod_name}.beam"))).unwrap();
        let m = load_beam_module(&beam_bytes, &sim.atoms).unwrap();
        sim.load_beam_module(m, 4_000, 400_000).unwrap();
    }
    let user_io = load_beam_module(DREAMVM_USER_IO_BEAM, &sim.atoms).unwrap();
    sim.load_beam_module(user_io, 4_000, 400_000).unwrap();
    let driver = load_beam_module(&driver_beam, &sim.atoms).unwrap();
    sim.load_beam_module(driver, 4_000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("embedded_user_io_err_probe", "run", &[]);
    sim.run_until_quiescent(4_000, 400_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    if rec.uncaught_exception.is_some() {
        let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(256, 16);
        let rw = rec.exit_reason.materialize_into(&mut tmp);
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
        panic!("embedded_user_io_err_probe failed: {rendered}");
    }
    assert_true(&sim, pid);
}

/// An exit hook finds the exiting process's completion record: the record is
/// published before the process's exit is reported to anyone.
#[test]
fn exit_hooks_see_the_completion_record_of_the_exiting_process() {
    use std::sync::Mutex;

    use dreamvm_core_code::CodeServer;
    use dreamvm_core_exec::MultiSchedulerPool;
    use dreamvm_core_word::AtomTable;

    #[derive(Default)]
    struct RecordProbe {
        pool: OnceLock<Arc<MultiSchedulerPool>>,
        seen: Mutex<Vec<(RawWord, bool)>>,
    }
    impl dreamvm_core_actor::CoreSubsystemHooks for RecordProbe {
        fn on_actor_exit(
            &self,
            dead_pid: RawWord,
            _reason_atom: u32,
            _reason: &DetachedTerm,
            _seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
        ) {
            if let Some(pool) = self.pool.get() {
                let found = pool.has_completed_record(dead_pid);
                self.seen.lock().unwrap().push((dead_pid, found));
            }
        }
    }

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(probe(), &atoms).unwrap());
    let pool = Arc::new(MultiSchedulerPool::new(1, Arc::new(cs), atoms, 4_000));
    let probe_hooks = Arc::new(RecordProbe::default());
    let _ = probe_hooks.pool.set(Arc::clone(&pool));
    pool.dir.set_subsystems(Some(Arc::clone(&probe_hooks) as _));

    let pid = pool.spawn_beam_mfa(MODULE, "fault", &[]);
    assert!(pool.wait_for_target_or_halt(pid, Duration::from_secs(5)));
    pool.dir.set_subsystems(None);
    let seen = probe_hooks.seen.lock().unwrap().clone();
    assert!(
        seen.contains(&(pid, true)),
        "the exit hook ran without the record: {seen:?}"
    );
}

#[test]
fn snapshot_pid_strings_use_the_numbers_pid_to_list_shows() {
    use dreamvm_core_exec::snapshot_cbor::format_pid_for_dump;
    let pid = RawWord::local_pid(3, 5, 7);
    let (number, serial) = pid.local_pid_numbers().unwrap();
    assert_eq!((number, serial), (7, (3 << 14) | 5));
    assert_eq!(format_pid_for_dump(pid), "<0.7.49157>");
}

#[test]
fn summary_wait_profile_selection_reports_no_process_cap_marker() {
    let mut sim = sim();
    for _ in 0..70 {
        sim.spawn_beam_mfa(MODULE, "wait", &[]);
    }
    sim.run_until_quiescent(1_000, 100);
    let dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions {
            tier: erly_crashdump::cbor::SnapshotTier::Summary,
            sections: vec!["wait_profiles".into()],
            ..SnapshotOptions::default()
        },
    );
    assert!(dump.wait_profiles.is_empty());
    assert!(dump.truncations.is_empty(), "{:?}", dump.truncations);
}

#[test]
fn snapshot_flight_trimming_is_counted_in_the_truncation_marker() {
    let mut sim = sim();
    sim.spawn_beam_mfa(MODULE, "fault", &[]);
    sim.run_until_quiescent(1_000, 100);
    let dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions {
            max_flight_events: 1,
            ..SnapshotOptions::default()
        },
    );
    assert_eq!(dump.flight_ring.len(), 1);
    assert!(
        dump.truncations
            .iter()
            .any(|t| t.reason == "max_flight_events"),
        "{:?}",
        dump.truncations
    );
}

/// A crash whose sender history ran out keeps the verdict in an annotation, leaves the
/// sender list for pids, and exposes its dropped shadow frames through `shadow_stacks`
/// whether or not incidents are selected.
#[test]
fn snapshot_incident_with_exhausted_senders_and_dropped_shadow_frames() {
    use dreamvm_core_actor::{ActorWaitProfile, FlightRing, ShadowFrameSnapshot};

    let sim = sim();
    let pid = RawWord::pid(5, 0);
    let snapshot = FlightRing::extract_incident_with_window(Vec::new(), pid, true, 9, 4);
    sim.dir.incidents.record_incident_ext(
        1,
        pid,
        0,
        "boom".into(),
        0,
        snapshot,
        ActorWaitProfile::default(),
        None,
        None,
        Vec::new(),
        vec![ShadowFrameSnapshot {
            mfa: "m:f/1".into(),
            file: None,
            line: 0,
            repeats: 1,
        }],
        3,
    );
    let capture = |sections: &[&str]| {
        capture_live_crashdump(
            &sim.dir,
            Some(&sim.code_server),
            &sim.atoms,
            &SnapshotOptions {
                sections: sections.iter().map(|s| (*s).to_owned()).collect(),
                ..SnapshotOptions::default()
            },
        )
    };

    let full = capture(&["incidents"]);
    let incident = &full.incidents[0];
    assert!(incident.recent_senders.is_empty());
    assert!(
        incident
            .annotations
            .iter()
            .any(|a| a.principal == "dreamvm:senders_verdict"),
        "{:?}",
        incident.annotations
    );
    assert_eq!(incident.shadow_dropped, 3);
    assert!(full.shadow_stacks.is_empty());

    let shadow_only = capture(&["shadow_stacks"]);
    assert!(shadow_only.incidents.is_empty());
    assert_eq!(shadow_only.shadow_stacks.len(), 1);
    assert_eq!(shadow_only.shadow_stacks[0].elided_gap, 3);
}

/// More than 32 functions make the breakpoint enumeration a trie; the map it returns
/// survives a collection that moves it.
#[test]
fn breakpoint_enumeration_of_a_large_module_survives_collection() {
    let dir = scratch().join("many_breakpoints");
    std::fs::create_dir_all(&dir).unwrap();
    let mut source = String::from("-module(many_breakpoints).\n-compile(export_all).\n");
    for n in 0..40 {
        source.push_str(&format!("f{n}(X) ->\n    Y = X + {n},\n    Y.\n"));
    }
    source.push_str(
        "probe() ->\n    {ok, Map} = erl_debugger:breakpoints(?MODULE),\n    \
         _ = lists:seq(1, 50000),\n    \
         true = map_size(Map) > 32,\n    \
         Lines = maps:get({f7, 1}, Map),\n    \
         true = is_map(Lines),\n    \
         true = is_map(maps:get({f39, 1}, Map)).\n",
    );
    let erl = dir.join("many_breakpoints.erl");
    std::fs::write(&erl, source).unwrap();
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args([
                "exec",
                "--",
                "erlc",
                "+deterministic",
                "+nowarn_export_all",
                "+beam_debug_info",
                "-o",
            ])
            .arg(&dir)
            .arg(&erl)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(5),
    );
    assert!(output.status.success(), "{output:?}");

    let mut sim = sim();
    sim.code_server.debugger.enable();
    for shard in &sim.shards {
        shard.code_server.debugger.enable();
    }
    let module = load_beam_module(
        &std::fs::read(dir.join("many_breakpoints.beam")).unwrap(),
        &sim.atoms,
    )
    .unwrap();
    sim.load_beam_module(module, 100, 100).unwrap();
    let pid = sim.spawn_beam_mfa("many_breakpoints", "probe", &[]);
    sim.run_until_quiescent(1_000, 100);
    assert_true(&sim, pid);
}

#[test]
fn cooperative_runtime_seeds_and_refreshes_code_server_literals_while_keeping_standalone_literals()
{
    let dir = scratch().join("coop_literals");
    std::fs::create_dir_all(&dir).unwrap();

    let mod_a_erl = dir.join("coop_lit_a.erl");
    let mod_b_erl = dir.join("coop_lit_b.erl");
    let mod_c_erl = dir.join("coop_lit_c.erl");
    let mod_standalone_erl = dir.join("coop_lit_standalone.erl");

    std::fs::write(
        &mod_a_erl,
        "-module(coop_lit_a).\n\
         -export([boxed/0]).\n\
         boxed() -> {ok, 42, [1, 2, 3]}.\n",
    )
    .unwrap();
    std::fs::write(
        &mod_b_erl,
        "-module(coop_lit_b).\n\
         -export([call_a/0, call_c/0]).\n\
         call_a() ->\n\
             T = coop_lit_a:boxed(),\n\
             element(2, T).\n\
         call_c() ->\n\
             T = coop_lit_c:boxed(),\n\
             element(2, T).\n",
    )
    .unwrap();
    std::fs::write(
        &mod_c_erl,
        "-module(coop_lit_c).\n\
         -export([boxed/0]).\n\
         boxed() -> {late, 99, [4, 5, 6]}.\n",
    )
    .unwrap();
    std::fs::write(
        &mod_standalone_erl,
        "-module(coop_lit_standalone).\n\
         -export([read_local/1]).\n\
         read_local(Index) ->\n\
             element(Index, {local, 77, [7, 8, 9]}).\n",
    )
    .unwrap();

    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args(["exec", "--", "erlc", "+deterministic", "-o"])
            .arg(&dir)
            .arg(&mod_a_erl)
            .arg(&mod_b_erl)
            .arg(&mod_c_erl)
            .arg(&mod_standalone_erl)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(10),
    );
    assert!(output.status.success(), "{output:?}");

    let a_bytes = std::fs::read(dir.join("coop_lit_a.beam")).unwrap();
    let b_bytes = std::fs::read(dir.join("coop_lit_b.beam")).unwrap();
    let c_bytes = std::fs::read(dir.join("coop_lit_c.beam")).unwrap();
    let standalone_bytes = std::fs::read(dir.join("coop_lit_standalone.beam")).unwrap();

    let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
    let _mod_a = runtime
        .code_server
        .register_module(load_beam_module(&a_bytes, &runtime.atoms).unwrap());
    // Publish A's literal block before registering/spawning B.
    let _ = runtime.code_server.global_literals();
    let mod_b = runtime
        .code_server
        .register_module(load_beam_module(&b_bytes, &runtime.atoms).unwrap());

    // 1. Registered B spawned in `SchedulerRuntime` calls A and reads A's boxed tuple literal.
    let b_atom = runtime.atoms.intern("coop_lit_b");
    let call_a_atom = runtime.atoms.intern("call_a");
    let (b_mod_id, call_a_pc) = runtime
        .code_server
        .resolve_export(b_atom, call_a_atom, 0)
        .unwrap();
    let pid_a = runtime.spawn_beam(Arc::clone(&mod_b), RawWord::NIL, 64, 64);
    {
        let actor = runtime.actors.get_mut(pid_a).unwrap();
        actor.hot.pc = call_a_pc;
        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
            unreachable!()
        };
        beam.active_mod_id = b_mod_id;
    }
    runtime.run_until_quiescent(1_000, 16);
    let actor_a = runtime.actors.get(pid_a).unwrap();
    assert_eq!(actor_a.hot.status, ActorStatus::Completed);
    assert_eq!(actor_a.hot.x[0], RawWord::small(42));

    // 2. Spawn another registered B actor BEFORE registering C, then register C and run:
    //    `poll_actor_turn_with_code` must refresh the actor's heap from `code_server`.
    let call_c_atom = runtime.atoms.intern("call_c");
    let (b_mod_id, call_c_pc) = runtime
        .code_server
        .resolve_export(b_atom, call_c_atom, 0)
        .unwrap();
    let pid_c = runtime.spawn_beam(Arc::clone(&mod_b), RawWord::NIL, 64, 64);
    {
        let actor = runtime.actors.get_mut(pid_c).unwrap();
        actor.hot.pc = call_c_pc;
        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
            unreachable!()
        };
        beam.active_mod_id = b_mod_id;
    }
    let _mod_c = runtime
        .code_server
        .register_module(load_beam_module(&c_bytes, &runtime.atoms).unwrap());
    runtime.run_until_quiescent(1_000, 16);
    let actor_c = runtime.actors.get(pid_c).unwrap();
    assert_eq!(actor_c.hot.status, ActorStatus::Completed);
    assert_eq!(actor_c.hot.x[0], RawWord::small(99));

    // 3. A standalone lowered module NOT registered in `CodeServer` keeps its module-local
    //    boxed tuple literal even when `runtime.code_server` has published modules.
    let standalone = Arc::new(load_beam_module(&standalone_bytes, &runtime.atoms).unwrap());
    assert!(
        standalone.literal_pool.len() > 1 && !standalone.root_literals.is_empty(),
        "unregistered module should retain module-local boxed literals referenced by code"
    );
    let read_local_atom = runtime.atoms.intern("read_local");
    let read_local_pc = *standalone.exports.get(&(read_local_atom, 1)).unwrap();
    let pid_local = runtime.spawn_beam(standalone, RawWord::NIL, 64, 64);
    {
        let actor = runtime.actors.get_mut(pid_local).unwrap();
        actor.hot.pc = read_local_pc;
        actor.hot.x[0] = RawWord::small(2);
    }
    runtime.run_until_quiescent(1_000, 16);
    let actor_local = runtime.actors.get(pid_local).unwrap();
    assert_eq!(actor_local.hot.status, ActorStatus::Completed);
    assert_eq!(actor_local.hot.x[0], RawWord::small(77));
}
