//! Stage 3A conformance matrix for same-pid BEAM-reentrant `#[bif]`
//! (`Async`, `Fiber`, and `Thread`), unified cross-language `ActivationStack`,
//! one-shot `BeamDecode`, all 6 non-guard call sites across interpreter & warm
//! JIT, dev hot-reload dispatch races, `ThreadTierPool` saturation, mailbox &
//! `receive` `save_cursor` preservation, `$gen_call` `CallWait` parity,
//! `hibernate/0` & `hibernate/3`, `VmIsolate` containment/quota/single-deadline
//! shutdown, `ScriptSandbox` virtual-clock sleep, `on_owner_down`, bare
//! `SimCluster` rejection, `+D` debugger/quiescence, and snapshot rejection.

#![forbid(unsafe_code)]
#![cfg(all(feature = "beam-std", feature = "fiber", feature = "tokio"))]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::future::Future as _;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use dreamvm_bif_macro::bif;
use dreamvm_core_actor::{
    ActorColdExec, ActorHot, AsyncFunOutcome, CallDeadline, CoreSubsystemHooks, DetachedTerm,
    ExecutionHome, MAX_ACTIVATION_DEPTH, NativeEntryPayload, ReentrantBifReserveErr,
    ReentrantReservationGuard, SignalEnvelope, TIMER_KIND_CALL_DEADLINE, TurnOutcome, gate_bits,
};
use dreamvm_core_bif::{
    BIF_RAW, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration, CoreBifRegistry,
    PreparedReentrantBox, ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr,
    ReentrantStartOutcome, SandboxPolicy, SandboxSurface,
};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, InlineBifKind, Opcode};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::{
    NativeCallableObj, NativeCallableResult, SharedColdResourceTable, cold_handle_header,
};
use dreamvm_core_word::{
    AtomTable, BrandWord, CLOSURE_FLAG_NATIVE_FUN, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_OVERFLOW,
};
use dreamvm_host_runtime::core_vm::{
    CodePath, CoreJitBackend, ExecOutcome, ExhaustionPolicy, IsolateConfig, IsolateId,
    IsolateMemoryQuota, SnapshotCaptureError, VmIsolate, VmIsolateConfig, VmIsolateShutdownOutcome,
};
use dreamvm_host_runtime::reentrant_bif::{
    BeamRaised, BifAsyncCtx, BifCallError, BifFiberCtx, BifThreadCtx, box_async_task,
    decode_reentrant_arg_caught, unreachable_reentrant_bif_stub,
};
use dreamvm_host_runtime::script_sandbox::{ScriptEvalError, ScriptSandbox};
use dreamvm_host_runtime::{
    CallError, CoreShutdownOutcome, CoreVm, CoreVmConfig, Delivery, NodeDest, ProcessDest,
    ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::{
    BeamDecode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnDecoder,
};
use dreamvm_nif::{BeamDecode as Decode, BeamEncode as Encode, Bytes, Request, Resource};
use dreamvm_resources::NifResource;
use dreamvm_resources::core_resource::CoreOnOwnerDown;
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Mfa, Pid};

// ============================================================================
// 1. Compile-Time Layout Proofs
// ============================================================================

const _: () = {
    assert!(core::mem::size_of::<ActorHot>() == 128);
    assert!(core::mem::size_of::<ActorColdExec>() <= 512);
    assert!(core::mem::size_of::<TurnOutcome>() == 16);
    assert!(core::mem::size_of::<BifRet<'static>>() == 8);
};

fn assert_send<T: Send>() {}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ============================================================================
// Shared Real `.erl` Fixtures (compiled once via pinned `erlc`)
// ============================================================================

const BEAM_HELPER_ERL: &str = r#"-module(reent_conf_beam).
-export([
    add_with_self/2,
    import_echo/1,
    raise_deep/1,
    raise_empty_trace/1,
    gen_server_alias/0,
    gen_server_legacy/0,
    gen_server_crash/0,
    stalled_call/1,
    run_surface_case/4,
    run_raii_case/2,
    run_empty_trace_case/1,
    catch_call/3,
    catch_decode_fail/1,
    catch_sat_call/1,
    catch_trace_export/2,
    catch_trace_private/2,
    priv_err_stub_async/1,
    priv_err_stub_fiber/1,
    priv_err_stub_thread/1,
    nest_start/0,
    nest_mid1/0,
    nest_mid2/0,
    nest_leaf/0,
    depth_probe/2,
    selective_recv_driver/2,
    pre_rm_async/0,
    pre_rm_fiber/0,
    pre_rm_thread/0,
    drain_all/0,
    hib0_child/1,
    hib3_child/2,
    hib3_invalid_child/1,
    hib3_wake_target/2,
    outer_dbg_call/2,
    inner_dbg_park/2,
    call_then_wait_finish/1,
    hold_owner_then_wait/2,
    wait_stop_only/0,
    call_ext_fun_from_beam/1,
    spawn_and_report_exit/2
]).
-nifs([priv_err_stub_async/1, priv_err_stub_fiber/1, priv_err_stub_thread/1]).

add_with_self(A, B) ->
    {self(), A + B}.

import_echo(X) ->
    {self(), X * 10}.

raise_deep(Tag) ->
    raise_deep_leaf(Tag).

raise_deep_leaf(Tag) ->
    erlang:error({deep_boom, Tag}).

raise_empty_trace(Tag) ->
    erlang:raise(error, {empty_boom, Tag}, []).

gen_server_alias() ->
    receive
        {'$gen_call', {_Caller, [alias | Alias] = Tag}, {reent_calc, N}} ->
            Alias ! {Tag, N + 100},
            gen_server_alias();
        stop ->
            ok
    end.

stalled_call(Mode) ->
    Srv = spawn(fun gen_server_alias/0),
    Res = case Mode of
        async -> reent_conf_script:stalled_call_async(Srv);
        fiber -> reent_conf_script:stalled_call_fiber(Srv)
    end,
    Srv ! stop,
    Res.

gen_server_legacy() ->
    receive
        {'$gen_call', {CallerPid, [alias | Ref]}, {reent_calc, N}} ->
            CallerPid ! {Ref, N + 200},
            gen_server_legacy();
        {'$gen_call', {CallerPid, Ref}, {reent_calc, N}} when is_reference(Ref) ->
            CallerPid ! {Ref, N + 200},
            gen_server_legacy();
        stop ->
            ok
    end.

gen_server_crash() ->
    receive
        {'$gen_call', _From, _Req} ->
            exit({shutdown, srv_crashed})
    end.

run_surface_case(Mode, Srv, Obs, Val) ->
    FunOk = fun(X) -> {self(), X * 3} end,
    FunErr = fun(Tag) -> throw({fun_thrown, Tag}) end,
    KeyA = {compound_key, [1, 2, Val]},
    KeyB = {compound_key, [1, 2, Val]},
    Res = case Mode of
        async -> reent_conf_surface:async_surface(Srv, FunOk, FunErr, KeyA, KeyB, Obs);
        fiber -> reent_conf_surface:fiber_surface(Srv, FunOk, FunErr, KeyA, KeyB, Obs);
        thread -> reent_conf_surface:thread_surface(Srv, FunOk, FunErr, KeyA, KeyB, Obs)
    end,
    {Res, erlang:get(KeyB), erlang:get(FunOk), erlang:get(undef_stored_key)}.

run_raii_case(Mode, Tag) ->
    try
        case Mode of
            async -> reent_conf_raii:raii_async(Tag);
            fiber -> reent_conf_raii:raii_fiber(Tag);
            thread -> reent_conf_raii:raii_thread(Tag)
        end
    catch
        Class:Reason:Stack ->
            {Class, Reason, [{M, F, A} || {M, F, A, _} <- Stack]}
    end.

run_empty_trace_case(Mode) ->
    try
        case Mode of
            async -> reent_conf_raii:empty_trace_async();
            fiber -> reent_conf_raii:empty_trace_fiber();
            thread -> reent_conf_raii:empty_trace_thread()
        end
    catch
        Class:Reason:Stack ->
            {Class, Reason, Stack}
    end.

catch_call(M, F, Args) ->
    try
        {ok, erlang:apply(M, F, Args)}
    catch
        Class:Reason:Stack ->
            {raised, Class, Reason, Stack}
    end.

catch_decode_fail(Func) ->
    try
        {ok, reent_conf_decode:Func(not_an_int)}
    catch
        Class:Reason ->
            {raised, Class, Reason}
    end.

catch_sat_call(X) ->
    try
        {ok, reent_conf_sat:counted_thread(X)}
    catch
        Class:Reason ->
            {raised, Class, Reason}
    end.

priv_err_stub_async(_X) -> erlang:nif_error(not_loaded).
priv_err_stub_fiber(_X) -> erlang:nif_error(not_loaded).
priv_err_stub_thread(_X) -> erlang:nif_error(not_loaded).

traced_export_caller(Kind, Arg) ->
    case Kind of
        bif_async -> reent_conf_err:fail_bif_async(Arg);
        bif_fiber -> reent_conf_err:fail_bif_fiber(Arg);
        bif_thread -> reent_conf_err:fail_bif_thread(Arg);
        codec_async -> reent_conf_err:fail_codec_async(Arg);
        panic_async -> reent_conf_err:fail_panic_async(Arg);
        panic_fiber -> reent_conf_err:fail_panic_fiber(Arg);
        panic_thread -> reent_conf_err:fail_panic_thread(Arg)
    end.

traced_private_caller(Kind, Arg) ->
    case Kind of
        priv_async -> priv_err_stub_async(Arg);
        priv_fiber -> priv_err_stub_fiber(Arg);
        priv_thread -> priv_err_stub_thread(Arg)
    end.

catch_trace_export(Kind, Arg) ->
    Parent = self(),
    Tracer = spawn(fun() -> collect_traces(Parent, []) end),
    1 = erlang:trace(self(), true, [call, {tracer, Tracer}]),
    _ = erlang:trace_pattern({?MODULE, traced_export_caller, 2}, [{'_', [], [{exception_trace}]}], [local]),
    Caught = try
        traced_export_caller(Kind, Arg)
    catch
        Class:Reason:Stack ->
            {Class, Reason, Stack}
    end,
    1 = erlang:trace(self(), false, [call]),
    Tracer ! done,
    Traces = receive
        {collected_traces, Ts} -> Ts
    after 2000 ->
        []
    end,
    {Caught, Traces}.

catch_trace_private(Kind, Arg) ->
    Parent = self(),
    Tracer = spawn(fun() -> collect_traces(Parent, []) end),
    1 = erlang:trace(self(), true, [call, {tracer, Tracer}]),
    _ = erlang:trace_pattern({?MODULE, traced_private_caller, 2}, [{'_', [], [{exception_trace}]}], [local]),
    Caught = try
        traced_private_caller(Kind, Arg)
    catch
        Class:Reason:Stack ->
            {Class, Reason, Stack}
    end,
    1 = erlang:trace(self(), false, [call]),
    Tracer ! done,
    Traces = receive
        {collected_traces, Ts} -> Ts
    after 2000 ->
        []
    end,
    {Caught, Traces}.

collect_traces(Parent, Acc) ->
    receive
        done ->
            Parent ! {collected_traces, lists:reverse(Acc)};
        Msg ->
            collect_traces(Parent, [Msg | Acc])
    after 2000 ->
        Parent ! {collected_traces, lists:reverse(Acc)}
    end.

nest_start() ->
    P0 = self(),
    erlang:put(nest_trace, [beam0]),
    {P0, reent_conf_nest:nest_async(P0)}.

nest_mid1() ->
    erlang:put(nest_trace, [beam1 | erlang:get(nest_trace)]),
    Res = reent_conf_nest:nest_fiber(self()),
    erlang:put(nest_mid1_done, true),
    Res.

nest_mid2() ->
    erlang:put(nest_trace, [beam2 | erlang:get(nest_trace)]),
    Res = reent_conf_nest:nest_thread(self()),
    erlang:put(nest_mid2_done, true),
    Res.

nest_leaf() ->
    erlang:put(nest_trace, [beam3 | erlang:get(nest_trace)]),
    {current_stacktrace, Stack} = erlang:process_info(self(), current_stacktrace),
    Mfs = [{M, F} || {M, F, _A, _I} <- Stack],
    {self(), lists:reverse(erlang:get(nest_trace)), Mfs}.

depth_probe(_Mode, 0) ->
    reached_bottom;
depth_probe(async, N) ->
    reent_conf_depth:hop_async(N - 1);
depth_probe(fiber, N) ->
    reent_conf_depth:hop_fiber(N - 1).

selective_recv_driver(SyncCaller, Srv) ->
    PrioAlias = erlang:alias([priority]),
    SyncCaller ! {ready_for_mail, self(), PrioAlias},
    receive
        {trigger, Mode} ->
            Res = case Mode of
                async -> reent_conf_recv:recv_park_async(Srv, SyncCaller);
                fiber -> reent_conf_recv:recv_park_fiber(Srv, SyncCaller);
                thread -> reent_conf_recv:recv_park_thread(Srv, SyncCaller)
            end,
            {Res, drain_all()}
    after 3000 ->
        timeout_trigger
    end.

pre_rm_async() ->
    receive
        match_me ->
            ok = reent_conf_recv:pre_rm_park_async(),
            drain_all()
    after 2000 ->
        timeout
    end.

pre_rm_fiber() ->
    receive
        match_me ->
            ok = reent_conf_recv:pre_rm_park_fiber(),
            drain_all()
    after 2000 ->
        timeout
    end.

pre_rm_thread() ->
    receive
        match_me ->
            ok = reent_conf_recv:pre_rm_park_thread(),
            drain_all()
    after 2000 ->
        timeout
    end.

drain_all() ->
    receive
        Msg -> [Msg | drain_all()]
    after 20 ->
        []
    end.

hib0_child(Obs) ->
    Obs ! {hib0_ready, self()},
    erlang:hibernate(),
    receive
        {wake_val, N} -> N * 5
    after 3000 ->
        -1
    end.

hib3_child(Obs, Tag) ->
    Obs ! {hib3_entering, self(), Tag},
    erlang:hibernate(?MODULE, hib3_wake_target, [Obs, Tag]).

hib3_invalid_child(prop257) ->
    erlang:hibernate(?MODULE, hib3_wake_target, lists:seq(1, 257));
hib3_invalid_child(improper) ->
    erlang:hibernate(?MODULE, hib3_wake_target, [1, 2 | bad_tail]).

hib3_wake_target(Obs, Tag) ->
    Obs ! {hib3_woke, Tag}.

outer_dbg_call(Mode, NotifyPid) ->
    Res = case Mode of
        async -> reent_conf_dbg:dbg_async(NotifyPid);
        fiber -> reent_conf_dbg:dbg_fiber(NotifyPid);
        thread -> reent_conf_dbg:dbg_thread(NotifyPid)
    end,
    {outer_wrapped, Res}.

inner_dbg_park(NotifyPid, Tag) ->
    NotifyPid ! {dbg_parked, self(), Tag},
    receive
        release_dbg -> {inner_done, Tag}
    after 3000 ->
        timeout
    end.

call_then_wait_finish(Mode) ->
    V = case Mode of
        async -> reent_conf_quiesce:quiesce_async(20);
        fiber -> reent_conf_quiesce:quiesce_fiber(20)
    end,
    receive
        {finish, K} -> V + K
    end.

hold_owner_then_wait(Mode, Obs) ->
    ok = case Mode of
        async -> reent_conf_owner:alloc_async();
        fiber -> reent_conf_owner:alloc_fiber();
        thread -> reent_conf_owner:alloc_thread()
    end,
    Obs ! {owner_allocated, self(), Mode},
    receive
        exit_now -> ok
    after 3000 ->
        timeout
    end.

wait_stop_only() ->
    receive
        stop -> ok
    end.

call_ext_fun_from_beam(F) ->
    F(7).

spawn_and_report_exit(Mode, Obs) ->
    {Pid, Ref} = spawn_monitor(fun() -> hold_owner_then_wait(Mode, Obs) end),
    {Pid, Ref}.
"#;

const SITES_ERL: &str = r#"-module(reent_conf_sites).
-export([
    site1_ext_nontail/2,
    site1_ext_tail/2,
    site2_nif_stub/2,
    site3_bapply_nontail/3,
    site3_bapply_tail/3,
    site4_erlang_apply3/3,
    site5_ext_fun_direct/2,
    site5_ext_fun_apply2/2,
    site6_undef_lambda/1,
    priv_async/1,
    priv_fiber/1,
    priv_thread/1,
    warmup_loop/2,
    catch_raw_bif/2,
    run_all_sites/2
]).
-nifs([priv_async/1, priv_fiber/1, priv_thread/1]).

priv_async(_X) -> erlang:nif_error(not_loaded).
priv_fiber(_X) -> erlang:nif_error(not_loaded).
priv_thread(_X) -> erlang:nif_error(not_loaded).

site1_ext_nontail(async, X) ->
    V = reent_conf_sites_bif:pub_async(X),
    V + 1;
site1_ext_nontail(fiber, X) ->
    V = reent_conf_sites_bif:pub_fiber(X),
    V + 1;
site1_ext_nontail(thread, X) ->
    V = reent_conf_sites_bif:pub_thread(X),
    V + 1.

site1_ext_tail(async, X) -> reent_conf_sites_bif:pub_async(X);
site1_ext_tail(fiber, X) -> reent_conf_sites_bif:pub_fiber(X);
site1_ext_tail(thread, X) -> reent_conf_sites_bif:pub_thread(X).

site2_nif_stub(async, X) -> priv_async(X);
site2_nif_stub(fiber, X) -> priv_fiber(X);
site2_nif_stub(thread, X) -> priv_thread(X).

site3_bapply_nontail(M, F, X) ->
    V = M:F(X),
    V + 2.

site3_bapply_tail(M, F, X) ->
    M:F(X).

site4_erlang_apply3(M, F, Args) ->
    erlang:apply(M, F, Args).

make_ext_fun(async) -> fun reent_conf_sites_bif:pub_async/1;
make_ext_fun(fiber) -> fun reent_conf_sites_bif:pub_fiber/1;
make_ext_fun(thread) -> fun reent_conf_sites_bif:pub_thread/1.

site5_ext_fun_direct(F, X) ->
    F(X).

site5_ext_fun_apply2(F, Args) ->
    erlang:apply(F, Args).

site6_undef_lambda(StaleFun) ->
    Old = erlang:process_flag(error_handler, reent_conf_err_handler),
    try
        StaleFun(77)
    after
        erlang:process_flag(error_handler, Old)
    end.

catch_raw_bif(Class, Reason) ->
    try raw_bif_conformance:fail(Class, Reason) of
        Value -> {returned, Value}
    catch
        RaisedClass:RaisedReason -> {RaisedClass, RaisedReason}
    end.

warmup_loop(0, Acc) -> Acc;
warmup_loop(N, Acc) -> warmup_loop(N - 1, Acc + 1).

run_all_sites(Mode, X) ->
    PubFun = case Mode of
        async -> pub_async;
        fiber -> pub_fiber;
        thread -> pub_thread
    end,
    Args = lists:duplicate(1, X),
    ExtFun = make_ext_fun(Mode),
    R1a = site1_ext_nontail(Mode, X),
    R1b = site1_ext_tail(Mode, X),
    R2 = site2_nif_stub(Mode, X),
    R3a = site3_bapply_nontail(reent_conf_sites_bif, PubFun, X),
    R3b = site3_bapply_tail(reent_conf_sites_bif, PubFun, X),
    R4 = site4_erlang_apply3(reent_conf_sites_bif, PubFun, Args),
    R5a = site5_ext_fun_direct(ExtFun, X),
    R5b = site5_ext_fun_apply2(ExtFun, Args),
    {R1a, R1b, R2, R3a, R3b, R4, R5a, R5b}.
"#;

const PURGE_LAMBDA_ERL: &str = r#"-module(reent_conf_purge_mod).
-export([make_fun/0]).

make_fun() ->
    fun(X) -> X + 1 end.
"#;

const GUARD_ERL: &str = r#"-module(reent_conf_guard_mod).
-export([check_guard/1]).

check_guard(X) when erlang:abs(X) > 0 ->
    matched_guard;
check_guard(_) ->
    fell_through.
"#;

const BAD_TRACER_ERL: &str = r#"-module(reent_conf_bad_tracer).
-export([enabled/3, trace/5]).
-nifs([enabled/3, trace/5]).
enabled(_, _, _) -> erlang:nif_error(undef).
trace(_, _, _, _, _) -> erlang:nif_error(undef).
"#;

const BAD_FAMILY_TRACER_ERL: &str = r#"-module(reent_conf_bad_family_tracer).
-export([enabled/3, trace/5, enabled_send/3]).
-nifs([enabled/3, trace/5, enabled_send/3]).
enabled(_, _, _) -> erlang:nif_error(undef).
trace(_, _, _, _, _) -> erlang:nif_error(undef).
enabled_send(_, _, _) -> erlang:nif_error(undef).
"#;

const RELOAD_MOD_ERL: &str = r#"-module(reent_conf_reload_mod).
-export([
    call_swap/1,
    swap/1,
    call_vis_ext/1,
    call_vis_local/1,
    vis_fn/1,
    call_pub_only_ext/1,
    pub_only_fn/1,
    helper/1
]).
-nifs([vis_fn/1]).

call_swap(X) -> ?MODULE:swap(X).
swap(X) -> X + 1.

call_vis_ext(X) -> ?MODULE:vis_fn(X).
call_vis_local(X) -> vis_fn(X).
vis_fn(X) -> X + 9000.

call_pub_only_ext(X) -> ?MODULE:pub_only_fn(X).
pub_only_fn(X) -> X + 9000.

helper(X) -> X + 200.
"#;

const RELOAD_PATCHED_ERL: &str = r#"-module(reent_conf_reload_patched).
-export([call_ext/1, call_local/1, entry_fn/1, helper/1]).

call_ext(X) -> ?MODULE:entry_fn(X).
call_local(X) -> entry_fn(X).
entry_fn(X) -> X + 1.
helper(X) -> X + 500.
"#;

struct CompiledFixtures {
    beam_helper: Vec<u8>,
    sites: Vec<u8>,
    purge_lambda: Vec<u8>,
    guard_mod: Vec<u8>,
    bad_tracer: Vec<u8>,
    bad_family_tracer: Vec<u8>,
    reload_mod: Vec<u8>,
    reload_patched: Vec<u8>,
}

fn compiled_fixtures() -> &'static CompiledFixtures {
    static CACHE: OnceLock<CompiledFixtures> = OnceLock::new();
    CACHE.get_or_init(|| {
        let otp = OtpInstallation::discover().expect("discover pinned OTP");
        let tmp = tempfile::tempdir().expect("fixture tempdir");
        let sources = [
            ("reent_conf_beam", BEAM_HELPER_ERL),
            ("reent_conf_sites", SITES_ERL),
            ("reent_conf_purge_mod", PURGE_LAMBDA_ERL),
            ("reent_conf_guard_mod", GUARD_ERL),
            ("reent_conf_bad_tracer", BAD_TRACER_ERL),
            ("reent_conf_bad_family_tracer", BAD_FAMILY_TRACER_ERL),
            ("reent_conf_reload_mod", RELOAD_MOD_ERL),
            ("reent_conf_reload_patched", RELOAD_PATCHED_ERL),
        ];
        let mut cmd = Command::new(otp.executable("erlc").expect("erlc"));
        cmd.arg("+deterministic")
            .arg("-o")
            .arg(tmp.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null());
        for (name, src) in &sources {
            let p = tmp.path().join(format!("{name}.erl"));
            std::fs::write(&p, src).expect("write erl fixture");
            cmd.arg(&p);
        }
        let out = output_bounded(&mut cmd, Duration::from_secs(10));
        assert!(
            out.status.success(),
            "erlc failed compiling fixtures: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let read_beam = |name: &str| {
            std::fs::read(tmp.path().join(format!("{name}.beam"))).expect("read beam fixture")
        };
        CompiledFixtures {
            beam_helper: read_beam("reent_conf_beam"),
            sites: read_beam("reent_conf_sites"),
            purge_lambda: read_beam("reent_conf_purge_mod"),
            guard_mod: read_beam("reent_conf_guard_mod"),
            bad_tracer: read_beam("reent_conf_bad_tracer"),
            bad_family_tracer: read_beam("reent_conf_bad_family_tracer"),
            reload_mod: read_beam("reent_conf_reload_mod"),
            reload_patched: read_beam("reent_conf_reload_patched"),
        }
    })
}

