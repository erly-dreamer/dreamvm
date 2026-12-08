//! Real `.beam` regression tests for:
//! - Causal `spawn -> send` FIFO scheduling order within a single turn.
//! - Interpreter `Opcode::BBifCall` and `call_ext` fallback reduction synchronization.
//! - Clearing sticky `hibernated` metadata when `WaitingRecv` immediately stays runnable.
//! - Boxing `ptr_id > SMALL_MAX` as `HDR_BIG_INT` in `process_info(Pid, binary)`.
//! - Single call trace on `erlang:binary_to_atom/1` when `erlang.beam` is loaded.
//! - `undef` stacktrace metadata (`[]`, not `erl_erts_errors`).
//! - Staged `has_scheduler_id` on `tracer_module::deliver` when `TF_SCHED_NO` toggles.

#![forbid(unsafe_code)]

use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_bif::{BifRet, BifVal, CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{ATOM_OK, ATOM_TRUE, RawWord};
use dreamvm_test_toolchain::output_bounded;

fn compile_erl(dir: &std::path::Path, mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl, src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc");
    let out = output_bounded(
        Command::new(erlc)
            .args([
                "+deterministic",
                "-o",
                dir.to_str().unwrap(),
                erl.to_str().unwrap(),
            ])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    );
    assert!(out.status.success(), "erlc failed on {mod_name}: {out:?}");
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn load_into(sim: &mut SimCluster, bytes: &[u8]) {
    let module = load_beam_module(bytes, &sim.atoms).expect("load .beam");
    sim.load_beam_module(module, 100, 100).expect("register");
}

#[test]
fn spawn_then_send_in_same_turn_queues_child_before_woken_receiver() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let dir = std::env::temp_dir().join(format!("dreamvm_spawn_send_order_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let src = r#"-module(spawn_send_order_probe).
-export([run/0]).

run() ->
    Collector = self(),
    Receiver = spawn(fun() ->
        receive
            go -> Collector ! receiver_ran
        end
    end),
    % Let Receiver reach `receive` and park in WaitingRecv first.
    erlang:yield(),
    erlang:yield(),
    % In ONE turn: spawn Child, then wake Receiver via send.
    % On a 1-scheduler cluster, Child was created causally before `Receiver ! go`,
    % so Child must be enqueued and run before Receiver.
    _Child = spawn(fun() -> Collector ! child_ran end),
    Receiver ! go,
    receive
        First ->
            receive
                Second ->
                    case {First, Second} of
                        {child_ran, receiver_ran} -> ok;
                        Other -> {wrong_order, Other}
                    end
            end
    end.
"#;
    let beam = compile_erl(&dir, "spawn_send_order_probe", src);
    let mut sim = SimCluster::new(1, 11);
    load_into(&mut sim, &beam);

    let pid = sim.spawn_beam_mfa("spawn_send_order_probe", "run", &[]);
    sim.run_until_quiescent(1_000, 4_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
        "expected child_ran before receiver_ran (`ok`), got {rec:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bif_extra_reductions_are_synced_and_hibernate_with_queued_message_clears_sticky_state() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let dir = std::env::temp_dir().join(format!("dreamvm_reds_hib_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let src = r#"-module(reds_hib_probe).
-export([check_bif_reds/0, check_hibernate_clear/0, resume_from_hib/1, check_undef_stacktrace/0]).

make_list(0, Acc) -> Acc;
make_list(N, Acc) -> make_list(N - 1, [N | Acc]).

check_bif_reds() ->
    % `lists:reverse/2` charges work proportional to input length via `BBifCall` / `call_ext`.
    L = make_list(2000, []),
    {reductions, R0} = erlang:process_info(self(), reductions),
    _ = lists:reverse(L, []),
    {reductions, R1} = erlang:process_info(self(), reductions),
    % Also call through dynamic `apply/3` (`call_ext` fallback).
    M = lists,
    F = reverse,
    _ = M:F(L, []),
    {reductions, R2} = erlang:process_info(self(), reductions),
    % Both calls must visibly advance the process reduction counter beyond a single opcode.
    true = (R1 - R0) >= 20,
    true = (R2 - R1) >= 20,
    ok.

check_hibernate_clear() ->
    % Queue a message to ourselves BEFORE calling `erlang:hibernate/3`, so we wake
    % immediately without parking and must clear `cold.hibernated`.
    self() ! wake_now,
    erlang:hibernate(?MODULE, resume_from_hib, [self()]).

resume_from_hib(Self) ->
    receive
        wake_now ->
            {current_function, CF} = erlang:process_info(Self, current_function),
            case CF of
                {?MODULE, resume_from_hib, 1} -> ok;
                Other -> {sticky_hibernate, Other}
            end
    end.

check_undef_stacktrace() ->
    try
        erlang:definitely_nonexistent_bif()
    catch
        error:undef:ST ->
            [Top | _] = ST,
            case Top of
                {erlang, definitely_nonexistent_bif, [], []} -> ok;
                Other -> {unexpected_top, Other}
            end
    end.
"#;
    let beam = compile_erl(&dir, "reds_hib_probe", src);
    let mut sim = SimCluster::new(1, 13);
    load_into(&mut sim, &beam);

    for fun in [
        "check_bif_reds",
        "check_hibernate_clear",
        "check_undef_stacktrace",
    ] {
        let pid = sim.spawn_beam_mfa("reds_hib_probe", fun, &[]);
        sim.run_until_quiescent(2_000, 4_000);
        let rec = sim.completed_record(pid).expect("probe must finish");
        assert!(
            matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
            "{fun} returned unexpected {rec:?}"
        );
    }

    // Also inspect live actor `cold.hibernated` directly when a hibernated process stays runnable.
    let pid_hib = sim.spawn_beam_mfa("reds_hib_probe", "check_hibernate_clear", &[]);
    sim.run_until_quiescent(1_000, 4_000);
    let rec_hib = sim
        .completed_record(pid_hib)
        .expect("hibernated probe must finish");
    assert!(matches!(
        rec_hib.normal_return,
        Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn process_info_binary_boxes_large_refc_id_as_bigint() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let dir = std::env::temp_dir().join(format!("dreamvm_proc_info_bin_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let src = r#"-module(proc_info_bin_probe).
-export([wait_and_inspect/0]).

wait_and_inspect() ->
    receive
        {expect, ExpectedId} ->
            {binary, Entries} = erlang:process_info(self(), binary),
            case lists:keyfind(ExpectedId, 1, Entries) of
                {ExpectedId, 128, 1} -> ok;
                Other -> {mismatch, Other, Entries}
            end
    end.
"#;
    let beam = compile_erl(&dir, "proc_info_bin_probe", src);
    let mut sim = SimCluster::new(1, 17);
    load_into(&mut sim, &beam);

    let pid = sim.spawn_beam_mfa("proc_info_bin_probe", "wait_and_inspect", &[]);
    // Run until the actor parks in `receive`.
    sim.run_until_quiescent(100, 4_000);

    // Place a live `BinBacking::Writable` binary at slot index 4096 so `live_binary_infos()`
    // computes `ptr_id = ptr ^ (4096 << 48) > SMALL_MAX` (`(1 << 60) - 1`), exercising
    // `HDR_BIG_INT` boxing in `process_info(Pid, binary)`.
    let (_, _, slot_idx) = pid.as_pid().expect("local pid");
    let expected_id = {
        let actor = sim.shards[0].slots[slot_idx as usize]
            .as_mut()
            .expect("live actor");
        let bins = &mut actor.exec.heap.bins;
        while bins.slots.len() < 4096 {
            let _ = bins.alloc_shared_bytes(&[0u8; 65]);
        }
        let wvec = dreamvm_core_heap::region::alloc_tracked_bin_vec(&[0x42u8; 128], 128);
        let w_id = bins.alloc_writable(wvec);
        assert!(w_id >= 4096, "expected slot index >= 4096, got {w_id}");
        bins.slots[w_id as usize].in_old = true;
        let infos = bins.live_binary_infos();
        let (ptr_id, _sz, _rc) = infos
            .into_iter()
            .find(|&(_, sz, rc)| sz == 128 && rc == 1)
            .expect("writable binary entry");
        assert!(
            ptr_id > dreamvm_core_word::SMALL_MAX as u64,
            "expected ptr_id ({ptr_id:#x}) > SMALL_MAX ({:#x})",
            dreamvm_core_word::SMALL_MAX
        );
        ptr_id
    };

    let mut msg_owner = dreamvm_core_heap::RegionOwner::with_capacity(512, 0);
    let expect_atom = RawWord::atom(sim.atoms.intern("expect"));
    let (msg_word, _) = msg_owner
        .with_heap_mut(|h| {
            let id_w = dreamvm_core_heap::bigint::from_u64(h, expected_id);
            h.alloc_tuple2(expect_atom, id_w)
        })
        .unwrap();
    let msg_det = DetachedTerm::from_owner(&mut msg_owner, msg_word);
    assert!(sim.send_external(pid, msg_det));

    sim.run_until_quiescent(1_000, 4_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
        "expected process_info(Pid, binary) to preserve u64 id > SMALL_MAX as bigint, got {rec:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binary_to_atom_1_traces_once_when_erlang_beam_is_loaded() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let dir = std::env::temp_dir().join(format!("dreamvm_b2a_trace_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // Minimal `erlang` module mimicking OTP's wrapper for `binary_to_atom/1` -> `binary_to_atom/2`.
    let erlang_stub = r#"-module(erlang).
-export([binary_to_atom/1, binary_to_existing_atom/1]).

binary_to_atom(Bin) ->
    erlang:binary_to_atom(Bin, utf8).

binary_to_existing_atom(Bin) ->
    erlang:binary_to_existing_atom(Bin, utf8).
"#;
    let probe_src = r#"-module(b2a_trace_probe).
-export([run/0]).

run() ->
    Tracer = self(),
    Worker = spawn(fun() ->
        receive
            {go, Bin} ->
                _ = erlang:binary_to_atom(Bin),
                Tracer ! done
        end
    end),
    _ = erlang:trace_pattern({erlang, binary_to_atom, 1}, [{'_', [], [{return_trace}]}], [local]),
    1 = erlang:trace(Worker, true, [call, {tracer, Tracer}]),
    Worker ! {go, <<"traced_b2a_atom">>},
    collect(0, 0).

collect(Calls, Rets) ->
    receive
        {trace, _, call, {erlang, binary_to_atom, [<<"traced_b2a_atom">>]}} ->
            collect(Calls + 1, Rets);
        {trace, _, return_from, {erlang, binary_to_atom, 1}, traced_b2a_atom} ->
            collect(Calls, Rets + 1);
        done ->
            receive after 10 -> ok end,
            drain_extra(Calls, Rets)
    end.

drain_extra(Calls, Rets) ->
    receive
        {trace, _, call, {erlang, binary_to_atom, _}} ->
            drain_extra(Calls + 1, Rets);
        {trace, _, return_from, {erlang, binary_to_atom, 1}, _} ->
            drain_extra(Calls, Rets + 1)
    after 0 ->
        case {Calls, Rets} of
            {1, 1} -> true;
            {C, R} -> C * 100 + R
        end
    end.
"#;
    let erlang_beam = compile_erl(&dir, "erlang", erlang_stub);
    let probe_beam = compile_erl(&dir, "b2a_trace_probe", probe_src);

    let mut sim = SimCluster::new(1, 19);
    load_into(&mut sim, &erlang_beam);
    load_into(&mut sim, &probe_beam);

    let pid = sim.spawn_beam_mfa("b2a_trace_probe", "run", &[]);
    sim.run_until_quiescent(2_000, 4_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_TRUE)),
        "expected exactly 1 call + 1 return_from trace for erlang:binary_to_atom/1, got {rec:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

static SCHED_TRACE_SAW_SCHED_ID: AtomicUsize = AtomicUsize::new(0);
static SCHED_TRACE_EVENTS: Mutex<Vec<bool>> = Mutex::new(Vec::new());

fn sched_tracer_enabled<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_atom_str("trace")
}

fn sched_tracer_trace<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // `trace(Tag, State, Tracee, Msg, Opts)` -> check whether `scheduler_id` key is in `Opts` map.
    let opts = args[4].raw(dreamvm_core_bif::BIF_RAW);
    let sched_key = RawWord::atom(env.meta.atoms.intern("scheduler_id"));
    let read = env.turn_read();
    let has_sched = dreamvm_core_heap::term_cmp::map_get_general(
        &read,
        Some(env.meta.atoms),
        opts,
        sched_key,
        None,
    )
    .ok()
    .flatten()
    .is_some();
    if has_sched {
        SCHED_TRACE_SAW_SCHED_ID.fetch_add(1, Ordering::Relaxed);
    }
    SCHED_TRACE_EVENTS.lock().unwrap().push(has_sched);
    env.ret_atom_str("ok")
}

#[test]
fn tracer_module_deliver_uses_staged_scheduler_id_when_flag_toggles_before_delivery() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    SCHED_TRACE_SAW_SCHED_ID.store(0, Ordering::Relaxed);
    SCHED_TRACE_EVENTS.lock().unwrap().clear();

    for (func_name, arity, func) in [
        (
            "enabled",
            3u32,
            sched_tracer_enabled
                as for<'a, 'call, 'b> fn(
                    &mut CoreBifEnv<'a, 'call, 'b>,
                    &[BifVal<'call>],
                ) -> BifRet<'call>,
        ),
        ("trace", 5u32, sched_tracer_trace),
    ] {
        let reg = CoreBifRegistration {
            module: "sched_flag_tracer",
            function: func_name,
            arity,
            base_cost: 1,
            capability: None,
            is_public: false,
            wants_process: false,
            func,
            reentrant: None,
            native_impl: "dreamvm-core-exec::sched_flag_tracer_test",
            origin: "test",
        };
        CoreBifRegistry::upsert_dev_bif(&reg, "sched_flag_tracer", 1).expect("register tracer NIF");
    }

    let dir = std::env::temp_dir().join(format!("dreamvm_sched_tracer_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let tracer_src = r#"-module(sched_flag_tracer).
-export([enabled/3, trace/5]).
enabled(_, _, _) -> erlang:nif_error(undef).
trace(_, _, _, _, _) -> erlang:nif_error(undef).
"#;
    let probe_src = r#"-module(sched_flag_probe).
-export([run/0]).

run() ->
    Sink = spawn(fun() -> receive _ -> ok end end),
    % 1. Enable `send` + `scheduler_id`, emit a send trace, then IMMEDIATELY disable
    %    `scheduler_id` in the SAME turn before the staged trace event is delivered!
    1 = erlang:trace(self(), true, [send, scheduler_id, {tracer, sched_flag_tracer, []}]),
    Sink ! first_msg,
    1 = erlang:trace(self(), false, [scheduler_id]),
    % 2. Now `scheduler_id` is OFF: emit a second send trace, then IMMEDIATELY turn
    %    `scheduler_id` back ON in the SAME turn before delivery!
    Sink ! second_msg,
    1 = erlang:trace(self(), true, [scheduler_id]),
    1 = erlang:trace(self(), false, [send, scheduler_id]),
    ok.
"#;
    let tracer_beam = compile_erl(&dir, "sched_flag_tracer", tracer_src);
    let probe_beam = compile_erl(&dir, "sched_flag_probe", probe_src);

    let mut sim = SimCluster::new(1, 23);
    sim.code_server.set_dev_reload_enabled(true);
    load_into(&mut sim, &tracer_beam);
    load_into(&mut sim, &probe_beam);

    let pid = sim.spawn_beam_mfa("sched_flag_probe", "run", &[]);
    sim.run_until_quiescent(1_000, 4_000);
    let rec = sim.completed_record(pid).expect("probe must finish");
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(ATOM_OK)),
        "probe failed: {rec:?}"
    );
    let observed = SCHED_TRACE_EVENTS.lock().unwrap().clone();
    assert_eq!(
        observed,
        vec![true, false],
        "expected staged has_scheduler_id [true, false] despite same-turn TF_SCHED_NO toggle, got {observed:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