fn etf_int(n: i64) -> EtfTerm {
    if let Ok(u) = u8::try_from(n) {
        EtfTerm::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(n) {
        EtfTerm::Integer(i)
    } else {
        panic!("test integer out of i32 range: {n}");
    }
}

fn etf_atom(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

#[cfg(feature = "jit")]
struct ConformanceJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

#[cfg(feature = "jit")]
impl CoreJitBackend for ConformanceJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        stop_flag: &AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

// ============================================================================
// Shared Request, `#[import(process)]`, & Reentrant `#[bif]` Definitions
// ============================================================================

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct ReentCalc {
    n: i64,
}

#[dreamvm_nif::beam_module("reent_conf_beam")]
mod reent_conf_imports {
    #[import(process)]
    pub fn import_echo(x: i64) -> (Pid, i64);
}

// --- Section 2a: Full surface BIFs (Async, Fiber, Thread) ---

type SurfaceTuple = (Pid, i64, i64, i64, i64, i64, bool, bool, bool);
type SurfaceCaseOut = (SurfaceTuple, i64, i64, Atom);
type RaiiCaseOut = (Atom, (Atom, Atom), Vec<(Atom, Atom, OwnedTerm)>);
type NestInnerOut = (Pid, Vec<Atom>, Vec<(Atom, Atom)>);
type NestCaseOut = (Pid, NestInnerOut);

#[bif(module = "reent_conf_surface", name = "async_surface")]
pub async fn reent_conf_async_surface(
    cx: &mut BifAsyncCtx<'_>,
    srv: Pid,
    fun_ok: OwnedTerm,
    fun_err: OwnedTerm,
    key_a: OwnedTerm,
    key_b: OwnedTerm,
    obs: Pid,
) -> Result<SurfaceTuple, BifCallError> {
    assert!(!cx.is_cancelled());
    let me = cx.pid();

    // `apply`
    let (p1, sum1): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[10_i64, 5_i64])
        .await?;
    assert_eq!(p1, me);

    // `apply_caught` (Ok + Err)
    let (p2, sum2): (Pid, i64) = cx
        .apply_caught("reent_conf_beam", "add_with_self", &[20_i64, 7_i64])
        .await?
        .expect("apply_caught ok");
    assert_eq!(p2, me);
    let caught_err: BeamRaised = cx
        .apply_caught::<OwnedTerm>("reent_conf_beam", "raise_deep", &[atom("a_caught")])
        .await?
        .expect_err("apply_caught error");
    assert_eq!(caught_err.class.as_str(), "error");

    // `apply_mfa_caught`
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("add_with_self"), 2);
    let (p3, sum3): (Pid, i64) = cx
        .apply_mfa_caught(&mfa, (30_i64, 3_i64))
        .await?
        .expect("apply_mfa_caught ok");
    assert_eq!(p3, me);

    // `#[import(process)]`
    let (p_imp, imp_val) = reent_conf_imports::import_echo(cx, 7).await?;
    assert_eq!(p_imp, me);

    // `call_fun` & `call_fun_caught`
    let (p_fun, fun_val): (Pid, i64) = cx.call_fun(&fun_ok, (9_i64,)).await?;
    assert_eq!(p_fun, me);
    let fun_caught = cx
        .call_fun_caught::<OwnedTerm>(&fun_err, (atom("f_async"),))
        .await?
        .expect_err("call_fun_caught throw");
    assert_eq!(fun_caught.class.as_str(), "throw");

    // `$gen_call`
    let call_val = cx
        .call(
            ProcessDest::from(srv),
            ReentCalc { n: 11 },
            Duration::from_secs(2),
        )
        .await?;

    // `sleep`
    cx.sleep(Duration::from_millis(5)).await?;

    // `pdict_get` / `pdict_put`: absent vs stored `undefined` + equal compound & fun keys
    let absent_before: Option<OwnedTerm> = cx.pdict_get(atom("undef_stored_key")).await?;
    let prev_u: Option<OwnedTerm> = cx
        .pdict_put(atom("undef_stored_key"), atom("undefined"))
        .await?;
    let present_undef: Option<Atom> = cx.pdict_get(atom("undef_stored_key")).await?;
    let undef_distinguished =
        absent_before.is_none() && prev_u.is_none() && present_undef == Some(atom("undefined"));

    let prev_comp: Option<i64> = cx.pdict_put(key_a, 555_i64).await?;
    let got_comp: Option<i64> = cx.pdict_get(key_b).await?;
    let comp_eq_ok = prev_comp.is_none() && got_comp == Some(555);

    let prev_fun_k: Option<i64> = cx.pdict_put(fun_ok.clone(), 777_i64).await?;
    let got_fun_k: Option<i64> = cx.pdict_get(fun_ok).await?;
    let fun_key_ok = prev_fun_k.is_none() && got_fun_k == Some(777);

    // `resource_owner` is accessible
    let _owner = cx.resource_owner();

    // synchronous `send` in FIFO order
    cx.send(
        ProcessDest::from(obs.clone()),
        (atom("sync_send"), atom("async"), 1_i64),
    )?;
    cx.send(
        ProcessDest::from(obs),
        (atom("sync_send"), atom("async"), 2_i64),
    )?;

    Ok((
        me,
        sum1,
        sum2,
        sum3,
        imp_val,
        fun_val + call_val,
        undef_distinguished,
        comp_eq_ok,
        fun_key_ok,
    ))
}

#[bif(
    module = "reent_conf_surface",
    name = "fiber_surface",
    schedule = "fiber"
)]
pub fn reent_conf_fiber_surface(
    cx: &mut BifFiberCtx<'_>,
    srv: Pid,
    fun_ok: OwnedTerm,
    fun_err: OwnedTerm,
    key_a: OwnedTerm,
    key_b: OwnedTerm,
    obs: Pid,
) -> Result<SurfaceTuple, BifCallError> {
    assert!(!cx.is_cancelled());
    let me = cx.pid();

    let (p1, sum1): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [10_i64, 5_i64])?;
    assert_eq!(p1, me);

    let (p2, sum2): (Pid, i64) = cx
        .apply_caught("reent_conf_beam", "add_with_self", [20_i64, 7_i64])?
        .expect("fiber apply_caught ok");
    assert_eq!(p2, me);
    let caught_err = cx
        .apply_caught::<OwnedTerm>("reent_conf_beam", "raise_deep", &[atom("f_caught")])?
        .expect_err("fiber apply_caught error");
    assert_eq!(caught_err.class.as_str(), "error");

    let mfa = Mfa::new(atom("reent_conf_beam"), atom("add_with_self"), 2);
    let (p3, sum3): (Pid, i64) = cx
        .apply_mfa_caught(&mfa, (30_i64, 3_i64))?
        .expect("fiber apply_mfa_caught ok");
    assert_eq!(p3, me);

    let (p_imp, imp_val) = reent_conf_imports::import_echo_fiber(cx, 7)?;
    assert_eq!(p_imp, me);

    let (p_fun, fun_val): (Pid, i64) = cx.call_fun(&fun_ok, (9_i64,))?;
    assert_eq!(p_fun, me);
    let fun_caught = cx
        .call_fun_caught::<OwnedTerm>(&fun_err, (atom("f_fiber"),))?
        .expect_err("fiber call_fun_caught throw");
    assert_eq!(fun_caught.class.as_str(), "throw");

    let call_val = cx.call(
        ProcessDest::from(srv),
        ReentCalc { n: 12 },
        Duration::from_secs(2),
    )?;
    cx.sleep(Duration::from_millis(5))?;

    let absent_before: Option<OwnedTerm> = cx.pdict_get(atom("undef_stored_key"))?;
    let prev_u: Option<OwnedTerm> = cx.pdict_put(atom("undef_stored_key"), atom("undefined"))?;
    let present_undef: Option<Atom> = cx.pdict_get(atom("undef_stored_key"))?;
    let undef_distinguished =
        absent_before.is_none() && prev_u.is_none() && present_undef == Some(atom("undefined"));

    let prev_comp: Option<i64> = cx.pdict_put(key_a, 556_i64)?;
    let got_comp: Option<i64> = cx.pdict_get(key_b)?;
    let comp_eq_ok = prev_comp.is_none() && got_comp == Some(556);

    let prev_fun_k: Option<i64> = cx.pdict_put(fun_ok.clone(), 778_i64)?;
    let got_fun_k: Option<i64> = cx.pdict_get(fun_ok)?;
    let fun_key_ok = prev_fun_k.is_none() && got_fun_k == Some(778);

    let _owner = cx.resource_owner();
    cx.send(
        ProcessDest::from(obs.clone()),
        (atom("sync_send"), atom("fiber"), 1_i64),
    )?;
    cx.send(
        ProcessDest::from(obs),
        (atom("sync_send"), atom("fiber"), 2_i64),
    )?;

    Ok((
        me,
        sum1,
        sum2,
        sum3,
        imp_val,
        fun_val + call_val,
        undef_distinguished,
        comp_eq_ok,
        fun_key_ok,
    ))
}

#[bif(
    module = "reent_conf_surface",
    name = "thread_surface",
    schedule = "thread"
)]
pub fn reent_conf_thread_surface(
    cx: &mut BifThreadCtx<'_>,
    srv: Pid,
    fun_ok: OwnedTerm,
    fun_err: OwnedTerm,
    key_a: OwnedTerm,
    key_b: OwnedTerm,
    obs: Pid,
) -> Result<SurfaceTuple, BifCallError> {
    assert!(!cx.is_cancelled());
    let me = cx.pid();

    let (p1, sum1): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [10_i64, 5_i64])?;
    assert_eq!(p1, me);

    let (p2, sum2): (Pid, i64) = cx
        .apply_caught("reent_conf_beam", "add_with_self", [20_i64, 7_i64])?
        .expect("thread apply_caught ok");
    assert_eq!(p2, me);
    let caught_err = cx
        .apply_caught::<OwnedTerm>("reent_conf_beam", "raise_deep", &[atom("t_caught")])?
        .expect_err("thread apply_caught error");
    assert_eq!(caught_err.class.as_str(), "error");

    let mfa = Mfa::new(atom("reent_conf_beam"), atom("add_with_self"), 2);
    let (p3, sum3): (Pid, i64) = cx
        .apply_mfa_caught(&mfa, (30_i64, 3_i64))?
        .expect("thread apply_mfa_caught ok");
    assert_eq!(p3, me);

    let (p_imp, imp_val) = reent_conf_imports::import_echo_blocking(cx, 7)?;
    assert_eq!(p_imp, me);

    let (p_fun, fun_val): (Pid, i64) = cx.call_fun(&fun_ok, (9_i64,))?;
    assert_eq!(p_fun, me);
    let fun_caught = cx
        .call_fun_caught::<OwnedTerm>(&fun_err, (atom("f_thread"),))?
        .expect_err("thread call_fun_caught throw");
    assert_eq!(fun_caught.class.as_str(), "throw");

    let call_val = cx.call(
        ProcessDest::from(srv),
        ReentCalc { n: 13 },
        Duration::from_secs(2),
    )?;
    cx.sleep(Duration::from_millis(5))?;

    let absent_before: Option<OwnedTerm> = cx.pdict_get(atom("undef_stored_key"))?;
    let prev_u: Option<OwnedTerm> = cx.pdict_put(atom("undef_stored_key"), atom("undefined"))?;
    let present_undef: Option<Atom> = cx.pdict_get(atom("undef_stored_key"))?;
    let undef_distinguished =
        absent_before.is_none() && prev_u.is_none() && present_undef == Some(atom("undefined"));

    let prev_comp: Option<i64> = cx.pdict_put(key_a, 557_i64)?;
    let got_comp: Option<i64> = cx.pdict_get(key_b)?;
    let comp_eq_ok = prev_comp.is_none() && got_comp == Some(557);

    let prev_fun_k: Option<i64> = cx.pdict_put(fun_ok.clone(), 779_i64)?;
    let got_fun_k: Option<i64> = cx.pdict_get(fun_ok)?;
    let fun_key_ok = prev_fun_k.is_none() && got_fun_k == Some(779);

    let _owner = cx.resource_owner();
    cx.send(
        ProcessDest::from(obs.clone()),
        (atom("sync_send"), atom("thread"), 1_i64),
    )?;
    cx.send(
        ProcessDest::from(obs),
        (atom("sync_send"), atom("thread"), 2_i64),
    )?;

    Ok((
        me,
        sum1,
        sum2,
        sum3,
        imp_val,
        fun_val + call_val,
        undef_distinguished,
        comp_eq_ok,
        fun_key_ok,
    ))
}

// --- Section 2b: RAII Drop guards, X2 verbatim (including `[]`), native errors & traces ---

struct DropCounterGuard(&'static AtomicUsize);
impl Drop for DropCounterGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

static RAII_DROP_ASYNC: AtomicUsize = AtomicUsize::new(0);
static RAII_DROP_FIBER: AtomicUsize = AtomicUsize::new(0);
static RAII_DROP_THREAD: AtomicUsize = AtomicUsize::new(0);

#[bif(module = "reent_conf_raii", name = "raii_async")]
pub async fn reent_conf_raii_async(
    cx: &mut BifAsyncCtx<'_>,
    tag: Atom,
) -> Result<OwnedTerm, BifCallError> {
    let _guard = DropCounterGuard(&RAII_DROP_ASYNC);
    let val: OwnedTerm = cx.apply("reent_conf_beam", "raise_deep", &[tag]).await?;
    Ok(val)
}

#[bif(module = "reent_conf_raii", name = "raii_fiber", schedule = "fiber")]
pub fn reent_conf_raii_fiber(
    cx: &mut BifFiberCtx<'_>,
    tag: Atom,
) -> Result<OwnedTerm, BifCallError> {
    let _guard = DropCounterGuard(&RAII_DROP_FIBER);
    let val: OwnedTerm = cx.apply("reent_conf_beam", "raise_deep", &[tag])?;
    Ok(val)
}

#[bif(module = "reent_conf_raii", name = "raii_thread", schedule = "thread")]
pub fn reent_conf_raii_thread(
    cx: &mut BifThreadCtx<'_>,
    tag: Atom,
) -> Result<OwnedTerm, BifCallError> {
    let _guard = DropCounterGuard(&RAII_DROP_THREAD);
    let val: OwnedTerm = cx.apply("reent_conf_beam", "raise_deep", &[tag])?;
    Ok(val)
}

#[bif(module = "reent_conf_raii", name = "empty_trace_async")]
pub async fn reent_conf_empty_trace_async(
    cx: &mut BifAsyncCtx<'_>,
) -> Result<OwnedTerm, BifCallError> {
    cx.apply("reent_conf_beam", "raise_empty_trace", &[atom("empty_a")])
        .await
}

#[bif(
    module = "reent_conf_raii",
    name = "empty_trace_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_empty_trace_fiber(cx: &mut BifFiberCtx<'_>) -> Result<OwnedTerm, BifCallError> {
    cx.apply("reent_conf_beam", "raise_empty_trace", &[atom("empty_f")])
}

#[bif(
    module = "reent_conf_raii",
    name = "empty_trace_thread",
    schedule = "thread"
)]
pub fn reent_conf_empty_trace_thread(cx: &mut BifThreadCtx<'_>) -> Result<OwnedTerm, BifCallError> {
    cx.apply("reent_conf_beam", "raise_empty_trace", &[atom("empty_t")])
}

#[bif(
    module = "reent_conf_err",
    name = "fail_bif_async",
    error_info = "reent_conf_err_info"
)]
pub async fn reent_conf_fail_bif_async(
    _cx: &mut BifAsyncCtx<'_>,
    _x: i64,
) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

#[bif(
    module = "reent_conf_err",
    name = "fail_bif_fiber",
    error_info = "reent_conf_err_info",
    schedule = "fiber"
)]
pub fn reent_conf_fail_bif_fiber(_cx: &mut BifFiberCtx<'_>, _x: i64) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

#[bif(
    module = "reent_conf_err",
    name = "fail_bif_thread",
    error_info = "reent_conf_err_info",
    schedule = "thread"
)]
pub fn reent_conf_fail_bif_thread(
    _cx: &mut BifThreadCtx<'_>,
    _x: i64,
) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

#[bif(
    module = "reent_conf_err",
    name = "fail_codec_async",
    error_info = "reent_conf_err_info"
)]
pub async fn reent_conf_fail_codec_async(
    _cx: &mut BifAsyncCtx<'_>,
    _x: i64,
) -> Result<i64, BifCallError> {
    Err(BifCallError::Decode(CoreDecodeError::WrongType {
        expected: "custom",
        actual: "other",
    }))
}

#[bif(
    module = "reent_conf_err",
    name = "fail_panic_async",
    error_info = "reent_conf_err_info"
)]
pub async fn reent_conf_fail_panic_async(_cx: &mut BifAsyncCtx<'_>, _x: i64) -> i64 {
    panic!("panic_from_async")
}

#[bif(
    module = "reent_conf_err",
    name = "fail_panic_fiber",
    error_info = "reent_conf_err_info",
    schedule = "fiber"
)]
pub fn reent_conf_fail_panic_fiber(_cx: &mut BifFiberCtx<'_>, _x: i64) -> i64 {
    panic!("panic_from_fiber")
}

#[bif(
    module = "reent_conf_err",
    name = "fail_panic_thread",
    error_info = "reent_conf_err_info",
    schedule = "thread"
)]
pub fn reent_conf_fail_panic_thread(_cx: &mut BifThreadCtx<'_>, _x: i64) -> i64 {
    panic!("panic_from_thread")
}

#[bif(
    module = "reent_conf_beam",
    name = "priv_err_stub_async",
    visibility = "private_nif"
)]
pub async fn reent_conf_priv_err_async(
    _cx: &mut BifAsyncCtx<'_>,
    _x: i64,
) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

#[bif(
    module = "reent_conf_beam",
    name = "priv_err_stub_fiber",
    visibility = "private_nif",
    schedule = "fiber"
)]
pub fn reent_conf_priv_err_fiber(_cx: &mut BifFiberCtx<'_>, _x: i64) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

#[bif(
    module = "reent_conf_beam",
    name = "priv_err_stub_thread",
    visibility = "private_nif",
    schedule = "thread"
)]
pub fn reent_conf_priv_err_thread(
    _cx: &mut BifThreadCtx<'_>,
    _x: i64,
) -> Result<i64, BifCallError> {
    Err(BifCallError::Bif(BifErr::BadArg))
}

// --- Section 2c: One-shot `BeamDecode` counter types & BIFs ---

macro_rules! define_counted_arg {
    ($ty:ident, $counter:ident) => {
        static $counter: AtomicUsize = AtomicUsize::new(0);
        pub struct $ty(pub i64);
        impl<'a> BeamDecode<'a> for $ty {
            fn decode_beam<'turn>(
                dec: &TurnDecoder<'a, 'turn>,
                word: BrandWord<'turn>,
            ) -> Result<Self, CoreDecodeError> {
                $counter.fetch_add(1, Ordering::SeqCst);
                i64::decode_beam(dec, word).map(Self)
            }
        }
    };
}

define_counted_arg!(CountedAsyncArg, DECODE_CNT_ASYNC);
define_counted_arg!(CountedFiberArg, DECODE_CNT_FIBER);
define_counted_arg!(CountedThreadArg, DECODE_CNT_THREAD);
define_counted_arg!(CountedSandboxArg, DECODE_CNT_SANDBOX);
define_counted_arg!(CountedGuardArg, DECODE_CNT_GUARD);
define_counted_arg!(CountedDepthArg, DECODE_CNT_DEPTH);
define_counted_arg!(CountedSatArg, DECODE_CNT_SAT);
define_counted_arg!(CountedBareArg, DECODE_CNT_BARE);

#[bif(module = "reent_conf_iso_probe", name = "async_plus1")]
pub async fn reent_conf_iso_probe_async(_cx: &mut BifAsyncCtx<'_>, x: i64) -> i64 {
    x + 1
}

#[bif(
    module = "reent_conf_iso_probe",
    name = "thread_plus1",
    schedule = "thread"
)]
pub fn reent_conf_iso_probe_thread(_cx: &mut BifThreadCtx<'_>, x: i64) -> i64 {
    x + 1
}

#[bif(module = "reent_conf_decode", name = "async_one_shot")]
pub async fn reent_conf_decode_async(_cx: &mut BifAsyncCtx<'_>, x: CountedAsyncArg) -> i64 {
    x.0 + 1
}

#[bif(
    module = "reent_conf_decode",
    name = "fiber_one_shot",
    schedule = "fiber"
)]
pub fn reent_conf_decode_fiber(_cx: &mut BifFiberCtx<'_>, x: CountedFiberArg) -> i64 {
    x.0 + 1
}

#[bif(
    module = "reent_conf_decode",
    name = "thread_one_shot",
    schedule = "thread"
)]
pub fn reent_conf_decode_thread(_cx: &mut BifThreadCtx<'_>, x: CountedThreadArg) -> i64 {
    x.0 + 1
}

#[bif(module = "reent_conf_decode", name = "sandbox_counted_async")]
pub async fn reent_conf_sandbox_counted_async(
    _cx: &mut BifAsyncCtx<'_>,
    x: CountedSandboxArg,
) -> i64 {
    x.0
}

#[bif(
    module = "reent_conf_decode",
    name = "sandbox_counted_thread",
    schedule = "thread"
)]
pub fn reent_conf_sandbox_counted_thread(_cx: &mut BifThreadCtx<'_>, x: CountedSandboxArg) -> i64 {
    x.0
}

#[bif(module = "reent_conf_decode", name = "guard_counted")]
pub async fn reent_conf_guard_counted(_cx: &mut BifAsyncCtx<'_>, x: CountedGuardArg) -> bool {
    x.0 > 0
}

#[bif(module = "reent_conf_decode", name = "bare_counted_async")]
pub async fn reent_conf_bare_counted_async(_cx: &mut BifAsyncCtx<'_>, x: CountedBareArg) -> i64 {
    x.0
}

#[bif(
    module = "reent_conf_decode",
    name = "bare_counted_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_bare_counted_fiber(_cx: &mut BifFiberCtx<'_>, x: CountedBareArg) -> i64 {
    x.0
}

#[bif(
    module = "reent_conf_decode",
    name = "bare_counted_thread",
    schedule = "thread"
)]
pub fn reent_conf_bare_counted_thread(_cx: &mut BifThreadCtx<'_>, x: CountedBareArg) -> i64 {
    x.0
}

// --- Section 3: All 6 call sites + native-only `error_handler:undefined_lambda/3` + bad tracers ---

#[bif(module = "reent_conf_sites_bif", name = "pub_async")]
pub async fn reent_conf_sites_pub_async(
    cx: &mut BifAsyncCtx<'_>,
    x: i64,
) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[x, 10_i64])
        .await?;
    Ok(v)
}

#[bif(
    module = "reent_conf_sites_bif",
    name = "pub_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_sites_pub_fiber(cx: &mut BifFiberCtx<'_>, x: i64) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [x, 20_i64])?;
    Ok(v)
}

#[bif(
    module = "reent_conf_sites_bif",
    name = "pub_thread",
    schedule = "thread"
)]
pub fn reent_conf_sites_pub_thread(cx: &mut BifThreadCtx<'_>, x: i64) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [x, 30_i64])?;
    Ok(v)
}

#[bif(
    module = "reent_conf_sites",
    name = "priv_async",
    visibility = "private_nif"
)]
pub async fn reent_conf_sites_priv_async(
    cx: &mut BifAsyncCtx<'_>,
    x: i64,
) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[x, 100_i64])
        .await?;
    Ok(v)
}

#[bif(
    module = "reent_conf_sites",
    name = "priv_fiber",
    visibility = "private_nif",
    schedule = "fiber"
)]
pub fn reent_conf_sites_priv_fiber(cx: &mut BifFiberCtx<'_>, x: i64) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [x, 200_i64])?;
    Ok(v)
}

#[bif(
    module = "reent_conf_sites",
    name = "priv_thread",
    visibility = "private_nif",
    schedule = "thread"
)]
pub fn reent_conf_sites_priv_thread(
    cx: &mut BifThreadCtx<'_>,
    x: i64,
) -> Result<i64, BifCallError> {
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [x, 300_i64])?;
    Ok(v)
}

/// Native-only custom `error_handler:undefined_lambda/3` (zero `.beam` loaded for this module!).
#[bif(module = "reent_conf_err_handler", name = "undefined_lambda")]
pub async fn reent_conf_undef_lambda_handler(
    cx: &mut BifAsyncCtx<'_>,
    mod_name: Atom,
    _fun: OwnedTerm,
    args: Vec<i64>,
) -> Result<(Atom, Atom, i64), BifCallError> {
    let sum: i64 = args.iter().sum();
    let (_p, bumped): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[sum, 1000_i64])
        .await?;
    Ok((atom("handled_undef_lambda"), mod_name, bumped))
}

#[bif(
    module = "reent_conf_bad_tracer",
    name = "enabled",
    visibility = "private_nif"
)]
pub async fn reent_conf_bad_tracer_enabled(
    _cx: &mut BifAsyncCtx<'_>,
    _tag: OwnedTerm,
    _state: OwnedTerm,
    _tracee: OwnedTerm,
) -> Atom {
    atom("trace")
}

#[bif(
    module = "reent_conf_bad_tracer",
    name = "trace",
    visibility = "private_nif"
)]
pub async fn reent_conf_bad_tracer_trace(
    _cx: &mut BifAsyncCtx<'_>,
    _tag: OwnedTerm,
    _state: OwnedTerm,
    _tracee: OwnedTerm,
    _msg: OwnedTerm,
    _opts: OwnedTerm,
) -> Atom {
    atom("ok")
}

#[bif(
    module = "reent_conf_bad_family_tracer",
    name = "enabled",
    visibility = "private_nif"
)]
pub fn reent_conf_bad_family_enabled(
    _tag: OwnedTerm,
    _state: OwnedTerm,
    _tracee: OwnedTerm,
) -> Atom {
    atom("trace")
}

#[bif(
    module = "reent_conf_bad_family_tracer",
    name = "trace",
    visibility = "private_nif"
)]
pub fn reent_conf_bad_family_trace(
    _tag: OwnedTerm,
    _state: OwnedTerm,
    _tracee: OwnedTerm,
    _msg: OwnedTerm,
    _opts: OwnedTerm,
) -> Atom {
    atom("ok")
}

#[bif(
    module = "reent_conf_bad_family_tracer",
    name = "enabled_send",
    visibility = "private_nif"
)]
pub async fn reent_conf_bad_family_enabled_send(
    _cx: &mut BifAsyncCtx<'_>,
    _tag: OwnedTerm,
    _state: OwnedTerm,
    _tracee: OwnedTerm,
) -> Atom {
    atom("trace")
}

// --- Section 5: Deep nesting & `MAX_ACTIVATION_DEPTH = 64` ---

#[bif(module = "reent_conf_nest", name = "nest_async")]
pub async fn reent_conf_nest_async(
    cx: &mut BifAsyncCtx<'_>,
    expected_pid: Pid,
) -> Result<NestInnerOut, BifCallError> {
    assert_eq!(cx.pid(), expected_pid);
    let mut trace: Vec<Atom> = cx.pdict_get(atom("nest_trace")).await?.unwrap_or_default();
    trace.insert(0, atom("async1"));
    let _: Option<OwnedTerm> = cx.pdict_put(atom("nest_trace"), trace).await?;
    cx.apply("reent_conf_beam", "nest_mid1", &[] as &[i64])
        .await
}

#[bif(module = "reent_conf_nest", name = "nest_fiber", schedule = "fiber")]
pub fn reent_conf_nest_fiber(
    cx: &mut BifFiberCtx<'_>,
    expected_pid: Pid,
) -> Result<NestInnerOut, BifCallError> {
    assert_eq!(cx.pid(), expected_pid);
    let mut trace: Vec<Atom> = cx.pdict_get(atom("nest_trace"))?.unwrap_or_default();
    trace.insert(0, atom("fiber2"));
    let _: Option<OwnedTerm> = cx.pdict_put(atom("nest_trace"), trace)?;
    cx.apply("reent_conf_beam", "nest_mid2", &[] as &[i64])
}

#[bif(module = "reent_conf_nest", name = "nest_thread", schedule = "thread")]
pub fn reent_conf_nest_thread(
    cx: &mut BifThreadCtx<'_>,
    expected_pid: Pid,
) -> Result<NestInnerOut, BifCallError> {
    assert_eq!(cx.pid(), expected_pid);
    let mut trace: Vec<Atom> = cx.pdict_get(atom("nest_trace"))?.unwrap_or_default();
    trace.insert(0, atom("thread3"));
    let _: Option<OwnedTerm> = cx.pdict_put(atom("nest_trace"), trace)?;
    cx.apply("reent_conf_beam", "nest_leaf", &[] as &[i64])
}

#[bif(module = "reent_conf_depth", name = "hop_async")]
pub async fn reent_conf_depth_hop_async(
    cx: &mut BifAsyncCtx<'_>,
    rem: CountedDepthArg,
) -> Result<Atom, BifCallError> {
    if rem.0 == 0 {
        return Ok(atom("reached_native_bottom"));
    }
    cx.apply(
        "reent_conf_beam",
        "depth_probe",
        &[
            OwnedTerm::from_atom(atom("async")),
            OwnedTerm::from_i64(rem.0 - 1),
        ],
    )
    .await
}

#[bif(module = "reent_conf_depth", name = "hop_fiber", schedule = "fiber")]
pub fn reent_conf_depth_hop_fiber(
    cx: &mut BifFiberCtx<'_>,
    rem: CountedDepthArg,
) -> Result<Atom, BifCallError> {
    if rem.0 == 0 {
        return Ok(atom("reached_native_bottom"));
    }
    cx.apply(
        "reent_conf_beam",
        "depth_probe",
        &[
            OwnedTerm::from_atom(atom("fiber")),
            OwnedTerm::from_i64(rem.0 - 1),
        ],
    )
}

// --- Section 6: `ThreadTierPool` saturation & post-decode quota refusal ---

static SAT_ENTERED: AtomicUsize = AtomicUsize::new(0);
static SAT_RELEASE: OnceLock<Arc<(Mutex<bool>, Condvar)>> = OnceLock::new();

fn sat_gate() -> &'static Arc<(Mutex<bool>, Condvar)> {
    SAT_RELEASE.get_or_init(|| Arc::new((Mutex::new(false), Condvar::new())))
}

#[bif(module = "reent_conf_sat", name = "block_thread", schedule = "thread")]
pub fn reent_conf_sat_block_thread(cx: &mut BifThreadCtx<'_>, id: i64) -> i64 {
    SAT_ENTERED.fetch_add(1, Ordering::SeqCst);
    let gate = sat_gate();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut released = lock_unpoisoned(&gate.0);
    while !*released && !cx.is_cancelled() && Instant::now() < deadline {
        let (next, _) = gate
            .1
            .wait_timeout(released, Duration::from_millis(20))
            .unwrap_or_else(PoisonError::into_inner);
        released = next;
    }
    id + 10
}

#[bif(
    module = "reent_conf_sat",
    name = "counted_thread",
    schedule = "thread"
)]
pub fn reent_conf_sat_counted_thread(_cx: &mut BifThreadCtx<'_>, x: CountedSatArg) -> i64 {
    x.0 + 100
}

#[bif(module = "reent_conf_quota", name = "big_return_async")]
pub async fn reent_conf_quota_big_return_async(_cx: &mut BifAsyncCtx<'_>, bytes: i64) -> Bytes {
    Bytes::from(vec![0xCD_u8; bytes.max(0) as usize])
}

#[bif(
    module = "reent_conf_quota",
    name = "thread_check_quota_and_alloc",
    schedule = "thread"
)]
pub fn reent_conf_quota_thread_alloc(
    _cx: &mut BifThreadCtx<'_>,
    bytes: i64,
) -> Result<(bool, Bytes), BifCallError> {
    let active = dreamvm_core_heap::quota::has_active_isolate_quota();
    Ok((active, Bytes::from(vec![0xAB_u8; bytes.max(0) as usize])))
}

#[bif(
    module = "reent_conf_quota",
    name = "fiber_nested_quota",
    schedule = "fiber"
)]
pub fn reent_conf_quota_fiber_nested(
    cx: &mut BifFiberCtx<'_>,
    depth: i64,
) -> Result<i64, BifCallError> {
    if depth <= 1 {
        return Ok(1);
    }
    let child: i64 = cx.apply("reent_conf_quota", "fiber_nested_quota", [depth - 1])?;
    Ok(child + 1)
}

#[bif(module = "reent_conf_quota", name = "pure_script_ops")]
pub async fn reent_conf_pure_script_ops(
    cx: &mut BifAsyncCtx<'_>,
    op: Atom,
    target: Pid,
) -> Result<Atom, BifCallError> {
    match op.as_str() {
        "send" => {
            cx.send(ProcessDest::from(target), atom("hi"))?;
            Ok(atom("sent"))
        }
        "call" => {
            let _: i64 = cx
                .call(
                    ProcessDest::from(target),
                    ReentCalc { n: 1 },
                    Duration::from_millis(500),
                )
                .await?;
            Ok(atom("called"))
        }
        "pdict_get" => {
            let _: Option<OwnedTerm> = cx.pdict_get(atom("k")).await?;
            Ok(atom("got"))
        }
        "pdict_put" => {
            let _: Option<OwnedTerm> = cx.pdict_put(atom("k"), 1_i64).await?;
            Ok(atom("put"))
        }
        _ => Ok(atom("noop")),
    }
}

// --- Section 7: Mailbox & `receive` `save_cursor` preservation ---

#[bif(module = "reent_conf_recv", name = "recv_park_async")]
pub async fn reent_conf_recv_park_async(
    cx: &mut BifAsyncCtx<'_>,
    srv: Pid,
    obs: Pid,
) -> Result<i64, BifCallError> {
    cx.send(ProcessDest::from(obs), atom("parked_in_bif"))?;
    cx.sleep(Duration::from_millis(20)).await?;
    let (_p, a): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[5_i64, 6_i64])
        .await?;
    let b = cx
        .call(
            ProcessDest::from(srv),
            ReentCalc { n: 7 },
            Duration::from_secs(2),
        )
        .await?;
    Ok(a + b)
}

#[bif(
    module = "reent_conf_recv",
    name = "recv_park_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_recv_park_fiber(
    cx: &mut BifFiberCtx<'_>,
    srv: Pid,
    obs: Pid,
) -> Result<i64, BifCallError> {
    cx.send(ProcessDest::from(obs), atom("parked_in_bif"))?;
    cx.sleep(Duration::from_millis(20))?;
    let (_p, a): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [5_i64, 6_i64])?;
    let b = cx.call(
        ProcessDest::from(srv),
        ReentCalc { n: 8 },
        Duration::from_secs(2),
    )?;
    Ok(a + b)
}

#[bif(
    module = "reent_conf_recv",
    name = "recv_park_thread",
    schedule = "thread"
)]
pub fn reent_conf_recv_park_thread(
    cx: &mut BifThreadCtx<'_>,
    srv: Pid,
    obs: Pid,
) -> Result<i64, BifCallError> {
    cx.send(ProcessDest::from(obs), atom("parked_in_bif"))?;
    cx.sleep(Duration::from_millis(20))?;
    let (_p, a): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [5_i64, 6_i64])?;
    let b = cx.call(
        ProcessDest::from(srv),
        ReentCalc { n: 9 },
        Duration::from_secs(2),
    )?;
    Ok(a + b)
}

#[bif(module = "reent_conf_recv", name = "pre_rm_park_async")]
pub async fn reent_conf_pre_rm_park_async(cx: &mut BifAsyncCtx<'_>) -> Result<Atom, BifCallError> {
    cx.sleep(Duration::from_millis(5)).await?;
    let (_p, v): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[1_i64, 2_i64])
        .await?;
    assert_eq!(v, 3);
    Ok(atom("ok"))
}

#[bif(
    module = "reent_conf_recv",
    name = "pre_rm_park_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_pre_rm_park_fiber(cx: &mut BifFiberCtx<'_>) -> Result<Atom, BifCallError> {
    cx.sleep(Duration::from_millis(5))?;
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [1_i64, 2_i64])?;
    assert_eq!(v, 3);
    Ok(atom("ok"))
}

#[bif(
    module = "reent_conf_recv",
    name = "pre_rm_park_thread",
    schedule = "thread"
)]
pub fn reent_conf_pre_rm_park_thread(cx: &mut BifThreadCtx<'_>) -> Result<Atom, BifCallError> {
    cx.sleep(Duration::from_millis(5))?;
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [1_i64, 2_i64])?;
    assert_eq!(v, 3);
    Ok(atom("ok"))
}

// --- Section 8: `$gen_call` parity & spurious sleep wake BIFs ---

#[bif(module = "reent_conf_call", name = "call_async")]
pub async fn reent_conf_call_async(
    cx: &mut BifAsyncCtx<'_>,
    srv: Pid,
    n: i64,
) -> Result<i64, BifCallError> {
    cx.call(
        ProcessDest::from(srv),
        ReentCalc { n },
        Duration::from_secs(2),
    )
    .await
}

#[bif(module = "reent_conf_call", name = "call_fiber", schedule = "fiber")]
pub fn reent_conf_call_fiber(
    cx: &mut BifFiberCtx<'_>,
    srv: Pid,
    n: i64,
) -> Result<i64, BifCallError> {
    cx.call(
        ProcessDest::from(srv),
        ReentCalc { n },
        Duration::from_secs(2),
    )
}

#[bif(module = "reent_conf_call", name = "call_thread", schedule = "thread")]
pub fn reent_conf_call_thread(
    cx: &mut BifThreadCtx<'_>,
    srv: Pid,
    n: i64,
) -> Result<i64, BifCallError> {
    cx.call(
        ProcessDest::from(srv),
        ReentCalc { n },
        Duration::from_secs(2),
    )
}

#[bif(module = "reent_conf_sleep", name = "sleep50_async")]
pub async fn reent_conf_sleep50_async(cx: &mut BifAsyncCtx<'_>) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_millis(50)).await?;
    Ok(501)
}

#[bif(
    module = "reent_conf_sleep",
    name = "sleep50_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_sleep50_fiber(cx: &mut BifFiberCtx<'_>) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_millis(50))?;
    Ok(502)
}

// --- Section 9: `hibernate/0` and `hibernate/3` BIFs ---

static HIB3_DROPS_ASYNC: AtomicUsize = AtomicUsize::new(0);
static HIB3_DROPS_FIBER: AtomicUsize = AtomicUsize::new(0);
static HIB3_DROPS_THREAD: AtomicUsize = AtomicUsize::new(0);
static HIB3_THREAD_CANCELLED: AtomicBool = AtomicBool::new(false);

#[bif(module = "reent_conf_hib", name = "hib0_async")]
pub async fn reent_conf_hib0_async(
    cx: &mut BifAsyncCtx<'_>,
    obs: Pid,
) -> Result<i64, BifCallError> {
    let v: i64 = cx.apply("reent_conf_beam", "hib0_child", &[obs]).await?;
    Ok(v + 1)
}

#[bif(module = "reent_conf_hib", name = "hib0_fiber", schedule = "fiber")]
pub fn reent_conf_hib0_fiber(cx: &mut BifFiberCtx<'_>, obs: Pid) -> Result<i64, BifCallError> {
    let v: i64 = cx.apply("reent_conf_beam", "hib0_child", &[obs])?;
    Ok(v + 2)
}

#[bif(module = "reent_conf_hib", name = "hib0_thread", schedule = "thread")]
pub fn reent_conf_hib0_thread(cx: &mut BifThreadCtx<'_>, obs: Pid) -> Result<i64, BifCallError> {
    let v: i64 = cx.apply("reent_conf_beam", "hib0_child", &[obs])?;
    Ok(v + 3)
}

#[bif(module = "reent_conf_hib", name = "hib3_async")]
pub async fn reent_conf_hib3_async(
    cx: &mut BifAsyncCtx<'_>,
    obs: Pid,
    tag: Atom,
) -> Result<Atom, BifCallError> {
    let _g = DropCounterGuard(&HIB3_DROPS_ASYNC);
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("hib3_child"), 2);
    match cx.apply_mfa_caught::<Atom>(&mfa, (obs, tag)).await? {
        Ok(v) => Ok(v),
        Err(raised) => Err(raised.into()),
    }
}

#[bif(module = "reent_conf_hib", name = "hib3_fiber", schedule = "fiber")]
pub fn reent_conf_hib3_fiber(
    cx: &mut BifFiberCtx<'_>,
    obs: Pid,
    tag: Atom,
) -> Result<Atom, BifCallError> {
    let _g = DropCounterGuard(&HIB3_DROPS_FIBER);
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("hib3_child"), 2);
    match cx.apply_mfa_caught::<Atom>(&mfa, (obs, tag))? {
        Ok(v) => Ok(v),
        Err(raised) => Err(raised.into()),
    }
}

#[bif(module = "reent_conf_hib", name = "hib3_thread", schedule = "thread")]
pub fn reent_conf_hib3_thread(
    cx: &mut BifThreadCtx<'_>,
    obs: Pid,
    tag: Atom,
) -> Result<Atom, BifCallError> {
    let _g = DropCounterGuard(&HIB3_DROPS_THREAD);
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("hib3_child"), 2);
    let res = cx.apply_mfa_caught::<Atom>(&mfa, (obs, tag));
    if matches!(res, Err(BifCallError::Cancelled)) || cx.is_cancelled() {
        HIB3_THREAD_CANCELLED.store(true, Ordering::SeqCst);
    }
    match res? {
        Ok(v) => Ok(v),
        Err(raised) => Err(raised.into()),
    }
}

#[bif(module = "reent_conf_hib", name = "hib3_invalid_async")]
pub async fn reent_conf_hib3_invalid_async(
    cx: &mut BifAsyncCtx<'_>,
    kind: Atom,
) -> Result<Atom, BifCallError> {
    cx.apply("reent_conf_beam", "hib3_invalid_child", &[kind])
        .await
}

// --- Section 10: Single-deadline shutdown wedged `Thread` BIFs ---

static WEDGE_VM_ENTERED: AtomicBool = AtomicBool::new(false);
static WEDGE_VM_FINISHED: AtomicBool = AtomicBool::new(false);

#[bif(
    module = "reent_conf_wedge",
    name = "wedged_vm_thread",
    schedule = "thread"
)]
pub fn reent_conf_wedged_vm_thread(_cx: &mut BifThreadCtx<'_>) -> Atom {
    WEDGE_VM_ENTERED.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(600));
    WEDGE_VM_FINISHED.store(true, Ordering::SeqCst);
    atom("done")
}

static WEDGE_ISO_ENTERED: AtomicBool = AtomicBool::new(false);
static WEDGE_ISO_FINISHED: AtomicBool = AtomicBool::new(false);

#[bif(
    module = "reent_conf_wedge",
    name = "wedged_iso_thread",
    schedule = "thread"
)]
pub fn reent_conf_wedged_iso_thread(_cx: &mut BifThreadCtx<'_>) -> Atom {
    WEDGE_ISO_ENTERED.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(600));
    WEDGE_ISO_FINISHED.store(true, Ordering::SeqCst);
    atom("done")
}

// --- Section 11: `ScriptSandbox` virtual-clock sleep & external wait ---

#[bif(module = "reent_conf_script", name = "sleep60_async")]
pub async fn reent_conf_script_sleep60_async(
    cx: &mut BifAsyncCtx<'_>,
) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_secs(60)).await?;
    Ok(101)
}

#[bif(
    module = "reent_conf_script",
    name = "sleep60_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_script_sleep60_fiber(cx: &mut BifFiberCtx<'_>) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_secs(60))?;
    Ok(202)
}

const STALLED_CALL_TIMEOUT: Duration = Duration::from_millis(10);

/// A [`ReentCalc`] whose encoding stalls the host for longer than the call's timeout.
struct StalledCalc(i64);

impl Encode for StalledCalc {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        std::thread::sleep(STALLED_CALL_TIMEOUT * 4);
        ReentCalc { n: self.0 }.encode_beam(sink)
    }
}

impl Request for StalledCalc {
    type Reply = i64;
}

#[bif(module = "reent_conf_script", name = "stalled_call_async")]
pub async fn reent_conf_script_stalled_call_async(
    cx: &mut BifAsyncCtx<'_>,
    srv: Pid,
) -> Result<i64, BifCallError> {
    cx.call(ProcessDest::from(srv), StalledCalc(1), STALLED_CALL_TIMEOUT)
        .await
}

#[bif(
    module = "reent_conf_script",
    name = "stalled_call_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_script_stalled_call_fiber(
    cx: &mut BifFiberCtx<'_>,
    srv: Pid,
) -> Result<i64, BifCallError> {
    cx.call(ProcessDest::from(srv), StalledCalc(2), STALLED_CALL_TIMEOUT)
}

#[bif(module = "reent_conf_script", name = "pending_external_async")]
pub async fn reent_conf_script_pending_async(
    _cx: &mut BifAsyncCtx<'_>,
) -> Result<i64, BifCallError> {
    std::future::pending::<()>().await;
    Ok(0)
}

#[bif(
    module = "reent_conf_script",
    name = "thread_rejected",
    schedule = "thread"
)]
pub fn reent_conf_script_thread_rejected(_cx: &mut BifThreadCtx<'_>) -> i64 {
    303
}

// --- Section 12: `on_owner_down`, `+D` debugger, quiescence, & snapshot rejection ---

struct OwnedLease(Arc<AtomicUsize>);
static OWNED_LEASE_LIVE: AtomicUsize = AtomicUsize::new(0);

impl NifResource for OwnedLease {
    const RESOURCE_NAME: &'static str = "reentrant_bif_conformance::owned_lease";
    fn live_count() -> &'static AtomicUsize {
        &OWNED_LEASE_LIVE
    }
}

impl CoreOnOwnerDown for OwnedLease {
    fn on_owner_down(&self, _owner: Pid) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct OwnerStash {
    counter: Arc<AtomicUsize>,
    held: Vec<Resource<OwnedLease>>,
}

static OWNER_STASH: OnceLock<Mutex<Option<OwnerStash>>> = OnceLock::new();

fn owner_stash() -> &'static Mutex<Option<OwnerStash>> {
    OWNER_STASH.get_or_init(|| Mutex::new(None))
}

fn stash_owned_lease(owner: &dreamvm_resources::ResourceOwner) -> Result<Atom, BifCallError> {
    let mut guard = lock_unpoisoned(owner_stash());
    let stash = guard.as_mut().expect("owner stash initialized");
    let res = Resource::new_owned(OwnedLease(Arc::clone(&stash.counter)), owner)
        .map_err(|_| BifCallError::Bif(BifErr::BadArg))?;
    stash.held.push(res);
    Ok(atom("ok"))
}

#[bif(module = "reent_conf_owner", name = "alloc_async")]
pub async fn reent_conf_owner_alloc_async(cx: &mut BifAsyncCtx<'_>) -> Result<Atom, BifCallError> {
    stash_owned_lease(cx.resource_owner())
}

#[bif(module = "reent_conf_owner", name = "alloc_fiber", schedule = "fiber")]
pub fn reent_conf_owner_alloc_fiber(cx: &mut BifFiberCtx<'_>) -> Result<Atom, BifCallError> {
    stash_owned_lease(cx.resource_owner())
}

#[bif(
    module = "reent_conf_owner",
    name = "alloc_thread",
    schedule = "thread"
)]
pub fn reent_conf_owner_alloc_thread(cx: &mut BifThreadCtx<'_>) -> Result<Atom, BifCallError> {
    stash_owned_lease(cx.resource_owner())
}

#[bif(module = "reent_conf_dbg", name = "dbg_async")]
pub async fn reent_conf_dbg_async(
    cx: &mut BifAsyncCtx<'_>,
    notify: Pid,
) -> Result<i64, BifCallError> {
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("inner_dbg_park"), 2);
    let (_tag, val): (Atom, i64) = cx
        .apply_mfa_caught(&mfa, (notify, 11_i64))
        .await?
        .expect("dbg_async inner");
    Ok(val)
}

#[bif(module = "reent_conf_dbg", name = "dbg_fiber", schedule = "fiber")]
pub fn reent_conf_dbg_fiber(cx: &mut BifFiberCtx<'_>, notify: Pid) -> Result<i64, BifCallError> {
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("inner_dbg_park"), 2);
    let (_tag, val): (Atom, i64) = cx
        .apply_mfa_caught(&mfa, (notify, 22_i64))?
        .expect("dbg_fiber inner");
    Ok(val)
}

#[bif(module = "reent_conf_dbg", name = "dbg_thread", schedule = "thread")]
pub fn reent_conf_dbg_thread(cx: &mut BifThreadCtx<'_>, notify: Pid) -> Result<i64, BifCallError> {
    let mfa = Mfa::new(atom("reent_conf_beam"), atom("inner_dbg_park"), 2);
    let (_tag, val): (Atom, i64) = cx
        .apply_mfa_caught(&mfa, (notify, 33_i64))?
        .expect("dbg_thread inner");
    Ok(val)
}

#[bif(module = "reent_conf_quiesce", name = "quiesce_async")]
pub async fn reent_conf_quiesce_async(
    cx: &mut BifAsyncCtx<'_>,
    x: i64,
) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_millis(5)).await?;
    let (_p, v): (Pid, i64) = cx
        .apply("reent_conf_beam", "add_with_self", &[x, 22_i64])
        .await?;
    Ok(v)
}

#[bif(
    module = "reent_conf_quiesce",
    name = "quiesce_fiber",
    schedule = "fiber"
)]
pub fn reent_conf_quiesce_fiber(cx: &mut BifFiberCtx<'_>, x: i64) -> Result<i64, BifCallError> {
    cx.sleep(Duration::from_millis(5))?;
    let (_p, v): (Pid, i64) = cx.apply("reent_conf_beam", "add_with_self", [x, 23_i64])?;
    Ok(v)
}

#[bif(module = "reent_conf_snap", name = "park_inside_beam")]
pub async fn reent_conf_snap_park(cx: &mut BifAsyncCtx<'_>) -> Result<Atom, BifCallError> {
    cx.apply("reent_conf_beam", "wait_stop_only", &[] as &[i64])
        .await
}

// ============================================================================
// TEST 1: Layout Proofs
// ============================================================================

#[test]
fn test_01_layout_proofs() {
    assert_eq!(core::mem::size_of::<ActorHot>(), 128);
    assert!(core::mem::size_of::<ActorColdExec>() <= 512);
    assert_eq!(core::mem::size_of::<TurnOutcome>(), 16);
    assert_eq!(core::mem::size_of::<BifRet<'static>>(), 8);
    assert_send::<BifAsyncCtx<'_>>();
}

// ============================================================================
// TEST 2a: All 3 Execution Models Full Surface (`Async`, `Fiber`, `Thread`)
// ============================================================================

#[tokio::test]
async fn test_02a_all_three_models_full_surface() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    node.with_process(async |proc| {
        let obs = proc.pid();
        let srv: Pid = proc
            .apply(
                "erlang",
                "spawn",
                &[
                    proc.node().encode_term(&atom("reent_conf_beam")).unwrap(),
                    proc.node().encode_term(&atom("gen_server_alias")).unwrap(),
                    proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                ],
            )
            .await
            .expect("spawn alias server");

        for (mode, expected_call_offset, expected_comp, expected_fun) in [
            ("async", 111_i64, 555_i64, 777_i64),
            ("fiber", 112_i64, 556_i64, 778_i64),
            ("thread", 113_i64, 557_i64, 779_i64),
        ] {
            let (inner, comp_from_erl, fun_from_erl, undef_from_erl): SurfaceCaseOut = proc
                .apply(
                    "reent_conf_beam",
                    "run_surface_case",
                    &[
                        proc.node().encode_term(&atom(mode)).unwrap(),
                        proc.node().encode_term(&srv).unwrap(),
                        proc.node().encode_term(&obs).unwrap(),
                        proc.node().encode_term(&42_i64).unwrap(),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("run_surface_case({mode}) failed: {e:?}"));

            let (me, s1, s2, s3, imp, fun_plus_call, undef_ok, comp_ok, fun_ok) = inner;
            assert_eq!(me, obs, "{mode}: cx.pid() must match caller Pid");
            assert_eq!(
                (s1, s2, s3, imp),
                (15, 27, 33, 70),
                "{mode}: apply/import sums"
            );
            assert_eq!(
                fun_plus_call,
                27 + expected_call_offset,
                "{mode}: call_fun + call"
            );
            assert!(
                undef_ok,
                "{mode}: pdict must distinguish absent vs stored undefined"
            );
            assert!(comp_ok, "{mode}: pdict equal compound keys must match");
            assert!(fun_ok, "{mode}: pdict equal fun keys must match");
            assert_eq!(comp_from_erl, expected_comp);
            assert_eq!(fun_from_erl, expected_fun);
            assert_eq!(undef_from_erl, atom("undefined"));

            // Clear `undef_stored_key` between modes so each starts absent.
            let _: OwnedTerm = proc
                .apply("erlang", "erase", &[atom("undef_stored_key")])
                .await
                .expect("erase");
            let _: OwnedTerm = proc
                .apply("erlang", "erase", &[] as &[i64])
                .await
                .expect("erase all");

            // Verify FIFO delivery of the two synchronous `cx.send` messages!
            let m1: (Atom, Atom, i64) = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{mode}: expected sync_send #1, got {other:?}"),
            };
            let m2: (Atom, Atom, i64) = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{mode}: expected sync_send #2, got {other:?}"),
            };
            assert_eq!(m1, (atom("sync_send"), atom(mode), 1));
            assert_eq!(m2, (atom("sync_send"), atom(mode), 2));
        }

        proc.send(ProcessDest::from(srv), atom("stop")).unwrap();
    })
    .await
    .expect("with_process surface");

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}

// ============================================================================
// TEST 2b: `BeamRaised` RAII Drop, Verbatim `X2` (incl. `[]`), Native Frames & Traces
// ============================================================================

#[tokio::test]
async fn test_02b_raised_raii_drop_x2_verbatim_and_native_frames_traces() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    RAII_DROP_ASYNC.store(0, Ordering::SeqCst);
    RAII_DROP_FIBER.store(0, Ordering::SeqCst);
    RAII_DROP_THREAD.store(0, Ordering::SeqCst);

    node.with_process(async |proc| {
        // 1. `BifCallError::Raised(BeamRaised)` via `?` runs RAII Drop guards & preserves `X2`!
        for (mode, counter, tag) in [
            ("async", &RAII_DROP_ASYNC, "t_a"),
            ("fiber", &RAII_DROP_FIBER, "t_f"),
            ("thread", &RAII_DROP_THREAD, "t_t"),
        ] {
            let (class, reason, mfas): RaiiCaseOut = proc
                .apply(
                    "reent_conf_beam",
                    "run_raii_case",
                    &[atom(mode), atom(tag)],
                )
                .await
                .expect("run_raii_case");
            assert_eq!(class, atom("error"));
            assert_eq!(reason, (atom("deep_boom"), atom(tag)));
            assert_eq!(
                counter.load(Ordering::SeqCst),
                1,
                "{mode}: RAII Drop guard must run exactly once on `?` unwind"
            );
            let mf_pairs: Vec<(Atom, Atom)> =
                mfas.iter().map(|(m, f, _)| (m.clone(), f.clone())).collect();
            assert_eq!(
                mf_pairs,
                vec![
                    (atom("reent_conf_beam"), atom("raise_deep_leaf")),
                    (atom("dreamvm_boundary"), atom("bif")),
                    (atom("reent_conf_beam"), atom("run_raii_case")),
                    (atom("dreamvm_boundary"), atom("import")),
                ],
                "{mode}: full symbolic X2 trace must be preserved verbatim: {mfas:?}"
            );

            // Empty `[]` stacktrace preserved verbatim!
            let (e_class, e_reason, e_stack): (Atom, (Atom, Atom), Vec<OwnedTerm>) = proc
                .apply("reent_conf_beam", "run_empty_trace_case", &[atom(mode)])
                .await
                .expect("run_empty_trace_case");
            assert_eq!(e_class, atom("error"));
            assert_eq!(e_reason.0, atom("empty_boom"));
            let expected_empty_tag = match mode {
                "async" => "empty_a",
                "fiber" => "empty_f",
                "thread" => "empty_t",
                other => panic!("unexpected mode {other}"),
            };
            assert_eq!(
                e_reason.1,
                atom(expected_empty_tag),
                "{mode}: unexpected empty-trace reason tag {:?}",
                e_reason.1
            );
            assert!(
                e_stack.is_empty(),
                "{mode}: empty X2 stacktrace [] must be preserved verbatim, got {e_stack:?}"
            );
        }

        // 2. Native-origin `ExportBif` (`error_info`), `Codec`, and `{rust_panic, MsgBin}` + `exception_from`!
        for (kind, expected_fn, expected_reason_atom, expected_panic_str) in [
            ("bif_async", "fail_bif_async", Some("badarg"), None),
            ("bif_fiber", "fail_bif_fiber", Some("badarg"), None),
            ("bif_thread", "fail_bif_thread", Some("badarg"), None),
            ("codec_async", "fail_codec_async", Some("badarg"), None),
            ("panic_async", "fail_panic_async", None, Some("panic_from_async")),
            ("panic_fiber", "fail_panic_fiber", None, Some("panic_from_fiber")),
            ("panic_thread", "fail_panic_thread", None, Some("panic_from_thread")),
        ] {
            let ((class, reason, stack), traces): (
                (Atom, OwnedTerm, Vec<OwnedTerm>),
                Vec<OwnedTerm>,
            ) = proc
                .apply(
                    "reent_conf_beam",
                    "catch_trace_export",
                    &[
                        proc.node().encode_term(&atom(kind)).unwrap(),
                        proc.node().encode_term(&42_i64).unwrap(),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("catch_trace_export({kind}): {e:?}"));

            assert_eq!(class, atom("error"), "{kind}: class must be error");
            if let Some(atom_str) = expected_reason_atom {
                assert_eq!(reason.as_atom(), Some(atom(atom_str)), "{kind}: reason");
            }
            if let Some(p_msg) = expected_panic_str {
                let (tag, bin): (Atom, Bytes) = reason
                    .decode()
                    .unwrap_or_else(|e| panic!("{kind}: expected {{rust_panic, Bin}}: {e:?}"));
                assert_eq!(tag, atom("rust_panic"));
                assert_eq!(std::str::from_utf8(bin.as_slice()).unwrap(), p_msg);
            }

            // Inspect top stacktrace frame: ExportBif `{reent_conf_err, expected_fn, [42], Info}`.
            let (top_m, top_f, top_args, top_info): (Atom, Atom, Vec<i64>, Vec<(Atom, OwnedTerm)>) =
                stack[0]
                    .decode()
                    .unwrap_or_else(|e| panic!("{kind}: decode top frame failed: {e:?}"));
            assert_eq!(top_m, atom("reent_conf_err"), "{kind}: top module");
            assert_eq!(top_f, atom(expected_fn), "{kind}: top function");
            assert_eq!(top_args, vec![42], "{kind}: top args list");
            let err_info_entry = top_info
                .iter()
                .find(|(k, _)| *k == atom("error_info"))
                .expect("ExportBif frame must include error_info");
            let ei_map: BTreeMap<Atom, Atom> = err_info_entry.1.decode().expect("error_info map");
            assert_eq!(
                ei_map.get(&atom("module")),
                Some(&atom("reent_conf_err_info")),
                "{kind}: error_info module mismatch"
            );

            // Verify `{trace, Pid, exception_from, {reent_conf_beam, traced_export_caller, 2}, {error, _}}`!
            let saw_exc_from = traces.iter().any(|t| {
                t.decode::<(Atom, Pid, Atom, (Atom, Atom, i64), (Atom, OwnedTerm))>()
                    .is_ok_and(|(tr, _pid, tag, mfa, (c, _r))| {
                        tr == atom("trace")
                            && tag == atom("exception_from")
                            && mfa == (atom("reent_conf_beam"), atom("traced_export_caller"), 2)
                            && c == atom("error")
                    })
            });
            assert!(
                saw_exc_from,
                "{kind}: must emit {{trace, Pid, exception_from, ...}}, got {traces:?}"
            );
        }

        // 3. `PrivateNifStub` (`visibility = "private_nif"`) produces caller-args frame (NOT synthetic callee) + `exception_from`!
        for (kind, expected_stub) in [
            ("priv_async", "priv_err_stub_async"),
            ("priv_fiber", "priv_err_stub_fiber"),
            ("priv_thread", "priv_err_stub_thread"),
        ] {
            let ((class, reason, stack), traces): (
                (Atom, Atom, Vec<OwnedTerm>),
                Vec<OwnedTerm>,
            ) = proc
                .apply(
                    "reent_conf_beam",
                    "catch_trace_private",
                    &[
                        proc.node().encode_term(&atom(kind)).unwrap(),
                        proc.node().encode_term(&99_i64).unwrap(),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("catch_trace_private({kind}): {e:?}"));

            assert_eq!(class, atom("error"));
            assert_eq!(reason, atom("badarg"));
            let (top_m, top_f, top_args, _top_info): (Atom, Atom, Vec<i64>, OwnedTerm) =
                stack[0]
                    .decode()
                    .unwrap_or_else(|e| panic!("{kind}: decode PrivateNifStub top frame: {e:?}"));
            assert_eq!(top_m, atom("reent_conf_beam"));
            assert_eq!(top_f, atom(expected_stub));
            assert_eq!(
                top_args,
                vec![99],
                "{kind}: PrivateNifStub must attribute error directly to stub frame with caller args"
            );
            // Must NOT duplicate the stub frame below itself!
            if stack.len() > 1 {
                let (m1, f1, _, _): (Atom, Atom, OwnedTerm, OwnedTerm) = stack[1].decode().unwrap();
                assert_ne!(
                    (m1, f1),
                    (atom("reent_conf_beam"), atom(expected_stub)),
                    "{kind}: PrivateNifStub must not emit duplicate synthetic callee frame"
                );
            }
            let saw_exc_from = traces.iter().any(|t| {
                t.decode::<(Atom, Pid, Atom, (Atom, Atom, i64), (Atom, Atom))>()
                    .is_ok_and(|(tr, _pid, tag, mfa, (c, r))| {
                        tr == atom("trace")
                            && tag == atom("exception_from")
                            && mfa == (atom("reent_conf_beam"), atom("traced_private_caller"), 2)
                            && c == atom("error")
                            && r == atom("badarg")
                    })
            });
            assert!(
                saw_exc_from,
                "{kind}: PrivateNifStub must emit exception_from trace, got {traces:?}"
            );
        }
    })
    .await
    .expect("with_process raii/frames/traces");

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}

// ============================================================================
// TEST 2c: One-Shot `BeamDecode` Counter & Quota/Permit Rollback on Decode Fail
// ============================================================================

#[test]
fn test_02c_one_shot_beam_decode_counter_and_rollbacks() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // 1. Success (count == 1) and decode failure (count == 1, with ThreadPermit rollback) on `CoreVm`:
    let core_vm = CoreVm::start(
        CoreVmConfig::new()
            .max_threads(2)
            .with_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("ebin")))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .expect("CoreVm boots");
    let pool = Arc::clone(core_vm.node().thread_pool());

    DECODE_CNT_ASYNC.store(0, Ordering::SeqCst);
    DECODE_CNT_FIBER.store(0, Ordering::SeqCst);
    DECODE_CNT_THREAD.store(0, Ordering::SeqCst);

    // Success paths -> exactly 1 decode each.
    let ra: i64 = core_vm
        .node()
        .eval_beam_blocking(
            "reent_conf_decode",
            "async_one_shot",
            &[41_i64],
            Duration::from_secs(5),
        )
        .expect("async_one_shot");
    assert_eq!(ra, 42);
    assert_eq!(DECODE_CNT_ASYNC.load(Ordering::SeqCst), 1);

    let rf: i64 = core_vm
        .node()
        .eval_beam_blocking(
            "reent_conf_decode",
            "fiber_one_shot",
            &[41_i64],
            Duration::from_secs(5),
        )
        .expect("fiber_one_shot");
    assert_eq!(rf, 42);
    assert_eq!(DECODE_CNT_FIBER.load(Ordering::SeqCst), 1);

    let rt: i64 = core_vm
        .node()
        .eval_beam_blocking(
            "reent_conf_decode",
            "thread_one_shot",
            &[41_i64],
            Duration::from_secs(5),
        )
        .expect("thread_one_shot");
    assert_eq!(rt, 42);
    assert_eq!(DECODE_CNT_THREAD.load(Ordering::SeqCst), 1);
    let permit_wait = Instant::now();
    while pool.active_permits() > 0 {
        assert!(
            permit_wait.elapsed() < Duration::from_secs(2),
            "permit not released after thread_one_shot success"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    // Decode failure paths -> exactly +1 decode each, returning `badarg`, rolling back ThreadPermit!
    for (func, counter) in [
        ("async_one_shot", &DECODE_CNT_ASYNC),
        ("fiber_one_shot", &DECODE_CNT_FIBER),
        ("thread_one_shot", &DECODE_CNT_THREAD),
    ] {
        let before = counter.load(Ordering::SeqCst);
        let res: (Atom, Atom, Atom) = core_vm
            .node()
            .eval_beam_blocking(
                "reent_conf_beam",
                "catch_decode_fail",
                &[atom(func)],
                Duration::from_secs(5),
            )
            .expect("catch_decode_fail");
        assert_eq!(res, (atom("raised"), atom("error"), atom("badarg")));
        assert_eq!(
            counter.load(Ordering::SeqCst),
            before + 1,
            "{func}: BeamDecode must run exactly once on decode failure"
        );
        assert_eq!(
            pool.active_permits(),
            0,
            "{func}: ThreadPermit must roll back on decode failure"
        );
    }
    assert_eq!(core_vm.stop(), CoreShutdownOutcome::Drained);

    // 2. Fiber stack persistent quota rollback on decode failure (on `VmIsolate` with `1.5 MiB` cap):
    let quota = IsolateMemoryQuota {
        max_total_bytes: 1_536 * 1024,
        on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        ..IsolateMemoryQuota::default()
    };
    let mut iso = VmIsolate::builder()
        .isolate_config(IsolateConfig::new(IsolateId(9001)).with_memory_quota(quota))
        .with_beam_module(fx.beam_helper.clone(), "reent_conf_beam")
        .build()
        .expect("build quota isolate");
    iso.code_server()
        .set_sandbox_policy(SandboxPolicy::pure_script().with_allow_reentrant_bifs(true));
    let live_before = iso
        .isolate_quota_snapshot()
        .expect("quota snapshot")
        .processes_bytes;

    // Repeat 4 decode failures on `fiber_one_shot`: if the 1 MiB persistent fiber stack charge
    // leaked even once, the 2nd call would fail with `system_limit` instead of `badarg`!
    for i in 0..4 {
        let cnt_before = DECODE_CNT_FIBER.load(Ordering::SeqCst);
        let out = iso
            .run_scheduled_etf("reent_conf_decode", "fiber_one_shot", &[etf_atom("bad")])
            .expect("run fiber decode fail");
        assert!(
            matches!(out, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("badarg")),
            "iter {i}: expected badarg (not leaked system_limit), got {out:?}"
        );
        assert_eq!(DECODE_CNT_FIBER.load(Ordering::SeqCst), cnt_before + 1);
    }
    let live_after = iso
        .isolate_quota_snapshot()
        .expect("quota snapshot")
        .processes_bytes;
    assert!(
        live_after < live_before + 256 * 1024,
        "persistent 1 MiB fiber stack quota must roll back on decode failure (before={live_before}, after={live_after})",
    );
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);

    // 3. SandboxPolicy rejection -> ZERO decode calls!
    let mut iso_denied = VmIsolate::new();
    iso_denied
        .code_server()
        .set_sandbox_policy(SandboxPolicy::pure_script());
    DECODE_CNT_SANDBOX.store(0, Ordering::SeqCst);
    for func in ["sandbox_counted_async", "sandbox_counted_thread"] {
        let out = iso_denied
            .run_scheduled_etf("reent_conf_decode", func, &[etf_int(7)])
            .expect("sandbox denied call");
        assert!(
            matches!(out, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("undef")),
            "{func}: expected undef under default sandbox policy, got {out:?}"
        );
    }
    assert_eq!(
        DECODE_CNT_SANDBOX.load(Ordering::SeqCst),
        0,
        "SandboxPolicy rejection must happen BEFORE BeamDecode"
    );
    assert_eq!(iso_denied.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 3a: All 6 Non-Guard Call Sites × (Interpreter, Warm JIT)
// ============================================================================

#[bif(raw, module = "raw_bif_conformance", arity = 2)]
fn fail<'call>(
    env: &mut dreamvm_nif::BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> Result<BifVal<'call>, dreamvm_nif::BifFailure<'call>> {
    use dreamvm_nif::{BifFailure, ExceptionClass};
    let [kind, reason] = *args else {
        return Err(BifErr::BadArity.into());
    };
    let kind: Atom = env.decode(kind)?;
    let class = match kind.as_str() {
        "error" => ExceptionClass::Error,
        "exit" => ExceptionClass::Exit,
        "throw" => ExceptionClass::Throw,
        "badmap" => return Err(BifFailure::BadMap(reason)),
        "badkey" => return Err(BifFailure::BadKey(reason)),
        "ignore" => {
            let _discarded = BifFailure::Raise {
                class: ExceptionClass::Throw,
                reason,
            };
            return Ok(reason);
        }
        _ => return Err(BifErr::BadArg.into()),
    };
    Err(BifFailure::Raise { class, reason })
}

#[test]
fn test_03a_all_six_call_sites_and_raw_bif_failures_interp_and_jit() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    let modes: &[bool] = {
        #[cfg(feature = "jit")]
        {
            &[false, true]
        }
        #[cfg(not(feature = "jit"))]
        {
            &[false]
        }
    };

    for &use_jit in modes {
        let mut vm = VmIsolate::new();
        vm.enable_real_time_clock();
        vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("ebin")));
        vm.ensure_kernel_io().expect("kernel io");
        vm.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
        vm.load_bytes(&fx.sites, "reent_conf_sites").unwrap();
        vm.load_bytes(&fx.purge_lambda, "reent_conf_purge_mod")
            .unwrap();

        #[cfg(feature = "jit")]
        let jit_engine = use_jit.then(|| {
            let eng = dreamvm_core_jit::SharedJitEngine::new(false).expect("JIT engine");
            vm.set_jit_backend(Some(Box::new(ConformanceJitBackend {
                engine: eng.clone(),
            })));
            eng
        });

        // Warm up `reent_conf_sites` so JIT actually compiles it BEFORE exercising all 6 sites!
        if use_jit {
            let warm = vm
                .run_scheduled_etf(
                    "reent_conf_sites",
                    "warmup_loop",
                    &[etf_int(5000), etf_int(0)],
                )
                .expect("warmup");
            assert_eq!(warm, ExecOutcome::Value(etf_int(5000)));
            #[cfg(feature = "jit")]
            if let Some(ref eng) = jit_engine {
                let jit_wait = Instant::now();
                while eng.compiled_module_count() == 0 {
                    assert!(
                        jit_wait.elapsed() < Duration::from_secs(2),
                        "warm JIT pass must compile reent_conf_sites before site assertions"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }

        let reason = EtfTerm::Tuple(vec![etf_atom("details"), etf_int(42)]);
        for kind in ["error", "exit", "throw", "badmap", "badkey", "ignore"] {
            let (class, expected_reason) = match kind {
                "badmap" | "badkey" => (
                    "error",
                    EtfTerm::Tuple(vec![etf_atom(kind), reason.clone()]),
                ),
                "ignore" => ("returned", reason.clone()),
                _ => (kind, reason.clone()),
            };
            let caught = vm
                .run_scheduled_etf(
                    "reent_conf_sites",
                    "catch_raw_bif",
                    &[etf_atom(kind), reason.clone()],
                )
                .expect("run raw BIF");
            assert_eq!(
                caught,
                ExecOutcome::Value(EtfTerm::Tuple(vec![etf_atom(class), expected_reason]))
            );
        }

        // Sites 1..5 across Async, Fiber, Thread (run twice to also exercise warm JIT + BifIC):
        for _pass in 0..2 {
            for (mode, base_pub, base_priv) in [
                ("async", 10_i64, 100_i64),
                ("fiber", 20_i64, 200_i64),
                ("thread", 30_i64, 300_i64),
            ] {
                let x = 5_i64;
                let out = vm
                    .run_scheduled_etf(
                        "reent_conf_sites",
                        "run_all_sites",
                        &[etf_atom(mode), etf_int(x)],
                    )
                    .unwrap_or_else(|e| panic!("jit={use_jit} mode={mode}: {e:?}"));
                let pub_res = x + base_pub;
                let priv_res = x + base_priv;
                let expected = EtfTerm::Tuple(vec![
                    etf_int(pub_res + 1), // site 1a: BCallExt non-tail
                    etf_int(pub_res),     // site 1b: BCallExtOnly tail
                    etf_int(priv_res),    // site 2: BNop nif_start private_nif
                    etf_int(pub_res + 2), // site 3a: BApply non-tail
                    etf_int(pub_res),     // site 3b: BApplyLast tail
                    etf_int(pub_res),     // site 4: erlang:apply/3
                    etf_int(pub_res),     // site 5a: CLOSURE_FLAG_EXT_FUN direct
                    etf_int(pub_res),     // site 5b: CLOSURE_FLAG_EXT_FUN + erlang:apply/2
                ]);
                assert_eq!(
                    out,
                    ExecOutcome::Value(expected),
                    "jit={use_jit} mode={mode}: sites 1..5 mismatch"
                );
            }
        }

        // Site 6: `call_undefined_lambda` targeting native-only reentrant `reent_conf_err_handler:undefined_lambda/3`:
        let stale_fun = match vm
            .run_scheduled_etf("reent_conf_purge_mod", "make_fun", &[])
            .expect("make_fun")
        {
            ExecOutcome::Value(f) => f,
            other => panic!("expected fun term, got {other:?}"),
        };
        // Delete + purge `reent_conf_purge_mod` so `stale_fun` triggers `call_undefined_lambda`!
        let del = vm
            .run_scheduled_etf(
                "erlang",
                "delete_module",
                &[etf_atom("reent_conf_purge_mod")],
            )
            .expect("delete_module");
        assert_eq!(del, ExecOutcome::Value(etf_atom("true")));
        let purged = vm
            .run_scheduled_etf(
                "erlang",
                "purge_module",
                &[etf_atom("reent_conf_purge_mod")],
            )
            .expect("purge_module");
        assert_eq!(purged, ExecOutcome::Value(etf_atom("true")));

        let s6 = vm
            .run_scheduled_etf("reent_conf_sites", "site6_undef_lambda", &[stale_fun])
            .expect("site6_undef_lambda");
        assert_eq!(
            s6,
            ExecOutcome::Value(EtfTerm::Tuple(vec![
                etf_atom("handled_undef_lambda"),
                etf_atom("reent_conf_purge_mod"),
                etf_int(1077),
            ])),
            "jit={use_jit}: site 6 native-only reentrant undefined_lambda/3 must fire"
        );

        #[cfg(feature = "jit")]
        if let Some(eng) = jit_engine {
            assert!(
                eng.compiled_module_count() > 0,
                "warm JIT pass must actually compile hot BEAM modules"
            );
        }

        assert_eq!(vm.stop(), VmIsolateShutdownOutcome::Drained);
    }
}

static SYNC_READY_TASK_BOXES: AtomicUsize = AtomicUsize::new(0);

fn sync_ready_start<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    _caller_pid: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let mode = args[0].raw(BIF_RAW).as_small();
    if mode == Some(2) {
        SYNC_READY_TASK_BOXES.fetch_add(1, Ordering::Relaxed);
        return Ok(ReentrantStartOutcome::Parked(box_async_task(|_| {
            Box::pin(async {
                AsyncFunOutcome::Returned(DetachedTerm::immediate(RawWord::small(42)))
            })
        })));
    }

    let bytes = env.ctx.binary(b"sync ready");
    let spill = mode == Some(1);
    if spill {
        // Keep the binary in young space and force its enclosing tuple into overflow.
        let heap = &mut env.ctx.heap;
        while heap.young.len() - heap.young_top >= 3 {
            heap.alloc_cons(RawWord::nil(), RawWord::nil());
        }
    }
    let val = env
        .ctx
        .tuple2(bytes, BifVal::small(BIF_RAW, 42))
        .raw(BIF_RAW);
    assert_eq!(val.tag() == TAG_OVERFLOW, spill);
    Ok(ReentrantStartOutcome::SyncReady(val))
}

inventory::submit! {
    CoreBifRegistration {
        module: "reentrant_sync_ready_native",
        function: "result",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: unreachable_reentrant_bif_stub,
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: sync_ready_start,
            error_info_module: None,
            dev_entry_id: 0,
        }),
        native_impl: "sync_ready_start",
        origin: "reentrant_bif_conformance",
    }
}

struct SyncReadyHooks {
    host: Arc<dyn CoreSubsystemHooks>,
    homes: AtomicUsize,
}

impl CoreSubsystemHooks for SyncReadyHooks {
    fn reserve_reentrant_bif(
        &self,
        caller: RawWord,
        schedule: ReentrantBifSchedule,
    ) -> Result<ReentrantReservationGuard, ReentrantBifReserveErr> {
        self.host.reserve_reentrant_bif(caller, schedule)
    }

    fn commit_reentrant_bif(
        &self,
        caller: RawWord,
        activation: u64,
        schedule: ReentrantBifSchedule,
        reservation: ReentrantReservationGuard,
        task: PreparedReentrantBox,
        mfa: (u32, u32, u8),
    ) -> Result<NativeEntryPayload, ReentrantBifReserveErr> {
        let payload =
            self.host
                .commit_reentrant_bif(caller, activation, schedule, reservation, task, mfa)?;
        assert!(matches!(
            payload,
            NativeEntryPayload::ReadyHome {
                home: ExecutionHome::RustFuture(_),
                ..
            }
        ));
        self.homes.fetch_add(1, Ordering::Relaxed);
        Ok(payload)
    }
}

#[test]
fn sync_ready_reentrant_bif_returns_through_gc_without_async_allocations() {
    let module = "reentrant_sync_ready";
    let expected = EtfTerm::Tuple(vec![EtfTerm::Binary(b"sync ready".to_vec()), etf_int(42)]);
    for use_jit in [false, true]
        .into_iter()
        .filter(|jit| !jit || cfg!(feature = "jit"))
    {
        let mut vm = VmIsolate::new();
        vm.load_bytes(
            include_bytes!("../fixtures/reentrant_sync_ready.beam"),
            module,
        )
        .expect("load reentrant SyncReady fixture");
        let hooks = Arc::new(SyncReadyHooks {
            host: vm.dir().subsystems().expect("isolate subsystem hooks"),
            homes: AtomicUsize::new(0),
        });
        vm.dir().set_subsystems(Some(hooks.clone()));

        #[cfg(feature = "jit")]
        let jit = use_jit.then(|| {
            let engine = dreamvm_core_jit::SharedJitEngine::new(false).expect("JIT engine");
            vm.set_jit_backend(Some(Box::new(ConformanceJitBackend {
                engine: engine.clone(),
            })));
            let warmup = vm.run_scheduled_etf(module, "warmup", &[etf_int(5000), etf_int(0)]);
            assert_eq!(
                warmup.expect("warm up fixture"),
                ExecOutcome::Value(etf_int(5000))
            );
            assert!(engine.compiled_module_count() > 0);
            engine
        });

        let boxes_before = SYNC_READY_TASK_BOXES.load(Ordering::Relaxed);
        for mode in [0, 1, 2] {
            #[cfg(feature = "jit")]
            let native_before = jit.as_ref().map(|engine| engine.native_entry_count());
            let collections_before = vm.code_server().garbage_collection_stats().0;
            let out = vm
                .run_scheduled_etf(module, "run", &[etf_int(mode)])
                .expect("run fixture");
            let (value, homes) = if mode == 2 {
                (etf_int(42), 1)
            } else {
                (expected.clone(), 0)
            };
            assert_eq!(out, ExecOutcome::Value(value), "JIT={use_jit}, mode={mode}");
            // The Erlang function forces a collection after the result is in a live Y register.
            let expected_collections = if mode == 1 { 2 } else { 1 };
            assert!(
                vm.code_server().garbage_collection_stats().0
                    >= collections_before + expected_collections
            );
            assert_eq!(
                SYNC_READY_TASK_BOXES.load(Ordering::Relaxed) - boxes_before,
                homes
            );
            assert_eq!(hooks.homes.load(Ordering::Relaxed), homes);
            #[cfg(feature = "jit")]
            if let Some((engine, before)) = jit.as_ref().zip(native_before) {
                assert!(
                    engine.native_entry_count() > before,
                    "mode={mode} must run natively"
                );
            }
        }
        vm.dir().set_subsystems(Some(hooks.host.clone()));
        assert_eq!(vm.stop(), VmIsolateShutdownOutcome::Drained);
    }
}

// ============================================================================
// TEST 3b: Guard Rejection (Focused VM Fixture) & `tracer_module` Rejection
// ============================================================================

#[test]
fn test_03b_guard_rejection_and_tracer_module_rejection() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // 1. Guard call (`BBifCall` with `fail_pc`) targeting a reentrant BIF fails cleanly to next
    //    clause WITHOUT decoding arguments or invoking user code!
    DECODE_CNT_GUARD.store(0, Ordering::SeqCst);
    {
        let mut vm = VmIsolate::new();
        let atoms = Arc::clone(vm.atoms());
        let mut guard_mod = load_beam_module(&fx.guard_mod, &atoms).expect("load guard_mod");
        let target_mod = atoms.intern("reent_conf_decode");
        let target_fun = atoms.intern("guard_counted");
        assert!(
            !guard_mod.bif_sites.is_empty(),
            "erlc must emit at least one BBifCall guard site"
        );
        for (idx, site) in guard_mod.bif_sites.iter_mut().enumerate() {
            site.mod_atom = target_mod;
            site.fun_atom = target_fun;
            site.arity = 1;
            if let Some(kind) = guard_mod.bif_inline_kinds.get_mut(idx) {
                *kind = InlineBifKind::None;
            }
        }
        vm.sim_cluster_mut()
            .expect("single-scheduler sim")
            .load_beam_module(guard_mod, 1000, 1000)
            .expect("register patched guard module");

        let out = vm
            .run_scheduled_etf("reent_conf_guard_mod", "check_guard", &[etf_int(10)])
            .expect("run check_guard");
        assert_eq!(
            out,
            ExecOutcome::Value(etf_atom("fell_through")),
            "reentrant BIF in guard position must fail cleanly to next clause"
        );
        assert_eq!(
            DECODE_CNT_GUARD.load(Ordering::SeqCst),
            0,
            "guard rejection must NOT invoke BeamDecode or user code"
        );

        // Focused VM guard-registration check: verify the static slot is marked reentrant
        // and `parks_caller(slot)` is true so guard dispatch rejects it unconditionally!
        let slot = CoreBifRegistry::resolve_by_names("reent_conf_decode", "guard_counted", 1)
            .expect("guard_counted slot");
        assert!(CoreBifRegistry::parks_caller(slot));
        assert!(CoreBifRegistry::is_reentrant_slot(slot, false));
        assert_eq!(vm.stop(), VmIsolateShutdownOutcome::Drained);
    }

    // 2. `tracer_module` rejects reentrant BIFs cleanly (both primary `enabled/3`+`trace/5` AND family override `enabled_send/3`)!
    {
        let mut vm = VmIsolate::new();
        vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("ebin")));
        vm.ensure_kernel_io().expect("kernel io");
        vm.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
        vm.load_bytes(&fx.bad_tracer, "reent_conf_bad_tracer")
            .unwrap();
        vm.load_bytes(&fx.bad_family_tracer, "reent_conf_bad_family_tracer")
            .unwrap();

        for bad_mod in ["reent_conf_bad_tracer", "reent_conf_bad_family_tracer"] {
            let flags = EtfTerm::List {
                elements: vec![
                    etf_atom("send"),
                    EtfTerm::Tuple(vec![etf_atom("tracer"), etf_atom(bad_mod), EtfTerm::Nil]),
                ],
                tail: Box::new(EtfTerm::Nil),
            };
            let out = vm
                .run_scheduled_etf(
                    "erlang",
                    "trace",
                    &[etf_atom("all"), etf_atom("true"), flags],
                )
                .expect("trace with reentrant tracer_module");
            assert!(
                matches!(out, ExecOutcome::Exception { ref class, ref reason }
                    if class == "error" && *reason == etf_atom("badarg")),
                "{bad_mod}: tracer_module with reentrant BIF must raise error:badarg, got {out:?}"
            );
        }
        assert_eq!(vm.stop(), VmIsolateShutdownOutcome::Drained);
    }
}

// ============================================================================
// TEST 4: Dev Hot-Reload Dynamic Dispatch & Races
// ============================================================================

fn dev_lex_plus_100<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let x = args[0]
        .raw(dreamvm_core_bif::BIF_RAW)
        .as_small()
        .unwrap_or(0);
    BifRet::ok(env.ctx.brand_raw(RawWord::small(x + 100)))
}

fn dev_lex_plus_300<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let x = args[0]
        .raw(dreamvm_core_bif::BIF_RAW)
        .as_small()
        .unwrap_or(0);
    BifRet::ok(env.ctx.brand_raw(RawWord::small(x + 300)))
}

fn dev_reent_start_helper<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    _caller_pid: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let scratch = dreamvm_nif::core_codec::TurnByteScratch::new();
    let node_ctx = dreamvm_nif::typed_bif::TypedBifNodeCtx::from_atoms(env.meta.atoms);
    let read = env.turn_read();
    let dec = dreamvm_nif::typed_bif::make_typed_bif_decoder(
        &read,
        env.meta.atoms,
        env.meta.resources,
        &scratch,
        &node_ctx,
    );
    let x: i64 = decode_reentrant_arg_caught(&dec, args[0])?;
    let task = box_async_task(move |start_args| {
        Box::pin(async move {
            let atoms = start_args.atoms();
            let resources = start_args.resources();
            let mut brand = ();
            let mut cx = BifAsyncCtx::new_branded(start_args, &mut brand);
            let res: Result<i64, BifCallError> =
                cx.apply("reent_conf_reload_mod", "helper", &[x]).await;
            drop(cx);
            match res {
                Ok(v) => AsyncFunOutcome::Returned(DetachedTerm::immediate(RawWord::small(v))),
                Err(err) => err.into_async_fun_outcome(&atoms, &resources, None),
            }
        })
    });
    Ok(ReentrantStartOutcome::Parked(task))
}

fn dev_reent_start_patched<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    _caller_pid: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let x = args[0]
        .raw(dreamvm_core_bif::BIF_RAW)
        .as_small()
        .unwrap_or(0);
    let _ = env;
    let task = box_async_task(move |start_args| {
        Box::pin(async move {
            let atoms = start_args.atoms();
            let resources = start_args.resources();
            let mut brand = ();
            let mut cx = BifAsyncCtx::new_branded(start_args, &mut brand);
            let res: Result<i64, BifCallError> =
                cx.apply("reent_conf_reload_patched", "helper", &[x]).await;
            drop(cx);
            match res {
                Ok(v) => AsyncFunOutcome::Returned(DetachedTerm::immediate(RawWord::small(v))),
                Err(err) => err.into_async_fun_outcome(&atoms, &resources, None),
            }
        })
    });
    Ok(ReentrantStartOutcome::Parked(task))
}

#[test]
fn test_04_dev_reload_dynamic_dispatch_and_races() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // Part A: Upsert AFTER `reent_conf_reload_mod` loads (unpatched rows -> full reload transitions).
    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.reload_mod.clone()),
    )
    .expect("dev VM starts");
    let node = vm.node();
    let call_reload = |f: &str, x: i64| -> i64 {
        node.eval_blocking("reent_conf_reload_mod", f, [x], Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("reent_conf_reload_mod:{f}({x}): {e:?}"))
    };

    // Baseline Erlang definition (`swap(5) == 6`, populates negative BifIC).
    assert_eq!(call_reload("call_swap", 5), 6);

    // 1. Gen 1: lexical dev BIF (`5 + 100 = 105`), called twice to populate BifIC.
    let crate_a = "reent_conf_dev_crate_a";
    let reg_lex_1 = CoreBifRegistration {
        module: "reent_conf_reload_mod",
        function: "swap",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: dev_lex_plus_100,
        reentrant: None,
        native_impl: crate_a,
        origin: "reentrant_bif_conformance",
    };
    CoreBifRegistry::upsert_dev_bif(&reg_lex_1, crate_a, 1).expect("gen 1 lex");
    assert_eq!(call_reload("call_swap", 5), 105);
    assert_eq!(call_reload("call_swap", 5), 105);

    // 2. Gen 2: Lexical -> Reentrant (`5 + 200 = 205` via BEAM callback `helper/1`)!
    let reg_reent_2 = CoreBifRegistration {
        func: unreachable_reentrant_bif_stub,
        wants_process: true,
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: dev_reent_start_helper,
            error_info_module: None,
            dev_entry_id: 0,
        }),
        ..reg_lex_1
    };
    CoreBifRegistry::upsert_dev_bif(&reg_reent_2, crate_a, 2).expect("gen 2 reentrant");
    assert_eq!(call_reload("call_swap", 5), 205);
    assert_eq!(call_reload("call_swap", 5), 205);

    // 3. Gen 3: Reentrant -> Lexical (`5 + 300 = 305`)!
    let reg_lex_3 = CoreBifRegistration {
        func: dev_lex_plus_300,
        wants_process: false,
        reentrant: None,
        ..reg_lex_1
    };
    CoreBifRegistry::upsert_dev_bif(&reg_lex_3, crate_a, 3).expect("gen 3 lex");
    assert_eq!(call_reload("call_swap", 5), 305);

    // 4. Public -> Private on unpatched `vis_fn/1` (with `-nifs`) AND `pub_only_fn/1` (pure Erlang):
    let reg_vis_pub = CoreBifRegistration {
        module: "reent_conf_reload_mod",
        function: "vis_fn",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: unreachable_reentrant_bif_stub,
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: dev_reent_start_helper,
            error_info_module: None,
            dev_entry_id: 0,
        }),
        native_impl: crate_a,
        origin: "reentrant_bif_conformance",
    };
    let reg_pub_only = CoreBifRegistration {
        function: "pub_only_fn",
        ..reg_vis_pub
    };
    CoreBifRegistry::upsert_dev_bif(&reg_vis_pub, crate_a, 4).expect("gen 4 vis pub");
    CoreBifRegistry::upsert_dev_bif(&reg_pub_only, crate_a, 4).expect("gen 4 pub_only pub");
    // External calls populate public BifICs -> reentrant (`5 + 200 = 205`).
    assert_eq!(call_reload("call_vis_ext", 5), 205);
    assert_eq!(call_reload("call_vis_ext", 5), 205);
    assert_eq!(call_reload("call_pub_only_ext", 5), 205);
    assert_eq!(call_reload("call_pub_only_ext", 5), 205);

    // Reload both as `is_public = false`:
    // - `call_pub_only_ext(5)`: stale public BifIC sees `is_public == false` -> falls back to pure Erlang (`5 + 9000 = 9005`)!
    // - `call_vis_local(5)`: `-nifs` stub (`nif_start`) still reaches the private reentrant NIF (`5 + 200 = 205`)!
    let reg_vis_priv = CoreBifRegistration {
        is_public: false,
        ..reg_vis_pub
    };
    let reg_pub_only_priv = CoreBifRegistration {
        is_public: false,
        ..reg_pub_only
    };
    CoreBifRegistry::upsert_dev_bif(&reg_vis_priv, crate_a, 5).expect("gen 5 vis priv");
    CoreBifRegistry::upsert_dev_bif(&reg_pub_only_priv, crate_a, 5).expect("gen 5 pub_only priv");
    assert_eq!(
        call_reload("call_pub_only_ext", 5),
        9005,
        "stale public BifIC must fall back to Erlang when reloaded as private"
    );
    assert_eq!(
        call_reload("call_vis_local", 5),
        205,
        "private nif_start stub must still dispatch to private reentrant NIF"
    );

    // 5. Retire all entries in `crate_a` at gen 6 -> stale BifIC falls back to Erlang (`swap(5) == 6`)!
    let ret_out = CoreBifRegistry::retire_dev_bifs(crate_a, 6);
    assert!(
        ret_out
            .retired
            .contains(&("reent_conf_reload_mod", "swap", 1)),
        "swap/1 must retire: {ret_out:?}"
    );
    assert_eq!(call_reload("call_swap", 5), 6);
    assert_eq!(call_reload("call_swap", 5), 6);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    // Part B: Patched entry (`upsert_dev_bif` BEFORE module loads) — retirement MUST NOT cause
    // `BCallExtOnly` infinite self-loop!
    let crate_b = "reent_conf_dev_crate_b";
    let reg_patched = CoreBifRegistration {
        module: "reent_conf_reload_patched",
        function: "entry_fn",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: unreachable_reentrant_bif_stub,
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: dev_reent_start_patched,
            error_info_module: None,
            dev_entry_id: 0,
        }),
        native_impl: crate_b,
        origin: "reentrant_bif_conformance",
    };
    CoreBifRegistry::upsert_dev_bif(&reg_patched, crate_b, 1).expect("patched gen 1");

    let vm_b = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.reload_patched.clone()),
    )
    .expect("dev VM B starts");
    let node_b = vm_b.node();
    assert_eq!(
        node_b
            .eval_blocking::<i64>(
                "reent_conf_reload_patched",
                "call_ext",
                &[7_i64],
                Duration::from_secs(5)
            )
            .expect("patched ext"),
        507
    );
    assert_eq!(
        node_b
            .eval_blocking::<i64>(
                "reent_conf_reload_patched",
                "call_local",
                &[7_i64],
                Duration::from_secs(5)
            )
            .expect("patched local"),
        507
    );

    // Attempt to retire the patched entry -> MUST be kept (zero `BCallExtOnly` self-loop)!
    let ret_b = CoreBifRegistry::retire_dev_bifs(crate_b, 2);
    assert_eq!(
        ret_b.kept,
        [("reent_conf_reload_patched", "entry_fn", 1)],
        "patched entry must be kept to prevent BCallExtOnly self-loop"
    );
    assert_eq!(
        node_b
            .eval_blocking::<i64>(
                "reent_conf_reload_patched",
                "call_ext",
                &[8_i64],
                Duration::from_secs(5)
            )
            .expect("post-retire ext"),
        508
    );
    assert_eq!(
        node_b
            .eval_blocking::<i64>(
                "reent_conf_reload_patched",
                "call_local",
                &[8_i64],
                Duration::from_secs(5)
            )
            .expect("post-retire local"),
        508
    );
    assert_eq!(vm_b.stop_blocking(), ShutdownOutcome::Drained);
}

// ============================================================================
// TEST 5: Deep Cross-Language Nesting & `MAX_ACTIVATION_DEPTH = 64`
// ============================================================================

#[tokio::test]
async fn test_05_deep_nesting_and_max_activation_depth() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    // 1. `BEAM -> Async -> BEAM -> Fiber -> BEAM -> Thread -> BEAM` on the SAME `Pid`!
    let (p0, (p_leaf, trace_order, stack_mfs)): NestCaseOut = node
        .eval(
            "reent_conf_beam",
            "nest_start",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .await
        .expect("nest_start");
    assert_eq!(p0, p_leaf, "same Pid must be preserved across all 7 frames");
    assert_eq!(
        trace_order,
        vec![
            atom("beam0"),
            atom("async1"),
            atom("beam1"),
            atom("fiber2"),
            atom("beam2"),
            atom("thread3"),
            atom("beam3"),
        ],
        "pdict mutations must be visible across every interleaved BEAM/Async/Fiber/Thread frame"
    );

    // Stacktrace order: `nest_leaf -> ... -> nest_mid2 -> ... -> nest_mid1 -> ... -> nest_start`.
    let pos = |f: &str| {
        stack_mfs
            .iter()
            .position(|(m, fun)| *m == atom("reent_conf_beam") && *fun == atom(f))
            .unwrap_or_else(|| panic!("missing {f} in interleaved stacktrace: {stack_mfs:?}"))
    };
    let i_leaf = pos("nest_leaf");
    let i_mid2 = pos("nest_mid2");
    let i_mid1 = pos("nest_mid1");
    let i_start = pos("nest_start");
    assert!(
        i_leaf < i_mid2 && i_mid2 < i_mid1 && i_mid1 < i_start,
        "stacktrace must follow active -> ParkedNative -> ParkedBeam order: {stack_mfs:?}"
    );

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // 2. Recursive depth ceiling (`MAX_ACTIVATION_DEPTH = 64`):
    //    - Depth 64 succeeds (`64` boundary crossings -> `caller_frames.len() == 64` at `depth_probe(0)`).
    //    - Depth 65 raises `error:system_limit` on the 65th entry with ZERO decode on that entry,
    //      and leaks zero fiber stack quota / `cold_suspended`!
    let mut iso = VmIsolate::builder()
        .isolate_config(
            IsolateConfig::new(IsolateId(9005)).with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 64 * 1024 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            }),
        )
        .with_beam_module(fx.beam_helper.clone(), "reent_conf_beam")
        .build()
        .expect("depth isolate");
    iso.code_server()
        .set_sandbox_policy(SandboxPolicy::trusted_node());
    let live_baseline = iso.isolate_quota_snapshot().expect("quota").processes_bytes;

    for mode in ["async", "fiber"] {
        // Depth 64 succeeds (32 native entries -> 32 decodes).
        DECODE_CNT_DEPTH.store(0, Ordering::SeqCst);
        let ok_64 = iso
            .run_scheduled_etf(
                "reent_conf_beam",
                "depth_probe",
                &[etf_atom(mode), etf_int(MAX_ACTIVATION_DEPTH as i64)],
            )
            .expect("depth 64");
        assert_eq!(
            ok_64,
            ExecOutcome::Value(etf_atom("reached_bottom")),
            "{mode}: depth {MAX_ACTIVATION_DEPTH} must succeed"
        );
        assert_eq!(
            DECODE_CNT_DEPTH.load(Ordering::SeqCst),
            MAX_ACTIVATION_DEPTH / 2,
            "{mode}: depth 64 crosses 32 BEAM->Native entries"
        );

        // Depth 65 raises `error:system_limit` on the 65th crossing BEFORE decoding!
        DECODE_CNT_DEPTH.store(0, Ordering::SeqCst);
        let err_65 = iso
            .run_scheduled_etf(
                "reent_conf_beam",
                "depth_probe",
                &[etf_atom(mode), etf_int((MAX_ACTIVATION_DEPTH + 1) as i64)],
            )
            .expect("depth 65");
        assert!(
            matches!(err_65, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("system_limit")),
            "{mode}: depth 65 must raise error:system_limit, got {err_65:?}"
        );
        assert_eq!(
            DECODE_CNT_DEPTH.load(Ordering::SeqCst),
            MAX_ACTIVATION_DEPTH / 2,
            "{mode}: 65th entry must be rejected by MAX_ACTIVATION_DEPTH BEFORE BeamDecode"
        );
    }

    let live_after = iso.isolate_quota_snapshot().expect("quota").processes_bytes;
    assert!(
        live_after < live_baseline + 512 * 1024,
        "fiber stack quota must fully unwind after depth-65 system_limit (baseline={live_baseline}, after={live_after})",
    );
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 6: `ThreadTierPool` Saturation & Post-Decode Quota Refusal
// ============================================================================

#[test]
fn test_06_thread_tier_pool_saturation_and_quota_refusal() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // 1. `max_threads = 2`: block 2 Thread BIFs, 3rd immediately raises `error:system_limit`
    //    with 0 decodes, then after release 4th succeeds!
    SAT_ENTERED.store(0, Ordering::SeqCst);
    *lock_unpoisoned(&sat_gate().0) = false;
    DECODE_CNT_SAT.store(0, Ordering::SeqCst);

    let vm = CoreVm::start(
        CoreVmConfig::new()
            .max_threads(2)
            .with_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("ebin")))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .expect("CoreVm starts");
    let pool = Arc::clone(vm.node().thread_pool());

    let n1 = vm.node().clone();
    let h1 = std::thread::spawn(move || {
        n1.eval_beam_blocking::<_, i64>(
            "reent_conf_sat",
            "block_thread",
            &[1_i64],
            Duration::from_secs(5),
        )
    });
    let n2 = vm.node().clone();
    let h2 = std::thread::spawn(move || {
        n2.eval_beam_blocking::<_, i64>(
            "reent_conf_sat",
            "block_thread",
            &[2_i64],
            Duration::from_secs(5),
        )
    });

    // Wait until both OS workers have acquired their permits and entered the BIF body.
    let wait_start = Instant::now();
    struct SatReleaseGuard;
    impl Drop for SatReleaseGuard {
        fn drop(&mut self) {
            *lock_unpoisoned(&sat_gate().0) = true;
            sat_gate().1.notify_all();
        }
    }
    let _sat_guard = SatReleaseGuard;

    while SAT_ENTERED.load(Ordering::SeqCst) < 2 {
        assert!(
            wait_start.elapsed() < Duration::from_secs(3),
            "timed out waiting for 2 Thread BIF workers to enter"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(pool.active_permits(), 2, "2 permits must be held");

    // 3rd concurrent call immediately raises `error:system_limit` without blocking its scheduler shard!
    let t_reject = Instant::now();
    let rejected: (Atom, Atom, Atom) = vm
        .node()
        .eval_beam_blocking(
            "reent_conf_beam",
            "catch_sat_call",
            &[7_i64],
            Duration::from_secs(5),
        )
        .expect("catch_sat_call saturated");
    assert!(
        t_reject.elapsed() < Duration::from_millis(500),
        "saturated ThreadTierPool must reject immediately, took {:?}",
        t_reject.elapsed()
    );
    assert_eq!(
        rejected,
        (atom("raised"), atom("error"), atom("system_limit"))
    );
    assert_eq!(
        DECODE_CNT_SAT.load(Ordering::SeqCst),
        0,
        "saturated ThreadTierPool rejection must happen BEFORE BeamDecode"
    );

    // Release the 2 blocked workers and wait for permits to return to 0.
    {
        *lock_unpoisoned(&sat_gate().0) = true;
        sat_gate().1.notify_all();
    }
    assert_eq!(h1.join().expect("join h1").expect("worker 1"), 11);
    assert_eq!(h2.join().expect("join h2").expect("worker 2"), 12);
    let release_wait = Instant::now();
    while pool.active_permits() > 0 {
        assert!(
            release_wait.elapsed() < Duration::from_secs(2),
            "permits leaked"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    // 4th call now succeeds with exactly 1 decode!
    let fourth: i64 = vm
        .node()
        .eval_beam_blocking(
            "reent_conf_sat",
            "counted_thread",
            &[7_i64],
            Duration::from_secs(5),
        )
        .expect("4th call after release");
    assert_eq!(fourth, 107);
    assert_eq!(DECODE_CNT_SAT.load(Ordering::SeqCst), 1);
    let fourth_wait = Instant::now();
    while pool.active_permits() > 0 {
        assert!(
            fourth_wait.elapsed() < Duration::from_secs(2),
            "permit not released after 4th call"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);

    // 2. Post-decode return/materialization quota refusal rolls back cleanly without leaks:
    let mut iso = VmIsolate::builder()
        .isolate_config(
            IsolateConfig::new(IsolateId(9006)).with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 512 * 1024,
                max_binary_bytes: 64 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            }),
        )
        .build()
        .expect("quota isolate");
    iso.code_server()
        .set_sandbox_policy(SandboxPolicy::pure_script().with_allow_reentrant_bifs(true));
    let out = iso
        .run_scheduled_etf(
            "reent_conf_quota",
            "big_return_async",
            &[etf_int(256 * 1024)],
        )
        .expect("big_return_async");
    assert!(
        matches!(out, ExecOutcome::Exception { ref class, ref reason }
            if class == "error" && *reason == etf_atom("system_limit")),
        "oversized return must surface error:system_limit cleanly, got {out:?}"
    );
    // Isolate remains healthy for subsequent small calls!
    let small = iso
        .run_scheduled_etf("reent_conf_quota", "big_return_async", &[etf_int(16)])
        .expect("small return after refusal");
    assert!(matches!(small, ExecOutcome::Value(EtfTerm::Binary(ref b)) if b.len() == 16));
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 7: Mailbox & `receive` `save_cursor` Preservation (Real + Pre-`remove_message`)
// ============================================================================

#[tokio::test]
async fn test_07_mailbox_and_receive_save_cursor_preservation() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // Part A: Real compiled Erlang selective `receive` with normal + priority unread messages
    //         across `Async`, `Fiber`, and `Thread` suspensions (`sleep` + `apply` + `$gen_call`)!
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    node.with_process(async |proc| {
        let obs = proc.pid();
        let srv: Pid = proc
            .apply(
                "erlang",
                "spawn",
                &[
                    proc.node().encode_term(&atom("reent_conf_beam")).unwrap(),
                    proc.node().encode_term(&atom("gen_server_alias")).unwrap(),
                    proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                ],
            )
            .await
            .expect("spawn server");

        for (mode, expected_res) in [("async", 118_i64), ("fiber", 119_i64), ("thread", 120_i64)] {
            let node_cl = proc.node().clone();
            let obs_cl = obs.clone();
            let srv_cl = srv.clone();
            let worker = tokio::spawn(async move {
                node_cl
                    .eval::<(i64, Vec<(Atom, i64)>)>(
                        "reent_conf_beam",
                        "selective_recv_driver",
                        vec![obs_cl, srv_cl],
                        Duration::from_secs(5),
                    )
                    .await
                    .expect("selective_recv_driver")
            });

            let (tag, target_pid, prio_alias): (Atom, Pid, OwnedTerm) = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{mode}: expected ready_for_mail, got {other:?}"),
            };
            assert_eq!(tag, atom("ready_for_mail"));

            // Queue unread normal messages `[n1, n2]` BEFORE `{trigger, Mode}`!
            proc.send(ProcessDest::from(target_pid.clone()), (atom("n"), 1_i64))
                .unwrap();
            proc.send(ProcessDest::from(target_pid.clone()), (atom("n"), 2_i64))
                .unwrap();
            proc.send(
                ProcessDest::from(target_pid.clone()),
                (atom("trigger"), atom(mode)),
            )
            .unwrap();

            // Wait until the reentrant BIF is parked, then send both a normal `n3` AND a
            // `[priority]` message via `erlang:send(PrioAlias, {prio, 9}, [priority])`!
            let parked: Atom = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{mode}: expected parked_in_bif, got {other:?}"),
            };
            assert_eq!(parked, atom("parked_in_bif"));
            proc.send(ProcessDest::from(target_pid), (atom("n"), 3_i64))
                .unwrap();
            let _: OwnedTerm = proc
                .apply(
                    "erlang",
                    "send",
                    &[
                        prio_alias,
                        proc.node().encode_term(&(atom("prio"), 9_i64)).unwrap(),
                        proc.node().encode_term(&vec![atom("priority")]).unwrap(),
                    ],
                )
                .await
                .expect("priority send");

            let (res, drained) = worker.await.expect("join worker");
            assert_eq!(res, expected_res, "{mode}: BIF computed value");
            assert_eq!(
                drained,
                vec![
                    (atom("prio"), 9),
                    (atom("n"), 1),
                    (atom("n"), 2),
                    (atom("n"), 3),
                ],
                "{mode}: priority message must precede FIFO normal messages with zero drops"
            );
        }

        proc.send(ProcessDest::from(srv), atom("stop")).unwrap();
    })
    .await
    .expect("with_process selective recv");
    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // Part B: Focused VM fixture invoking `Async`, `Fiber`, and `Thread` reentrant BIFs inside a
    //         `receive` strictly BEFORE `Opcode::BRemoveMessage` so `save_cursor` stays non-zero
    //         across suspension and `BRemoveMessage` deletes the exact matched message afterward!
    let mut iso = VmIsolate::new();
    let atoms = Arc::clone(iso.atoms());
    let mut patched_mod = load_beam_module(&fx.beam_helper, &atoms).expect("load beam_helper");
    let mut swapped_sites = 0usize;
    let mut insns = patched_mod.insns.to_vec();
    for i in 0..insns.len().saturating_sub(1) {
        let op0 = (insns[i].0 & 0xFF) as u8;
        let op1 = (insns[i + 1].0 & 0xFF) as u8;
        if op0 == Opcode::BRemoveMessage as u8 && op1 == Opcode::BCallExt as u8 {
            // Check whether `BCallExt` targets `reent_conf_recv:pre_rm_park_*`!
            let ext_idx = (insns[i + 1].0 >> 32) as usize;
            if let Some(ext) = patched_mod.ext_calls.get(ext_idx)
                && atoms.resolve(ext.mod_atom).as_deref() == Some("reent_conf_recv")
                && atoms
                    .resolve(ext.fun_atom)
                    .is_some_and(|f| f.starts_with("pre_rm_park_"))
            {
                insns.swap(i, i + 1);
                swapped_sites += 1;
            }
        }
    }
    patched_mod.insns = dreamvm_core_code::CodeSlice::from_slice(&insns);
    assert_eq!(
        swapped_sites, 3,
        "must patch all 3 pre_rm_* functions to invoke reentrant BIF strictly before BRemoveMessage"
    );
    iso.sim_cluster_mut()
        .expect("sim cluster")
        .load_beam_module(patched_mod, 1000, 1000)
        .expect("load pre-remove_message patched module");

    for func in ["pre_rm_async", "pre_rm_fiber", "pre_rm_thread"] {
        let pid = iso.spawn_background_beam_mfa("reent_conf_beam", func, &[]);
        // Enqueue unread `m1`, `m2`, then matched `match_me` (save_cursor == 2!), then `m3`!
        let dir = Arc::clone(iso.dir());
        for tag in ["m1", "m2", "match_me", "m3"] {
            assert!(dir.send_signal(
                pid,
                SignalEnvelope::Message {
                    from: pid,
                    payload: DetachedTerm::immediate(RawWord::atom(atoms.intern(tag))),
                },
            ));
        }
        let sim = iso.sim_cluster_mut().expect("sim");
        let start_wait = Instant::now();
        while !sim.has_completed_record(pid) {
            sim.run_until_quiescent(64, 2_000);
            let next_ms = sim
                .shards
                .iter()
                .map(|s| s.timer_wheel.next_deadline_hint_ms)
                .min()
                .unwrap_or(u64::MAX);
            if next_ms != u64::MAX {
                for shard in &mut sim.shards {
                    shard.advance_timers_to(next_ms);
                }
            } else if !sim.has_completed_record(pid) {
                // `Thread` worker running on OS thread: yield briefly.
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(
                start_wait.elapsed() < Duration::from_secs(3),
                "{func}: timed out waiting for pre-remove_message receive completion"
            );
        }
        let rec = sim.completed_record(pid).expect("completed record");
        let ret = rec
            .normal_return
            .as_ref()
            .unwrap_or_else(|| panic!("{func}: expected normal return, got {rec:?}"));
        let mut h = RegionOwner::with_capacity(64, 0);
        let root = ret.materialize_into(&mut h);
        let scratch = dreamvm_nif::core_codec::TurnByteScratch::new();
        let drained: Vec<Atom> = h
            .with_turn_read(root, |r, bw| {
                let dec = TurnDecoder::new(r, &atoms, &scratch);
                Vec::<Atom>::decode_beam(&dec, bw)
            })
            .expect("valid term")
            .expect("decode list");
        assert_eq!(
            drained,
            vec![atom("m1"), atom("m2"), atom("m3")],
            "{func}: save_cursor must stay at match_me across pre-remove_message reentrant BIF so BRemoveMessage removes ONLY match_me"
        );
    }
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 8: `$gen_call` `CallWait` Parity, Deadline Ties, & Spurious Sleep Wakes
// ============================================================================

#[tokio::test]
async fn test_08_gen_call_parity_deadline_ties_and_spurious_wakes() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // Part A: `[alias | Ref]` replies, legacy PID `{Ref, Reply}`, and `DOWN` termination across all 3 models!
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    node.with_process(async |proc| {
        let alias_srv: Pid = proc
            .apply(
                "erlang",
                "spawn",
                &[
                    proc.node().encode_term(&atom("reent_conf_beam")).unwrap(),
                    proc.node().encode_term(&atom("gen_server_alias")).unwrap(),
                    proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                ],
            )
            .await
            .expect("spawn alias server");
        let legacy_srv: Pid = proc
            .apply(
                "erlang",
                "spawn",
                &[
                    proc.node().encode_term(&atom("reent_conf_beam")).unwrap(),
                    proc.node().encode_term(&atom("gen_server_legacy")).unwrap(),
                    proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                ],
            )
            .await
            .expect("spawn legacy server");

        for (call_fn, n) in [
            ("call_async", 10_i64),
            ("call_fiber", 20_i64),
            ("call_thread", 30_i64),
        ] {
            let r_alias: i64 = proc
                .apply(
                    "reent_conf_call",
                    call_fn,
                    &[
                        proc.node().encode_term(&alias_srv).unwrap(),
                        proc.node().encode_term(&n).unwrap(),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("{call_fn} alias: {e:?}"));
            assert_eq!(r_alias, n + 100);

            let r_legacy: i64 = proc
                .apply(
                    "reent_conf_call",
                    call_fn,
                    &[
                        proc.node().encode_term(&legacy_srv).unwrap(),
                        proc.node().encode_term(&n).unwrap(),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("{call_fn} legacy: {e:?}"));
            assert_eq!(r_legacy, n + 200);

            let crash_srv: Pid = proc
                .apply(
                    "erlang",
                    "spawn",
                    &[
                        proc.node().encode_term(&atom("reent_conf_beam")).unwrap(),
                        proc.node().encode_term(&atom("gen_server_crash")).unwrap(),
                        proc.node().encode_term(&Vec::<i64>::new()).unwrap(),
                    ],
                )
                .await
                .expect("spawn crash server");
            let caught: (Atom, Atom, (Atom, Atom), OwnedTerm) = proc
                .apply(
                    "reent_conf_beam",
                    "catch_call",
                    &[
                        proc.node().encode_term(&atom("reent_conf_call")).unwrap(),
                        proc.node().encode_term(&atom(call_fn)).unwrap(),
                        proc.node()
                            .encode_term(&vec![
                                proc.node().encode_term(&crash_srv).unwrap(),
                                proc.node().encode_term(&n).unwrap(),
                            ])
                            .unwrap(),
                    ],
                )
                .await
                .expect("catch_call crash_srv");
            assert_eq!(
                (caught.0, caught.1, caught.2),
                (
                    atom("raised"),
                    atom("exit"),
                    (atom("shutdown"), atom("srv_crashed"))
                ),
                "{call_fn}: server DOWN must raise exit:Reason"
            );
        }

        proc.send(ProcessDest::from(alias_srv), atom("stop"))
            .unwrap();
        proc.send(ProcessDest::from(legacy_srv), atom("stop"))
            .unwrap();
    })
    .await
    .expect("with_process gen_call parity");
    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // Part B: Focused `SimCluster` proofs for:
    //   (1) Post-timeout signal-drain tie-break (queued reply wins over expired `TIMER_KIND_CALL_DEADLINE`),
    //   (2) `CallWait` deadline staying armed across a nested `apply_beam` inside the same activation,
    //   (3) Spurious / colliding sleep wakes on `Async` and `Fiber` reentrant BIFs not resuming early!
    let mut iso = VmIsolate::new();
    iso.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
    let atoms = Arc::clone(iso.atoms());
    let dir = Arc::clone(iso.dir());

    {
        let sim = iso.sim_cluster_mut().expect("sim");

        // (1) & (2): Arm a 40ms `CallWait`, run a nested `apply_beam` on the SAME activation,
        //            then verify the deadline STILL fires at 40ms (AND in a second actor verify a
        //            queued reply wins the post-timeout tie-break)!
        let silent_srv = sim.spawn_async_future(|handle| async move {
            loop {
                let _ = handle.recv().await;
            }
        });
        let nested_deadline_caller = sim.spawn_async_future(move |handle| async move {
            let mut req = Box::pin(handle.call_gen_server_timeout(
                silent_srv,
                DetachedTerm::immediate(RawWord::small(1)),
                CallDeadline::RelativeMs(40),
            ));
            // Poll once to arm the `CallWait` + `TIMER_KIND_CALL_DEADLINE` at t=40ms.
            core::future::poll_fn(|cx| {
                let _ = req.as_mut().poll(cx);
                core::task::Poll::Ready(())
            })
            .await;
            // Perform a nested same-pid BEAM `apply` inside the SAME activation!
            let _ = handle
                .apply_beam(
                    "reent_conf_beam",
                    "add_with_self",
                    vec![
                        DetachedTerm::immediate(RawWord::small(10)),
                        DetachedTerm::immediate(RawWord::small(20)),
                    ],
                )
                .await;
            match req.await {
                Err(dreamvm_core_actor::CallWaitErr::Timeout) => RawWord::small(404),
                Ok(_) => RawWord::small(-1),
                Err(_) => RawWord::small(-2),
            }
        });
        let drain_ready_no_clock = |sim: &mut SimCluster| {
            for _ in 0..2_000 {
                let mut progressed = false;
                for shard in &mut sim.shards {
                    shard.drain_spawns_and_signals();
                    if shard.step_one_turn(64) {
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
            }
        };
        let advance_all = |sim: &mut SimCluster, target_ms: u64| {
            for shard in &mut sim.shards {
                shard.advance_timers_to(target_ms);
            }
        };
        drain_ready_no_clock(sim);
        let (caller_sched, _, _) = nested_deadline_caller.as_pid().unwrap();
        let t0 = sim.shards[caller_sched as usize].timer_wheel.current_ms;
        assert!(
            !sim.has_completed_record(nested_deadline_caller),
            "nested_deadline_caller completed before advance (t0={t0}, rec={:?}, srv_rec={:?})",
            sim.completed_record(nested_deadline_caller),
            sim.completed_record(silent_srv),
        );
        // At t0+20ms, deadline must NOT have fired yet!
        advance_all(sim, t0 + 20);
        drain_ready_no_clock(sim);
        assert!(
            !sim.has_completed_record(nested_deadline_caller),
            "CallWait deadline must stay armed (not prematurely fired) at t0+20ms (t0={t0}, rec={:?})",
            sim.completed_record(nested_deadline_caller),
        );
        // Advance past t0+40ms -> deadline fires and returns 404!
        let earliest = sim.shards[caller_sched as usize]
            .timer_wheel
            .earliest_active_deadline();
        advance_all(sim, t0 + 50);
        drain_ready_no_clock(sim);
        assert!(
            matches!(
                sim.completed_record(nested_deadline_caller).map(|r| r.normal_return),
                Some(Some(DetachedTerm::Immediate(w))) if w.as_small() == Some(404)
            ),
            "CallWait deadline must remain armed across nested apply and fire at 40ms (t0={t0}, earliest={earliest:?}, now={}, rec={:?})",
            sim.shards[caller_sched as usize].timer_wheel.current_ms,
            sim.completed_record(nested_deadline_caller),
        );

        // Post-timeout tie-break: queued reply in PidSlot beats expired `TIMER_KIND_CALL_DEADLINE`!
        let _ = TIMER_KIND_CALL_DEADLINE;
        let tie_caller = sim.spawn_async_future(move |handle| async move {
            match handle
                .call_gen_server_timeout(
                    silent_srv,
                    DetachedTerm::immediate(RawWord::small(2)),
                    CallDeadline::RelativeMs(20),
                )
                .await
            {
                Ok(DetachedTerm::Immediate(w)) => RawWord::small(w.as_small().unwrap_or(-1)),
                _ => RawWord::small(-999),
            }
        });
        drain_ready_no_clock(sim);
        let (alias_ref, due_ms) = {
            let (tie_sched, _, slot_idx) = tie_caller.as_pid().unwrap();
            let shard = &sim.shards[tie_sched as usize];
            let actor = shard.slots[slot_idx as usize].as_ref().unwrap();
            let cw = &actor.exec.cold_suspended.as_ref().unwrap().call_waits[0];
            (
                cw.alias_ref,
                shard.timer_wheel.next_deadline_hint_ms.saturating_add(5),
            )
        };
        let reply_sig = {
            let mut h = RegionOwner::with_capacity(16, 0);
            let ref_w = dreamvm_core_actor::kernel::alloc_local_ref_on_owner(&mut h, alias_ref);
            let tup_w = h.try_alloc_tuple(&[ref_w, RawWord::small(888)]).unwrap();
            SignalEnvelope::Message {
                from: silent_srv,
                payload: DetachedTerm::from_owner(&mut h, tup_w),
            }
        };
        assert!(dir.send_signal(tie_caller, reply_sig));
        advance_all(sim, due_ms);
        drain_ready_no_clock(sim);
        assert!(
            matches!(
                sim.completed_record(tie_caller).unwrap().normal_return,
                Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(888)
            ),
            "queued reply must beat expired TIMER_KIND_CALL_DEADLINE"
        );

        // (3) Spurious / colliding sleep wakes on `Async` and `Fiber` reentrant BIFs:
        let base_ms = sim
            .shards
            .iter()
            .map(|s| s.timer_wheel.current_ms)
            .max()
            .unwrap_or(0);
        advance_all(sim, base_ms);
        let async_sleeper = sim.spawn_beam_mfa("reent_conf_sleep", "sleep50_async", &[]);
        let fiber_sleeper = sim.spawn_beam_mfa("reent_conf_sleep", "sleep50_fiber", &[]);
        drain_ready_no_clock(sim);
        assert!(!sim.has_completed_record(async_sleeper));
        assert!(!sim.has_completed_record(fiber_sleeper));

        // Inject spurious `WakeActivation` signals (with both bogus and real-ish ids) at +10ms and +25ms!
        for fake_id in [0_u64, 1, 2, 999_999] {
            let _ = dir.send_signal(
                async_sleeper,
                SignalEnvelope::WakeActivation {
                    activation_id: fake_id,
                },
            );
            let _ = dir.send_signal(
                fiber_sleeper,
                SignalEnvelope::WakeActivation {
                    activation_id: fake_id,
                },
            );
        }
        advance_all(sim, base_ms + 25);
        drain_ready_no_clock(sim);
        assert!(
            !sim.has_completed_record(async_sleeper),
            "spurious wake at +25ms must not prematurely resume 50ms Async sleep"
        );
        assert!(
            !sim.has_completed_record(fiber_sleeper),
            "spurious wake at +25ms must not prematurely resume 50ms Fiber sleep"
        );

        // Advance past +50ms -> both complete cleanly!
        advance_all(sim, base_ms + 60);
        drain_ready_no_clock(sim);
        assert!(matches!(
            sim.completed_record(async_sleeper).unwrap().normal_return,
            Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(501)
        ));
        assert!(matches!(
            sim.completed_record(fiber_sleeper).unwrap().normal_return,
            Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(502)
        ));
    }
    let _ = atoms;
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 9: `erlang:hibernate/0` and `erlang:hibernate/3`
// ============================================================================

#[tokio::test]
async fn test_09_hibernate0_and_hibernate3_with_reentrant_frames() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    HIB3_DROPS_ASYNC.store(0, Ordering::SeqCst);
    HIB3_DROPS_FIBER.store(0, Ordering::SeqCst);
    HIB3_DROPS_THREAD.store(0, Ordering::SeqCst);
    HIB3_THREAD_CANCELLED.store(false, Ordering::SeqCst);

    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(fx.beam_helper.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();

    node.with_process(async |proc| {
        let obs = proc.pid();

        // 1. `hibernate/0` preserves `caller_frames` across Async, Fiber, AND Thread!
        for (func, offset) in [
            ("hib0_async", 1_i64),
            ("hib0_fiber", 2_i64),
            ("hib0_thread", 3_i64),
        ] {
            let n_cl = proc.node().clone();
            let obs_cl = obs.clone();
            let j = tokio::spawn(async move {
                n_cl.eval::<i64>("reent_conf_hib", func, vec![obs_cl], Duration::from_secs(5))
                    .await
                    .unwrap_or_else(|e| panic!("{func}: {e:?}"))
            });
            let hib_pid: Pid = match proc.recv::<(Atom, Pid)>().await {
                Some(Delivery::Info((t, p))) if t == atom("hib0_ready") => p,
                other => panic!("{func}: expected hib0_ready, got {other:?}"),
            };
            tokio::time::sleep(Duration::from_millis(15)).await;
            proc.send(ProcessDest::from(hib_pid), (atom("wake_val"), 10_i64))
                .unwrap();
            let res = j.await.expect("join hib0");
            assert_eq!(
                res,
                50 + offset,
                "{func}: hibernate/0 must preserve caller_frames"
            );
        }

        // 2. `hibernate/3` validation (`257` -> `system_limit`, improper -> `badarg`) inside reentrant BIF!
        for (kind, expected_reason) in [("prop257", "system_limit"), ("improper", "badarg")] {
            let caught: (Atom, Atom, Atom, OwnedTerm) = proc
                .apply(
                    "reent_conf_beam",
                    "catch_call",
                    &[
                        proc.node().encode_term(&atom("reent_conf_hib")).unwrap(),
                        proc.node()
                            .encode_term(&atom("hib3_invalid_async"))
                            .unwrap(),
                        proc.node().encode_term(&vec![atom(kind)]).unwrap(),
                    ],
                )
                .await
                .expect("hib3 validation");
            assert_eq!(
                (caught.0, caught.1, caught.2),
                (atom("raised"), atom("error"), atom(expected_reason)),
                "hib3 {kind} validation mismatch"
            );
        }

        // 3. `hibernate/3` inside nested Async, Fiber, and Thread drops all `caller_frames`,
        //    cancels `ThreadBridge` (releasing `ThreadPermit`), drops `Fiber` & `Async` guards,
        //    and wakes cleanly directly into `hib3_wake_target/2`!
        for (func, tag, drop_counter) in [
            ("hib3_async", "woke_a", &HIB3_DROPS_ASYNC),
            ("hib3_fiber", "woke_f", &HIB3_DROPS_FIBER),
            ("hib3_thread", "woke_t", &HIB3_DROPS_THREAD),
        ] {
            let p: Pid = proc
                .apply(
                    "erlang",
                    "spawn",
                    &[
                        proc.node().encode_term(&atom("reent_conf_hib")).unwrap(),
                        proc.node().encode_term(&atom(func)).unwrap(),
                        proc.node()
                            .encode_term(&vec![
                                proc.node().encode_term(&obs).unwrap(),
                                proc.node().encode_term(&atom(tag)).unwrap(),
                            ])
                            .unwrap(),
                    ],
                )
                .await
                .expect("spawn hib3 worker");

            let entering: (Atom, Pid, Atom) = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{func}: expected hib3_entering, got {other:?}"),
            };
            assert_eq!(entering, (atom("hib3_entering"), p.clone(), atom(tag)));

            // Wait until the RAII drop guard inside the discarded Rust caller frame has run!
            let wait_t = Instant::now();
            while drop_counter.load(Ordering::SeqCst) == 0 {
                assert!(
                    wait_t.elapsed() < Duration::from_secs(3),
                    "{func}: hibernate/3 must drop discarded caller_frames"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(drop_counter.load(Ordering::SeqCst), 1);

            // Wake the hibernated process -> enters `hib3_wake_target/2` directly!
            proc.send(ProcessDest::from(p), atom("wake_now")).unwrap();
            let woke: (Atom, Atom) = match proc.recv().await {
                Some(Delivery::Info(v)) => v,
                other => panic!("{func}: expected hib3_woke, got {other:?}"),
            };
            assert_eq!(woke, (atom("hib3_woke"), atom(tag)));
        }
        assert!(
            HIB3_THREAD_CANCELLED.load(Ordering::SeqCst),
            "hibernate/3 must cancel ThreadBridge so Thread worker observes Cancelled"
        );
    })
    .await
    .expect("with_process hibernate");

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // 4. Verify `hibernate/3` also refunds persistent 1 MiB fiber stack quota on `VmIsolate`!
    let mut iso = VmIsolate::builder()
        .isolate_config(
            IsolateConfig::new(IsolateId(9009)).with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 1_536 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            }),
        )
        .with_beam_module(fx.beam_helper.clone(), "reent_conf_beam")
        .build()
        .expect("hib3 fiber quota isolate");
    iso.code_server()
        .set_sandbox_policy(SandboxPolicy::pure_script().with_allow_reentrant_bifs(true));
    let before_live = iso.isolate_quota_snapshot().expect("quota").processes_bytes;

    let obs_pid = iso.spawn_background_beam_mfa("reent_conf_beam", "wait_stop_only", &[]);
    let worker_pid = {
        let sim = iso.sim_cluster_mut().expect("sim");
        let args = [
            DetachedTerm::immediate(obs_pid),
            DetachedTerm::immediate(RawWord::atom(sim.atoms.intern("iso_hib3"))),
        ];
        sim.spawn_beam_mfa("reent_conf_hib", "hib3_fiber", &args)
    };
    iso.run_with_fuel(100_000).expect("run hib3 fiber isolate");
    // Worker is now hibernated in `hib3_wake_target` and its 1 MiB fiber stack MUST ALREADY be refunded!
    let after_live = iso.isolate_quota_snapshot().expect("quota").processes_bytes;
    assert!(
        after_live < before_live + 256 * 1024,
        "hibernate/3 must refund 1 MiB fiber stack quota immediately when caller_frames drop (before={before_live}, after={after_live})",
    );
    let _ = iso.dir().send_signal(
        worker_pid,
        SignalEnvelope::Message {
            from: obs_pid,
            payload: DetachedTerm::immediate(RawWord::atom(iso.atoms().intern("wake"))),
        },
    );
    iso.run_with_fuel(100_000).expect("wake hib3 fiber isolate");
    assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
}

// ============================================================================
// TEST 10: `VmIsolate` Containment, Quota, & Single-Deadline Shutdown
// ============================================================================

#[test]
fn test_10_vm_isolate_containment_quota_and_single_deadline_shutdown() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // 1. Default `SandboxPolicy::pure_script()` denies direct reentrant BIFs AND `fun_async` callables with `undef`!
    {
        struct DummyAsyncCallable;
        impl NativeCallableObj for DummyAsyncCallable {
            fn arity(&self) -> u8 {
                1
            }
            fn uniq(&self) -> u128 {
                0xC04F_A510
            }
            fn creator_pid(&self) -> RawWord {
                RawWord::nil()
            }
            fn close(&self) {}
            fn is_closed(&self) -> bool {
                false
            }
            fn is_reentrant_async(&self) -> bool {
                true
            }
            fn invoke(
                &self,
                _caller_pid: RawWord,
                _args: &[RawWord],
                _heap: &mut RegionOwner,
                _atoms: &AtomTable,
                _resources: &SharedColdResourceTable,
            ) -> NativeCallableResult {
                panic!("SandboxPolicy must reject reentrant async callable BEFORE invoke!");
            }
        }

        let mut iso = VmIsolate::new();
        iso.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
        iso.code_server()
            .set_sandbox_policy(SandboxPolicy::pure_script());

        // Direct reentrant BIFs denied with `error:undef`:
        for func in ["async_one_shot", "fiber_one_shot", "thread_one_shot"] {
            let out = iso
                .run_scheduled_etf("reent_conf_decode", func, &[etf_int(1)])
                .expect("pure_script direct denial");
            assert!(
                matches!(out, ExecOutcome::Exception { ref class, ref reason }
                    if class == "error" && *reason == etf_atom("undef")),
                "{func}: default PureScript must reject with error:undef, got {out:?}"
            );
        }

        // `fun_async` (`CLOSURE_FLAG_NATIVE_FUN` with `is_reentrant_async() == true`) denied BEFORE `invoke`!
        let atoms = Arc::clone(iso.atoms());
        let cold_ref = iso
            .code_server()
            .resources
            .alloc_native_callable(Arc::new(DummyAsyncCallable));
        let fun_det = {
            let mut h = RegionOwner::with_capacity(32, 0);
            let mod_atom = atoms.intern("dreamvm_native_fun");
            let packed = (u64::from(mod_atom) << 32) | 1;
            h.cold.insert_clone(&cold_ref);
            let cid = cold_ref.id();
            let ch_idx = h.alloc_young(2);
            h.young[ch_idx] = cold_handle_header(cid.kind, cid.generation);
            h.young[ch_idx + 1] = RawWord(u64::from(cid.slot_idx));
            let cold_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, ch_idx);
            let idx = h.alloc_young(3);
            h.young[idx] = RawWord::closure_header(1, CLOSURE_FLAG_NATIVE_FUN);
            h.young[idx + 1] = RawWord(packed);
            h.young[idx + 2] = cold_w;
            DetachedTerm::from_owner(&mut h, RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx))
        };
        let pid = iso.sim_cluster_mut().expect("sim").spawn_beam_mfa(
            "reent_conf_beam",
            "call_ext_fun_from_beam",
            &[fun_det],
        );
        iso.sim_cluster_mut()
            .expect("sim")
            .run_until_quiescent(64, 2_000);
        let rec = iso
            .sim_cluster_ref()
            .expect("sim")
            .completed_record(pid)
            .expect("fun_async denial record");
        assert!(
            matches!(rec.uncaught_exception, Some((_, DetachedTerm::Immediate(r)))
                if r.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("undef")),
            "fun_async must raise error:undef under default PureScript, got {rec:?}"
        );

        // Enable `allow_reentrant_bifs = true` (leaving `allow_reentrant_thread_bifs = false`) on `PureScript`:
        // `Async` & `Fiber` allowed, `Thread` still denied with `undef`, and `send`/`call`/`pdict` denied with `undef`!
        iso.code_server()
            .set_sandbox_policy(SandboxPolicy::pure_script().with_allow_reentrant_bifs(true));
        let ok_a = iso
            .run_scheduled_etf("reent_conf_iso_probe", "async_plus1", &[etf_int(9)])
            .expect("async enabled");
        assert_eq!(ok_a, ExecOutcome::Value(etf_int(10)));
        let no_t = iso
            .run_scheduled_etf("reent_conf_iso_probe", "thread_plus1", &[etf_int(9)])
            .expect("thread still denied");
        assert!(
            matches!(no_t, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("undef")),
            "Thread must still raise undef when allow_reentrant_thread_bifs=false, got {no_t:?}"
        );

        let dummy_target = iso.spawn_background_beam_mfa("reent_conf_beam", "wait_stop_only", &[]);
        let target_etf = {
            let (sched, _, slot) = dummy_target.as_pid().unwrap();
            let id = ((u32::from(sched)) << 20) | slot;
            EtfTerm::Pid(Pid::new(atom("nonode@nohost"), id, 0, 1))
        };
        for op in ["send", "call", "pdict_get", "pdict_put"] {
            let denied = iso
                .run_scheduled_etf(
                    "reent_conf_quota",
                    "pure_script_ops",
                    &[etf_atom(op), target_etf.clone()],
                )
                .expect("pure_script op denial");
            assert!(
                matches!(denied, ExecOutcome::Exception { ref class, ref reason }
                    if class == "error" && *reason == etf_atom("undef")),
                "PureScript must deny {op} with error:undef, got {denied:?}"
            );
        }
        assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
    }

    // 2. Persistent 1 MiB fiber stack quota charge/refusal (`error:system_limit`) & refund!
    {
        let mut iso = VmIsolate::builder()
            .isolate_config(IsolateConfig::new(IsolateId(9010)).with_memory_quota(
                IsolateMemoryQuota {
                    max_total_bytes: 1_536 * 1024, // fits 1 × 1 MiB fiber stack, rejects 2nd nested!
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                },
            ))
            .build()
            .expect("fiber quota isolate");
        iso.code_server()
            .set_sandbox_policy(SandboxPolicy::pure_script().with_allow_reentrant_bifs(true));

        // Sequential calls succeed 5× in a row -> proves 1 MiB refunds on completion!
        for _ in 0..5 {
            let out = iso
                .run_scheduled_etf("reent_conf_quota", "fiber_nested_quota", &[etf_int(1)])
                .expect("single fiber");
            assert_eq!(out, ExecOutcome::Value(etf_int(1)));
        }

        // Nested depth=2 requires 2 × 1 MiB > 1.5 MiB -> raises `error:system_limit`, then refunds!
        let nested_refused = iso
            .run_scheduled_etf("reent_conf_quota", "fiber_nested_quota", &[etf_int(2)])
            .expect("nested fiber refused");
        assert!(
            matches!(nested_refused, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("system_limit")),
            "2nd concurrent 1 MiB fiber stack must fail with error:system_limit, got {nested_refused:?}"
        );
        // After unwind, a single fiber succeeds again (refund verified)!
        let after = iso
            .run_scheduled_etf("reent_conf_quota", "fiber_nested_quota", &[etf_int(1)])
            .expect("fiber after unwind");
        assert_eq!(after, ExecOutcome::Value(etf_int(1)));
        assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
    }

    // 3. `IsolateQuotaAccount` visible on `Thread` workers + hard binary quota refusal!
    {
        let mut iso = VmIsolate::builder()
            .isolate_config(IsolateConfig::new(IsolateId(9011)).with_memory_quota(
                IsolateMemoryQuota {
                    max_total_bytes: 4 * 1024 * 1024,
                    max_binary_bytes: 64 * 1024,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                },
            ))
            .build()
            .expect("thread quota isolate");
        iso.enable_real_time_clock();
        iso.code_server()
            .set_sandbox_policy(SandboxPolicy::trusted_node());

        // Small allocation succeeds and confirms `has_active_isolate_quota() == true` on the OS worker thread!
        let small = iso
            .run_scheduled_etf(
                "reent_conf_quota",
                "thread_check_quota_and_alloc",
                &[etf_int(32)],
            )
            .expect("small thread alloc");
        assert!(
            matches!(small, ExecOutcome::Value(EtfTerm::Tuple(ref elems))
                if elems.len() == 2 && elems[0] == etf_atom("true")),
            "IsolateQuotaAccount must be active on Thread worker, got {small:?}"
        );

        // Hard binary quota refusal (`128 KiB > 64 KiB`) surfaces cleanly as `error:system_limit`!
        let big = iso
            .run_scheduled_etf(
                "reent_conf_quota",
                "thread_check_quota_and_alloc",
                &[etf_int(128 * 1024)],
            )
            .expect("oversized thread alloc");
        assert!(
            matches!(big, ExecOutcome::Exception { ref class, ref reason }
                if class == "error" && *reason == etf_atom("system_limit")),
            "Thread worker binary quota refusal must surface error:system_limit, got {big:?}"
        );
        assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
    }

    // 4a. Single-deadline shutdown on `CoreVm` (`drain_timeout(150ms)`) with wedged 600ms Thread worker:
    {
        WEDGE_VM_ENTERED.store(false, Ordering::SeqCst);
        WEDGE_VM_FINISHED.store(false, Ordering::SeqCst);
        let vm = CoreVm::start(
            CoreVmConfig::new()
                .max_threads(2)
                .drain_timeout(Duration::from_millis(150))
                .with_code_path(CodePath::from_dirs(otp.ebin_dirs().expect("ebin"))),
        )
        .expect("CoreVm starts");
        let pool = Arc::clone(vm.node().thread_pool());
        let n_cl = vm.node().clone();
        let bg = std::thread::spawn(move || {
            let _ = n_cl.eval_beam_blocking::<_, Atom>(
                "reent_conf_wedge",
                "wedged_vm_thread",
                &[] as &[i64],
                Duration::from_secs(3),
            );
        });
        let wait_enter = Instant::now();
        while !WEDGE_VM_ENTERED.load(Ordering::SeqCst) {
            assert!(
                wait_enter.elapsed() < Duration::from_secs(2),
                "wedge worker did not enter"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pool.active_permits(), 1);

        let t0 = Instant::now();
        let out = vm.stop();
        let elapsed = t0.elapsed();
        assert_eq!(
            out,
            CoreShutdownOutcome::TimedOut,
            "must time out on 600ms wedged worker"
        );
        assert!(
            elapsed < Duration::from_millis(450),
            "single-deadline stop(150ms) must return well under 450ms, took {elapsed:?}"
        );
        assert_eq!(
            pool.active_permits(),
            1,
            "ThreadPermit must remain held while detached worker is still sleeping"
        );

        let wait_fin = Instant::now();
        while pool.active_permits() > 0 {
            assert!(
                wait_fin.elapsed() < Duration::from_millis(1500),
                "detached worker must release permit upon finishing"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(WEDGE_VM_FINISHED.load(Ordering::SeqCst));
        let _ = bg.join();
    }

    // 4b. Single-deadline `VmIsolate::stop_with_timeout(150ms)` with wedged 600ms Thread worker:
    {
        WEDGE_ISO_ENTERED.store(false, Ordering::SeqCst);
        WEDGE_ISO_FINISHED.store(false, Ordering::SeqCst);
        let mut iso = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 2,
            multi_threaded: true,
            ..VmIsolateConfig::default()
        });
        let _pid = iso.spawn_background_beam_mfa("reent_conf_wedge", "wedged_iso_thread", &[]);
        let wait_enter = Instant::now();
        while !WEDGE_ISO_ENTERED.load(Ordering::SeqCst) {
            assert!(
                wait_enter.elapsed() < Duration::from_secs(2),
                "iso wedge worker did not enter"
            );
            std::thread::sleep(Duration::from_millis(2));
        }

        let t0 = Instant::now();
        let out = iso.stop_with_timeout(Duration::from_millis(150));
        let elapsed = t0.elapsed();
        assert_eq!(out, VmIsolateShutdownOutcome::TimedOut);
        assert!(
            elapsed < Duration::from_millis(450),
            "VmIsolate::stop_with_timeout(150ms) must return well under 450ms, took {elapsed:?}"
        );

        let wait_fin = Instant::now();
        while !WEDGE_ISO_FINISHED.load(Ordering::SeqCst) {
            assert!(
                wait_fin.elapsed() < Duration::from_millis(1500),
                "detached iso worker did not finish cleanly"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

// ============================================================================
// TEST 11: `ScriptSandbox` Virtual-Clock Sleep, External Wait, & Thread Rejection
// ============================================================================

#[test]
fn test_11_script_sandbox_virtual_clock_and_external_wait() {
    let mut sandbox = ScriptSandbox::builder()
        .with_allow_reentrant_bifs(true)
        .with_allow_reentrant_thread_bifs(true)
        .build()
        .expect("build ScriptSandbox");

    // 1. `BifAsyncCtx::sleep(60s)` completes in < 200ms wall time under virtual clock!
    let t_a = Instant::now();
    let res_a: i64 = sandbox
        .eval_call("reent_conf_script", "sleep60_async", (), 100_000)
        .expect("virtual-clock async sleep60");
    assert_eq!(res_a, 101);
    assert!(
        t_a.elapsed() < Duration::from_millis(200),
        "60s virtual-clock Async sleep took too long: {:?}",
        t_a.elapsed()
    );

    // 2. `BifFiberCtx::sleep(60s)` completes in < 200ms wall time under virtual clock!
    let t_f = Instant::now();
    let res_f: i64 = sandbox
        .eval_call("reent_conf_script", "sleep60_fiber", (), 100_000)
        .expect("virtual-clock fiber sleep60");
    assert_eq!(res_f, 202);
    assert!(
        t_f.elapsed() < Duration::from_millis(200),
        "60s virtual-clock Fiber sleep took too long: {:?}",
        t_f.elapsed()
    );

    // 3. `std::future::pending::<()>()` returns `Err(ScriptEvalError::Blocked)`!
    let blocked =
        sandbox.eval_call::<i64>("reent_conf_script", "pending_external_async", (), 100_000);
    assert_eq!(
        blocked,
        Err(ScriptEvalError::Blocked),
        "external wait with no VM timer must return ScriptEvalError::Blocked"
    );

    // 4. `Thread` BIF rejected with `error:notsup` even when `allow_reentrant_thread_bifs` is true!
    let thr = sandbox.eval_call::<i64>("reent_conf_script", "thread_rejected", (), 100_000);
    assert!(
        matches!(thr, Err(ScriptEvalError::Exception { ref class, ref reason })
            if class == "error" && reason.as_atom() == Some(atom("notsup"))),
        "ScriptSandbox must reject Thread BIFs with error:notsup, got {thr:?}"
    );
}

#[test]
fn test_11b_a_host_stall_cannot_time_out_a_virtual_clock_call() {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::SupervisedActors)
        .with_allow_reentrant_bifs(true)
        .with_beam_module(&compiled_fixtures().beam_helper)
        .build()
        .expect("build ScriptSandbox");
    for (mode, reply) in [("async", 101), ("fiber", 102)] {
        let got: Result<i64, _> =
            sandbox.eval_call("reent_conf_beam", "stalled_call", (atom(mode),), 100_000);
        assert_eq!(got, Ok(reply), "{mode}");
    }
}

// ============================================================================
// TEST 12: `on_owner_down`, Bare `SimCluster`, `+D` Debugger, Quiescence, & Snapshot Rejection
// ============================================================================

#[tokio::test]
async fn test_12_owner_down_bare_vm_debugger_quiescence_and_snapshot() {
    let otp = OtpInstallation::discover().expect("discover OTP");
    let fx = compiled_fixtures();

    // 1. `on_owner_down` lifetime invariant on `Vm` (normal exit AND forced VM teardown):
    {
        let vm = Vm::start(
            VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .with_beam_bytes(fx.beam_helper.clone())
                .drain_timeout(Duration::from_millis(80)),
        )
        .await
        .expect("VM boots");
        let node = vm.node();

        // 1a. Normal Pid exit across Async, Fiber, Thread: 0 on BIF return, 1 on Pid exit!
        node.with_process(async |proc| {
            let obs = proc.pid();
            for mode in ["async", "fiber", "thread"] {
                let counter = Arc::new(AtomicUsize::new(0));
                *lock_unpoisoned(owner_stash()) = Some(OwnerStash {
                    counter: Arc::clone(&counter),
                    held: Vec::new(),
                });
                let (pid, _mon): (Pid, OwnedTerm) = proc
                    .apply(
                        "reent_conf_beam",
                        "spawn_and_report_exit",
                        &[
                            proc.node().encode_term(&atom(mode)).unwrap(),
                            proc.node().encode_term(&obs).unwrap(),
                        ],
                    )
                    .await
                    .expect("spawn_and_report_exit");
                let (tag, got_pid, got_mode): (Atom, Pid, Atom) = match proc.recv().await {
                    Some(Delivery::Info(v)) => v,
                    other => panic!("{mode}: expected owner_allocated, got {other:?}"),
                };
                assert_eq!(
                    (tag, got_pid, got_mode),
                    (atom("owner_allocated"), pid.clone(), atom(mode))
                );

                // BIF has returned, Pid is still alive -> `on_owner_down` MUST NOT have fired!
                assert_eq!(
                    counter.load(Ordering::SeqCst),
                    0,
                    "{mode}: on_owner_down must NOT fire when reentrant BIF returns"
                );

                // Exit Pid normally -> `on_owner_down` fires EXACTLY ONCE!
                proc.send(ProcessDest::from(pid), atom("exit_now")).unwrap();
                let _down = proc.recv::<OwnedTerm>().await;
                let w = Instant::now();
                while counter.load(Ordering::SeqCst) == 0 {
                    assert!(
                        w.elapsed() < Duration::from_secs(2),
                        "{mode}: on_owner_down did not fire"
                    );
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                assert_eq!(
                    counter.load(Ordering::SeqCst),
                    1,
                    "{mode}: on_owner_down must fire exactly once on Pid exit"
                );
                *lock_unpoisoned(owner_stash()) = None;
            }
        })
        .await
        .expect("with_process on_owner_down normal");

        // 1b. Forced VM teardown while owner Pid is still alive -> fires EXACTLY ONCE!
        let teardown_counter = Arc::new(AtomicUsize::new(0));
        *lock_unpoisoned(owner_stash()) = Some(OwnerStash {
            counter: Arc::clone(&teardown_counter),
            held: Vec::new(),
        });
        node.with_process(async |proc| {
            let obs = proc.pid();
            let (_pid, _mon): (Pid, OwnedTerm) = proc
                .apply(
                    "reent_conf_beam",
                    "spawn_and_report_exit",
                    &[
                        proc.node().encode_term(&atom("async")).unwrap(),
                        proc.node().encode_term(&obs).unwrap(),
                    ],
                )
                .await
                .expect("spawn live owner");
            let _ = proc.recv::<(Atom, Pid, Atom)>().await;
            assert_eq!(teardown_counter.load(Ordering::SeqCst), 0);
        })
        .await
        .expect("spawn for forced teardown");

        // A live BEAM process is intentionally still parked in `receive exit_now -> ok end`,
        // so graceful drain times out and forced teardown kills it (firing `on_owner_down` once).
        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::TimedOut);
        assert_eq!(
            teardown_counter.load(Ordering::SeqCst),
            1,
            "on_owner_down must fire exactly once during forced VM teardown"
        );
        *lock_unpoisoned(owner_stash()) = None;
    }

    // 1c. `on_owner_down` on `VmIsolate` across Async, Fiber, Thread:
    {
        let mut iso = VmIsolate::new();
        iso.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
        let atoms = Arc::clone(iso.atoms());
        let dir = Arc::clone(iso.dir());

        for mode in ["async", "fiber", "thread"] {
            let counter = Arc::new(AtomicUsize::new(0));
            *lock_unpoisoned(owner_stash()) = Some(OwnerStash {
                counter: Arc::clone(&counter),
                held: Vec::new(),
            });
            let obs = iso.spawn_background_beam_mfa("reent_conf_beam", "wait_stop_only", &[]);
            let pid = {
                let sim = iso.sim_cluster_mut().expect("sim");
                sim.spawn_beam_mfa(
                    "reent_conf_beam",
                    "hold_owner_then_wait",
                    &[
                        DetachedTerm::immediate(RawWord::atom(atoms.intern(mode))),
                        DetachedTerm::immediate(obs),
                    ],
                )
            };
            // Wait until the BIF returned and `hold_owner_then_wait` entered its receive loop
            // WITHOUT auto-advancing the virtual clock past its `after 3000` clause!
            let wait_alloc = Instant::now();
            loop {
                {
                    let sim = iso.sim_cluster_mut().expect("sim");
                    for _ in 0..2_000 {
                        let mut progressed = false;
                        for shard in &mut sim.shards {
                            shard.drain_spawns_and_signals();
                            if shard.step_one_turn(64) {
                                progressed = true;
                            }
                        }
                        if !progressed {
                            break;
                        }
                    }
                }
                let held_len = lock_unpoisoned(owner_stash())
                    .as_ref()
                    .map_or(0, |s| s.held.len());
                if held_len == 1 {
                    let sim = iso.sim_cluster_ref().expect("sim");
                    let (sched, _, slot_idx) = pid.as_pid().unwrap();
                    let is_back_in_beam = !sim.has_completed_record(pid)
                        && sim.shards[sched as usize].slots[slot_idx as usize]
                            .as_ref()
                            .is_some_and(|a| a.exec.cold_suspended.is_none());
                    if is_back_in_beam {
                        break;
                    }
                }
                assert!(
                    wait_alloc.elapsed() < Duration::from_secs(3),
                    "iso {mode}: alloc timeout"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(
                counter.load(Ordering::SeqCst),
                0,
                "VmIsolate {mode}: on_owner_down must NOT fire on BIF return"
            );

            assert!(dir.send_signal(
                pid,
                SignalEnvelope::Message {
                    from: obs,
                    payload: DetachedTerm::immediate(RawWord::atom(atoms.intern("exit_now"))),
                },
            ));
            iso.sim_cluster_mut()
                .expect("sim")
                .run_until_quiescent(64, 2_000);
            assert_eq!(
                counter.load(Ordering::SeqCst),
                1,
                "VmIsolate {mode}: on_owner_down must fire exactly once on Pid exit"
            );
            *lock_unpoisoned(owner_stash()) = None;
        }
        assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
    }

    // 2. Bare `SimCluster` (without host `CoreSubsystemHooks`) raises `error:notsup` BEFORE decode!
    {
        DECODE_CNT_BARE.store(0, Ordering::SeqCst);
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        cs.register_module(load_beam_module(&fx.beam_helper, &atoms).expect("load helper"));
        let mut bare_sim =
            SimCluster::with_code_and_atoms(1, 0xBA2E_0001, Arc::new(cs), Arc::clone(&atoms));

        for func in [
            "bare_counted_async",
            "bare_counted_fiber",
            "bare_counted_thread",
        ] {
            let pid = bare_sim.spawn_beam_mfa(
                "reent_conf_decode",
                func,
                &[DetachedTerm::immediate(RawWord::small(7))],
            );
            bare_sim.run_until_quiescent(64, 2_000);
            let rec = bare_sim.completed_record(pid).expect("bare completed");
            assert!(
                matches!(rec.uncaught_exception, Some((_, DetachedTerm::Immediate(r)))
                    if r.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("notsup")),
                "bare SimCluster {func}: must raise error:notsup, got {rec:?}"
            );
        }
        assert_eq!(
            DECODE_CNT_BARE.load(Ordering::SeqCst),
            0,
            "bare SimCluster rejection must happen BEFORE BeamDecode"
        );
    }

    // 3. `process_info(Pid, current_stacktrace)` & `+D` `erl_debugger:stack_frames/2` during
    //    nested `BEAM -> Async/Fiber/Thread -> BEAM`!
    {
        let vm = Vm::start(
            VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .with_beam_bytes(fx.beam_helper.clone())
                .drain_timeout(Duration::from_millis(80)),
        )
        .await
        .expect("VM boots for debugger");
        let node = vm.node();

        node.with_process(async |proc| {
            let _: OwnedTerm = proc
                .apply(
                    "erts_debug",
                    "set_internal_state",
                    &[
                        proc.node()
                            .encode_term(&atom("available_internal_state"))
                            .unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                    ],
                )
                .await
                .unwrap();
            let _: OwnedTerm = proc
                .apply(
                    "erts_debug",
                    "set_internal_state",
                    &[
                        proc.node().encode_term(&atom("debugger_support")).unwrap(),
                        proc.node().encode_term(&true).unwrap(),
                    ],
                )
                .await
                .unwrap();

            for (mode, expected_tag) in [("async", 11_i64), ("fiber", 22_i64), ("thread", 33_i64)] {
                let obs = proc.pid();
                let n_cl = proc.node().clone();
                let bg = tokio::spawn(async move {
                    n_cl.eval::<(Atom, i64)>(
                        "reent_conf_beam",
                        "outer_dbg_call",
                        vec![
                            n_cl.encode_term(&atom(mode)).unwrap(),
                            n_cl.encode_term(&obs).unwrap(),
                        ],
                        Duration::from_secs(5),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("outer_dbg_call({mode}): {e:?}"))
                });

                let parked_pid = match proc.recv::<(Atom, Pid, i64)>().await {
                    Some(Delivery::Info((t, p, tag)))
                        if t == atom("dbg_parked") && tag == expected_tag =>
                    {
                        p
                    }
                    other => panic!("{mode}: expected dbg_parked, got {other:?}"),
                };

                let _: bool = proc
                    .apply(
                        "erlang",
                        "suspend_process",
                        std::slice::from_ref(&parked_pid),
                    )
                    .await
                    .unwrap();

                // Check `process_info(Pid, current_stacktrace)`:
                let (_, pi_frames): (Atom, Vec<OwnedTerm>) = proc
                    .apply(
                        "erlang",
                        "process_info",
                        &[
                            proc.node().encode_term(&parked_pid).unwrap(),
                            proc.node()
                                .encode_term(&atom("current_stacktrace"))
                                .unwrap(),
                        ],
                    )
                    .await
                    .expect("process_info current_stacktrace");
                let pi_mfs: Vec<(Atom, Atom)> = pi_frames
                    .iter()
                    .filter_map(|f| {
                        f.decode::<(Atom, Atom, OwnedTerm, OwnedTerm)>()
                            .ok()
                            .map(|(m, fun, _, _)| (m, fun))
                    })
                    .collect();
                let idx_inner = pi_mfs
                    .iter()
                    .position(|mf| *mf == (atom("reent_conf_beam"), atom("inner_dbg_park")))
                    .unwrap_or_else(|| panic!("{mode}: missing inner_dbg_park in {pi_mfs:?}"));
                let idx_outer = pi_mfs
                    .iter()
                    .position(|mf| *mf == (atom("reent_conf_beam"), atom("outer_dbg_call")))
                    .unwrap_or_else(|| panic!("{mode}: missing outer_dbg_call in {pi_mfs:?}"));
                assert!(
                    idx_inner < idx_outer,
                    "{mode}: inner must appear above outer: {pi_mfs:?}"
                );

                // Check `+D` `erl_debugger:stack_frames/2` stability across repeated queries:
                let mut prev_ids: Option<Vec<i64>> = None;
                for _query in 0..2 {
                    let raw_frames: Vec<OwnedTerm> = proc
                        .apply(
                            "erl_debugger",
                            "stack_frames",
                            &[
                                proc.node().encode_term(&parked_pid).unwrap(),
                                proc.node().encode_term(&64_i64).unwrap(),
                            ],
                        )
                        .await
                        .expect("erl_debugger:stack_frames");
                    let mut ids = Vec::new();
                    let mut mfas = Vec::new();
                    for f in &raw_frames {
                        let (id, info, _): (i64, OwnedTerm, OwnedTerm) =
                            f.decode().expect("3-tuple frame");
                        ids.push(id);
                        let mfa = info
                            .decode::<BTreeMap<Atom, OwnedTerm>>()
                            .ok()
                            .and_then(|m| {
                                m.get(&atom("function"))?.decode::<(Atom, Atom, i64)>().ok()
                            });
                        mfas.push(mfa);
                    }
                    assert_eq!(*ids.last().unwrap(), 0, "{mode}: frame ID 0 at bottom");
                    for w in ids.windows(2) {
                        assert!(
                            w[0] > w[1],
                            "{mode}: frame IDs must strictly descend: {ids:?}"
                        );
                    }
                    if let Some(ref p_ids) = prev_ids {
                        assert_eq!(
                            p_ids, &ids,
                            "{mode}: frame IDs must stay stable across queries"
                        );
                    }
                    prev_ids = Some(ids);
                    assert_eq!(
                        mfas.first().cloned().flatten(),
                        Some((atom("reent_conf_beam"), atom("inner_dbg_park"), 2))
                    );
                    assert!(
                        mfas.iter()
                            .any(|m| *m
                                == Some((atom("reent_conf_beam"), atom("outer_dbg_call"), 2))),
                        "{mode}: outer_dbg_call must appear in debugger frames: {mfas:?}"
                    );
                }

                let _: bool = proc
                    .apply(
                        "erlang",
                        "resume_process",
                        std::slice::from_ref(&parked_pid),
                    )
                    .await
                    .unwrap();
                proc.send(ProcessDest::from(parked_pid), atom("release_dbg"))
                    .unwrap();
                assert_eq!(bg.await.unwrap(), (atom("outer_wrapped"), expected_tag));
            }
        })
        .await
        .expect("with_process debugger");
        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // 4. Quiescence proof (`cold_suspended.is_none()` & `(hot.gates & SUSPENDED_CONT) == 0`)
    //    AND Snapshot capture rejection while `!caller_frames.is_empty()`!
    {
        let mut iso = VmIsolate::new();
        iso.load_bytes(&fx.beam_helper, "reent_conf_beam").unwrap();
        let atoms = Arc::clone(iso.atoms());

        // 4a. Quiescence proof after returning from Async and Fiber reentrant BIFs back to pure BEAM:
        for (mode, expected) in [("async", 142_i64), ("fiber", 143_i64)] {
            let pid = iso.spawn_background_beam_mfa(
                "reent_conf_beam",
                "call_then_wait_finish",
                &[etf_atom(mode)],
            );
            {
                let sim = iso.sim_cluster_mut().expect("sim");
                sim.run_until_quiescent(64, 2_000);
                let next_ms = sim
                    .shards
                    .iter()
                    .map(|s| s.timer_wheel.current_ms)
                    .max()
                    .unwrap_or(0)
                    + 20;
                for shard in &mut sim.shards {
                    shard.advance_timers_to(next_ms);
                }
                sim.run_until_quiescent(64, 2_000);
            }
            {
                let (sched, _, slot_idx) = pid.as_pid().unwrap();
                let actor = iso.sim_cluster_ref().expect("sim").shards[sched as usize].slots
                    [slot_idx as usize]
                    .as_ref()
                    .expect("live actor");
                assert!(
                    actor.exec.cold_suspended.is_none(),
                    "{mode}: cold_suspended must be None after returning to quiescent pure BEAM"
                );
                assert_eq!(
                    actor.hot.gates & gate_bits::SUSPENDED_CONT,
                    0,
                    "{mode}: SUSPENDED_CONT gate bit must be cleared at quiescence"
                );
            }
            // Finish actor cleanly:
            let fin_det = {
                let mut h = RegionOwner::with_capacity(16, 0);
                let tup = h
                    .try_alloc_tuple(&[RawWord::atom(atoms.intern("finish")), RawWord::small(100)])
                    .unwrap();
                DetachedTerm::from_owner(&mut h, tup)
            };
            assert!(iso.dir().send_signal(
                pid,
                SignalEnvelope::Message {
                    from: pid,
                    payload: fin_det,
                },
            ));
            let sim = iso.sim_cluster_mut().expect("sim");
            sim.run_until_quiescent(64, 2_000);
            assert!(matches!(
                sim.completed_record(pid).unwrap().normal_return,
                Some(DetachedTerm::Immediate(w)) if w.as_small() == Some(expected)
            ));
        }

        // 4b. Snapshot capture fails cleanly while `!caller_frames.is_empty()`!
        let parked_snap_pid =
            iso.spawn_background_beam_mfa("reent_conf_snap", "park_inside_beam", &[]);
        iso.sim_cluster_mut()
            .expect("sim")
            .run_until_quiescent(64, 2_000);
        {
            let (sched, _, slot_idx) = parked_snap_pid.as_pid().unwrap();
            let actor = iso.sim_cluster_ref().expect("sim").shards[sched as usize].slots
                [slot_idx as usize]
                .as_ref()
                .expect("parked snap actor");
            assert!(
                !actor
                    .exec
                    .cold_suspended
                    .as_ref()
                    .expect("cold_suspended active")
                    .caller_frames
                    .is_empty(),
                "caller_frames must be non-empty before snapshot capture test"
            );
        }
        let snap_err = iso
            .capture_snapshot_before_listen()
            .expect_err("snapshot capture must fail while !caller_frames.is_empty()");
        assert!(
            matches!(snap_err, SnapshotCaptureError::ActorCompactionFailed { pid, .. } if pid == parked_snap_pid),
            "expected ActorCompactionFailed for active caller_frames, got {snap_err:?}"
        );
        assert_eq!(iso.stop(), VmIsolateShutdownOutcome::Drained);
    }
}

// --- One deadline per stop and per call ---

static WEDGE_GATE: (Mutex<(bool, bool)>, Condvar) = (Mutex::new((false, false)), Condvar::new());

/// Marks itself entered, then blocks until the test releases it.
#[bif(
    module = "reent_conf_wedge",
    name = "wait_for_gate",
    schedule = "thread"
)]
pub fn reent_conf_wait_for_gate(_cx: &mut BifThreadCtx<'_>) -> Atom {
    let mut gate = WEDGE_GATE.0.lock().unwrap_or_else(PoisonError::into_inner);
    gate.0 = true;
    WEDGE_GATE.1.notify_all();
    while !gate.1 {
        gate = WEDGE_GATE
            .1
            .wait(gate)
            .unwrap_or_else(PoisonError::into_inner);
    }
    atom("released")
}

#[test]
fn wedged_reentrant_bif_detaches_without_extending_deadline() {
    let vm = Vm::start_blocking(VmConfig::new().drain_timeout(Duration::from_millis(40)))
        .expect("VM boots");
    let node = vm.node().clone();
    let caller = std::thread::spawn(move || {
        node.eval_blocking::<Atom>(
            "reent_conf_wedge",
            "wait_for_gate",
            &[] as &[i64],
            Duration::from_secs(30),
        )
    });
    {
        let gate = WEDGE_GATE.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (gate, _) = WEDGE_GATE
            .1
            .wait_timeout_while(gate, Duration::from_secs(10), |gate| !gate.0)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(gate.0, "the BIF starts");
    }

    let release = || {
        WEDGE_GATE
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1 = true;
        WEDGE_GATE.1.notify_all();
    };
    let (stopped_tx, stopped_rx) = std::sync::mpsc::channel();
    let started = Instant::now();
    let stop = std::thread::spawn(move || {
        let outcome = vm.stop_blocking();
        let _ = stopped_tx.send((outcome, started.elapsed()));
    });
    let stopped = stopped_rx.recv_timeout(Duration::from_secs(10));
    // Released either way, so a stop that joins the BIF's thread can finish.
    release();
    stop.join().expect("the stop returns");
    let (outcome, elapsed) = stopped.expect("the stop waited for the wedged BIF");
    assert_eq!(outcome, ShutdownOutcome::TimedOut);
    assert!(elapsed >= Duration::from_millis(40), "took {elapsed:?}");
    assert!(elapsed < Duration::from_millis(400), "took {elapsed:?}");
    assert!(caller.join().expect("caller returns").is_err());
}

/// A `via` registry slower than the call's whole budget.
#[bif(
    module = "reent_conf_slow_registry",
    name = "whereis_name",
    schedule = "thread"
)]
pub fn reent_conf_slow_whereis_name(_cx: &mut BifThreadCtx<'_>, _name: Atom) -> Atom {
    std::thread::sleep(Duration::from_millis(200));
    atom("undefined")
}

#[test]
fn a_registry_lookup_past_the_deadline_is_the_calls_timeout() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let dest = || {
        NodeDest::via(
            atom("reent_conf_slow_registry"),
            OwnedTerm::from_atom(atom("anyone")),
        )
    };
    let timeout = Duration::from_millis(30);
    let called = vm
        .node()
        .call_blocking(dest(), ReentConfSlowRequest, timeout);
    assert!(matches!(called, Err(CallError::Timeout)), "{called:?}");
    for called in vm
        .node()
        .multi_call_blocking([dest(), dest()], ReentConfSlowRequest, timeout)
    {
        let result = called.into_parts().1;
        assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
    }
    let _ = vm.stop_blocking();
}

#[derive(Debug, Encode)]
struct ReentConfSlowRequest;

impl Request for ReentConfSlowRequest {
    type Reply = Atom;
}
