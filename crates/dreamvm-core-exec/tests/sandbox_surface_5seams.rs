#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_core_actor::{DetachedTerm, SlicePreemptionPolicy};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::cluster::ClusterFuelStep;
use dreamvm_core_exec::runtime::{RealDriver, SchedulerRuntime};
use dreamvm_core_exec::{
    AllowedModules, MultiSchedulerPool, SandboxPolicy, SandboxPolicyError, SandboxSurface,
    SimCluster,
};
use dreamvm_core_word::{AtomTable, RawWord};

static SERIAL_SANDBOX_TEST: Mutex<()> = Mutex::new(());

fn compile_erl_to_bytes(scratch_dir: &std::path::Path, mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(scratch_dir).unwrap();
    let erl_path = scratch_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    std::fs::read(scratch_dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn load_module(
    cs: &mut CodeServer,
    atoms: &AtomTable,
    beam_bytes: &[u8],
) -> Arc<dreamvm_core_code::CodeModule> {
    let loaded = load_beam_module(beam_bytes, atoms).expect("load .beam module");
    cs.register_module(loaded)
}

#[test]
fn scheduler_pool_can_run_again_after_clearing_halt() {
    use std::time::Duration;

    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!("dreamvm_pool_halt_{}", std::process::id()));
    let bytes = compile_erl_to_bytes(
        &scratch,
        "pool_halt_probe",
        "-module(pool_halt_probe).\n-export([stop/1, resume/0]).\n\
         stop(Code) -> erlang:halt(Code).\nresume() -> erlang:yield(), 42.\n",
    );
    std::fs::remove_dir_all(scratch).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    load_module(&mut cs, &atoms, &bytes);
    let pool = MultiSchedulerPool::new(1, Arc::new(cs), atoms, 4_000);
    let timeout = Duration::from_secs(2);
    let halt = pool.spawn_beam_mfa(
        "pool_halt_probe",
        "stop",
        &[DetachedTerm::immediate(RawWord::small(23))],
    );
    assert!(pool.wait_for_target_or_halt(halt, timeout));
    assert_eq!(pool.halt_status(), Some(23));

    pool.clear_halt_status();
    let resumed = pool.spawn_beam_mfa("pool_halt_probe", "resume", &[]);
    assert!(pool.wait_for_target_or_halt(resumed, timeout));
    assert_eq!(pool.halt_status(), None);
    let result = pool
        .completed_record(resumed)
        .expect("second run must finish");
    assert!(
        matches!(result.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(42))
    );
}

fn run_call(
    policy: SandboxPolicy,
    modules: &[&[u8]],
    mod_name: &str,
    fun_name: &str,
    args: &[DetachedTerm],
) -> (
    Option<DetachedTerm>,
    Option<(u32, DetachedTerm)>,
    DetachedTerm,
) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    for bytes in modules {
        let _ = load_module(&mut cs, &atoms, bytes);
    }
    cs.set_sandbox_policy_mut(policy);
    let mut cluster = SimCluster::with_code_and_atoms(1, 7, Arc::new(cs), atoms);
    let pid = cluster.spawn_beam_mfa(mod_name, fun_name, args);
    cluster.set_target_actor(Some(pid));
    cluster.run_until_quiescent(4_000, 128);
    let rec = cluster.completed_record(pid).expect("actor must complete");
    (rec.normal_return, rec.uncaught_exception, rec.exit_reason)
}

fn assert_ok_atom(policy: SandboxPolicy, modules: &[&[u8]], mod_name: &str, fun_name: &str) {
    let (norm, exc, exit_reason) = run_call(policy.clone(), modules, mod_name, fun_name, &[]);
    assert!(
        exc.is_none(),
        "{mod_name}:{fun_name}/0 under {:?} crashed: exc={exc:?} exit={exit_reason:?}",
        policy.surface
    );
    assert!(
        matches!(
            norm,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::atom(dreamvm_core_word::ATOM_OK)
        ),
        "{mod_name}:{fun_name}/0 under {:?} returned {norm:?} (exit={exit_reason:?})",
        policy.surface
    );
}

#[test]
fn sandbox_surface_enforces_all_5_seams_and_monotonic_rings_on_real_beam() {
    let _guard = SERIAL_SANDBOX_TEST
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!("dreamvm_s4a_5seams_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let probe_src = r#"-module(s4_probe).
-export([
    id/1,
    pure_suite/0,
    b2t_safe_enforced/0,
    seam1_blocked_probes/0,
    seam2_send_blocked/0,
    seam4_dynamic_and_meta/0,
    seam5_system_info/0,
    actor_ring_ops/0,
    stateful_ring_ops/0,
    virtual_node_ops/0,
    call_helper/0,
    call_disallowed/0,
    check_allowed_introspection/0,
    check_reverse_denied/0,
    spin_forever/0
]).

id(X) -> X.

expect_undef(F) ->
    try F() of
        V -> {unexpected_return, V}
    catch
        error:undef -> undef
    end.

expect_badarg(F) ->
    try F() of
        V -> {unexpected_return, V}
    catch
        error:badarg -> badarg
    end.

pure_suite() ->
    L = ?MODULE:id([3, 2, 1]),
    R = lists:reverse(L, [4, 5]),
    M = maps:put(k, 99, #{a => 1}),
    99 = maps:get(k, M),
    Bin = <<"hello world">>,
    <<"world">> = binary:part(Bin, 6, 5),
    H = erlang:phash2({R, M, Bin}),
    true = is_integer(H),
    <<"hi">> = unicode:characters_to_binary(["h", <<"i">>]),
    LocalExit = try erlang:exit(done) catch exit:done -> caught end,
    caught = LocalExit,
    ok.

b2t_safe_enforced() ->
    %% Uninterned atom encoded in ETF bytes (`131, 100, 0, 19, "s4_unknown_atom_xyz"`).
    UnknownAtomEtf = <<131, 100, 0, 19, "s4_unknown_atom_xyz">>,
    badarg = expect_badarg(fun() -> erlang:binary_to_term(UnknownAtomEtf) end),
    %% Already-existing atom (`ok`) decodes cleanly under forced `[safe]`.
    OkEtf = erlang:term_to_binary(?MODULE:id(ok)),
    ok = erlang:binary_to_term(OkEtf),
    ok.

seam1_blocked_probes() ->
    undef = expect_undef(fun() -> os:type() end),
    undef = expect_undef(fun() -> os:getenv() end),
    undef = expect_undef(fun() -> file:get_cwd() end),
    undef = expect_undef(fun() -> prim_file:read_file(<<"/etc/passwd">>) end),
    undef = expect_undef(fun() -> ets:new(t, [set]) end),
    undef = expect_undef(fun() -> persistent_term:put(k, 1) end),
    undef = expect_undef(fun() -> erts_internal:counters_new(1) end),
    undef = expect_undef(fun() -> atomics:info(0) end),
    undef = expect_undef(fun() -> erlang:spawn(fun() -> ok end) end),
    undef = expect_undef(fun() -> erlang:spawn(?MODULE, pure_suite, []) end),
    undef = expect_undef(fun() -> erlang:self() end),
    undef = expect_undef(fun() -> erlang:node() end),
    undef = expect_undef(fun() -> erlang:nodes() end),
    undef = expect_undef(fun() -> erlang:link(self()) end),
    undef = expect_undef(fun() -> erlang:monitor(process, ?MODULE) end),
    undef = expect_undef(fun() -> erlang:exit(list_to_pid("<0.1.0>"), kill) end),
    undef = expect_undef(fun() -> erlang:register(a, ?MODULE) end),
    undef = expect_undef(fun() -> erlang:whereis(user) end),
    undef = expect_undef(fun() -> erlang:registered() end),
    undef = expect_undef(fun() -> erlang:processes() end),
    undef = expect_undef(fun() -> erlang:ports() end),
    undef = expect_undef(fun() -> erlang:process_info(?MODULE) end),
    undef = expect_undef(fun() -> erlang:process_flag(trap_exit, true) end),
    undef = expect_undef(fun() -> erlang:memory() end),
    undef = expect_undef(fun() -> erlang:statistics(reductions) end),
    undef = expect_undef(fun() -> erlang:halt(0) end),
    undef = expect_undef(fun() -> erlang:display(hi) end),
    undef = expect_undef(fun() -> erlang:open_port({spawn, "id"}, []) end),
    undef = expect_undef(fun() -> erlang:loaded() end),
    undef = expect_undef(fun() -> code:all_loaded() end),
    undef = expect_undef(fun() -> code:get_mode() end),
    undef = expect_undef(fun() -> dreamvm_debug:guardrails() end),
    undef = expect_undef(fun() -> crypto:strong_rand_bytes_nif(16) end),
    undef = expect_undef(fun() -> erlang:put(k, 1) end),
    undef = expect_undef(fun() -> erlang:get() end),
    undef = expect_undef(fun() -> erlang:make_ref() end),
    ok.

seam2_send_blocked() ->
    FakePid = ?MODULE:id(erlang),
    undef = expect_undef(fun() -> FakePid ! hello end),
    undef = expect_undef(fun() -> erlang:send(FakePid, hello) end),
    ok.

seam4_dynamic_and_meta() ->
    MOs = ?MODULE:id(os),
    FType = ?MODULE:id(type),
    %% Dynamic `M:F()` -> `Opcode::BApply`.
    undef = expect_undef(fun() -> MOs:FType() end),
    %% `erlang:apply/3`.
    undef = expect_undef(fun() -> erlang:apply(MOs, FType, []) end),
    %% `erlang:make_fun/3` + `BCallFun` and `erlang:apply/2`.
    ExtFun = erlang:make_fun(MOs, FType, 0),
    undef = expect_undef(fun() -> ExtFun() end),
    undef = expect_undef(fun() -> erlang:apply(ExtFun, []) end),
    %% `erlang:function_exported/3`.
    false = erlang:function_exported(os, type, 0),
    false = erlang:function_exported(ets, new, 2),
    false = erlang:function_exported(erlang, self, 0),
    true = erlang:function_exported(lists, reverse, 2),
    true = erlang:function_exported(?MODULE, pure_suite, 0),
    %% `erlang:module_loaded/1`.
    false = erlang:module_loaded(os),
    false = erlang:module_loaded(code),
    false = erlang:module_loaded(ets),
    true = erlang:module_loaded(?MODULE),
    %% `erlang:is_builtin/3`.
    false = erlang:is_builtin(erlang, halt, 2),
    false = erlang:is_builtin(erlang, self, 0),
    false = erlang:is_builtin(erlang, processes, 0),
    true = erlang:is_builtin(erlang, hd, 1),
    %% `erlang:get_module_info/1,2` allows self module, rejects system modules.
    Exports = erlang:get_module_info(?MODULE, exports),
    true = is_list(Exports),
    badarg = expect_badarg(fun() -> erlang:get_module_info(os, exports) end),
    badarg = expect_badarg(fun() -> erlang:get_module_info(code, exports) end),
    ok.

seam5_system_info() ->
    8 = erlang:system_info(wordsize),
    8 = erlang:system_info({wordsize, internal}),
    8 = erlang:system_info({wordsize, external}),
    little = erlang:system_info(endian),
    "29" = erlang:system_info(otp_release),
    "17.1.1" = erlang:system_info(version),
    badarg = expect_badarg(fun() -> erlang:system_info(process_count) end),
    badarg = expect_badarg(fun() -> erlang:system_info(schedulers) end),
    badarg = expect_badarg(fun() -> erlang:system_info(os_type) end),
    badarg = expect_badarg(fun() -> erlang:system_info(cpu_topology) end),
    badarg = expect_badarg(fun() -> erlang:system_info({allocator, ets_alloc}) end),
    badarg = expect_badarg(fun() -> erlang:system_info(atom_count) end),
    badarg = expect_badarg(fun() -> erlang:system_info(port_count) end),
    ok.

actor_ring_ops() ->
    Self = erlang:self(),
    true = is_pid(Self),
    R = erlang:make_ref(),
    true = is_reference(R),
    undefined = erlang:put(actor_key, 42),
    42 = erlang:get(actor_key),
    Child = erlang:spawn(fun() -> Self ! {pong, self()} end),
    Mon = erlang:monitor(process, Child),
    receive
        {pong, Child} -> ok
    end,
    receive
        {'DOWN', Mon, process, Child, _} -> ok
    end,
    %% Higher-ring primitives remain undef in SupervisedActors!
    undef = expect_undef(fun() -> ets:new(t, [set]) end),
    undef = expect_undef(fun() -> erlang:node() end),
    undef = expect_undef(fun() -> os:type() end),
    undef = expect_undef(fun() -> file:get_cwd() end),
    undef = expect_undef(fun() -> code:all_loaded() end),
    ok.

stateful_ring_ops() ->
    T = ets:new(iso_tab, [set]),
    true = ets:insert(T, {hello, 123}),
    [{hello, 123}] = ets:lookup(T, hello),
    C = erts_internal:counters_new(1),
    ok = counters:add({write_concurrency, C}, 1, 7),
    7 = erts_internal:counters_get(C, 1),
    ok = persistent_term:put(iso_pt, ok),
    ok = persistent_term:get(iso_pt),
    undef = expect_undef(fun() -> erlang:node() end),
    undef = expect_undef(fun() -> os:type() end),
    ok.

virtual_node_ops() ->
    N = erlang:node(),
    true = is_atom(N),
    undef = expect_undef(fun() -> os:type() end),
    undef = expect_undef(fun() -> code:all_loaded() end),
    ok.

call_helper() ->
    5 = s4_helper:add(2, 3),
    ok.

call_disallowed() ->
    undef = expect_undef(fun() -> s4_disallowed:secret() end),
    ok.

check_allowed_introspection() ->
    true = erlang:module_loaded(s4_helper),
    true = erlang:function_exported(s4_helper, add, 2),
    false = erlang:module_loaded(s4_disallowed),
    false = erlang:function_exported(s4_disallowed, secret, 0),
    ok.

check_reverse_denied() ->
    undef = expect_undef(fun() -> lists:reverse([1], [2]) end),
    false = erlang:function_exported(lists, reverse, 2),
    false = erlang:is_builtin(lists, reverse, 2),
    ok.

spin_forever() ->
    spin_forever().
"#;

    let helper_src = r#"-module(s4_helper).
-export([add/2]).
add(A, B) -> A + B.
"#;

    let disallowed_src = r#"-module(s4_disallowed).
-export([secret/0]).
secret() -> 42.
"#;

    let probe_beam = compile_erl_to_bytes(&scratch, "s4_probe", probe_src);
    let helper_beam = compile_erl_to_bytes(&scratch, "s4_helper", helper_src);
    let disallowed_beam = compile_erl_to_bytes(&scratch, "s4_disallowed", disallowed_src);
    let mods = [&probe_beam[..], &helper_beam[..], &disallowed_beam[..]];

    // 1. `PureScript`: all pure ops pass and ALL 5 seams reject forbidden surfaces with `undef`/`badarg`.
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "pure_suite",
    );
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "b2t_safe_enforced",
    );
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "seam1_blocked_probes",
    );
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "seam2_send_blocked",
    );
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "seam4_dynamic_and_meta",
    );
    assert_ok_atom(
        SandboxPolicy::pure_script(),
        &mods,
        "s4_probe",
        "seam5_system_info",
    );

    // 2. Monotonic ladder: `SupervisedActors` < `StatefulIsolate` < `VirtualNode`.
    assert_ok_atom(
        SandboxPolicy::supervised_actors(),
        &mods,
        "s4_probe",
        "actor_ring_ops",
    );
    assert_ok_atom(
        SandboxPolicy::stateful_isolate(),
        &mods,
        "s4_probe",
        "stateful_ring_ops",
    );
    assert_ok_atom(
        SandboxPolicy::virtual_node(),
        &mods,
        "s4_probe",
        "virtual_node_ops",
    );

    // 3. `AllowedModules` allowlist enforcement.
    let allow_policy = SandboxPolicy::pure_script()
        .with_allowed_modules(AllowedModules::allow_only(["s4_probe", "s4_helper"]));
    assert_ok_atom(allow_policy.clone(), &mods, "s4_probe", "call_helper");
    assert_ok_atom(allow_policy.clone(), &mods, "s4_probe", "call_disallowed");
    assert_ok_atom(
        allow_policy,
        &mods,
        "s4_probe",
        "check_allowed_introspection",
    );

    // 4. Custom `BifVisibilityMask` `deny_mfa` override disables a specific static BIF across seams.
    let deny_rev_policy = SandboxPolicy::pure_script().with_mask_override(|mask| {
        assert!(mask.deny_mfa("lists", "reverse", 2));
    });
    assert_ok_atom(deny_rev_policy, &mods, "s4_probe", "check_reverse_denied");

    // 5. Seam 5 fuel & `SlicePreemptionPolicy::Cooperative` rejection below `TrustedNode`.
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let _ = load_module(&mut cs, &atoms, &probe_beam);
    cs.set_sandbox_policy_mut(SandboxPolicy::pure_script().with_max_fuel(Some(5_000)));
    let mut cluster = SimCluster::with_code_and_atoms(1, 1, Arc::new(cs), atoms);
    let coop_err =
        cluster.run_with_fuel_and_policy(2_000, SlicePreemptionPolicy::Cooperative, None);
    assert!(matches!(
        coop_err,
        Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
            surface: SandboxSurface::PureScript,
            ..
        })
    ));

    let spin_pid = cluster.spawn_beam_mfa("s4_probe", "spin_forever", &[]);
    cluster.set_target_actor(Some(spin_pid));
    let preemptive = SlicePreemptionPolicy::Preemptive(std::num::NonZeroU32::new(4_000).unwrap());
    let step = cluster
        .run_with_fuel_and_policy(2_500, preemptive, None)
        .expect("preemptive fuel run allowed");
    assert!(
        matches!(step, ClusterFuelStep::FuelExhausted { .. }),
        "got {step:?}"
    );

    // 6. `SchedulerRuntime` & `MultiSchedulerPool` sandbox policy validation.
    let mut rt = SchedulerRuntime::new(RealDriver::new());
    rt.set_sandbox_surface(SandboxSurface::PureScript);
    assert!(matches!(
        rt.run_until_quiescent_checked(500, 10, SlicePreemptionPolicy::Cooperative, true),
        Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
            surface: SandboxSurface::PureScript,
            ..
        })
    ));

    let pool = MultiSchedulerPool::new(
        1,
        Arc::new(CodeServer::new()),
        Arc::new(AtomTable::with_bootstrap()),
        1_000,
    );
    pool.set_sandbox_surface(SandboxSurface::VirtualNode);
    assert!(matches!(
        pool.validate_fuel_and_preemption(SlicePreemptionPolicy::Cooperative, true),
        Err(SandboxPolicyError::CooperativeUnsupportedWithFuel {
            surface: SandboxSurface::VirtualNode,
            ..
        })
    ));
    assert!(pool.validate_fuel_and_preemption(preemptive, true).is_ok());
    drop(pool);

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn sandbox_dag_flattening_return_send_and_exit_copies_respect_isolate_quota() {
    use dreamvm_core_heap::quota::{
        ExhaustionPolicy, IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
    };

    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!("dreamvm_dag_quota_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let dag_src = r#"-module(dag_quota_probe).
-export([return_dag/0, send_dag/0, exit_dag_multi_watchers/0]).

make_dag(0, Acc) -> Acc;
make_dag(N, Acc) -> make_dag(N - 1, {Acc, Acc}).

return_dag() ->
    make_dag(26, {0, 0}).

send_dag() ->
    Sink = spawn(fun() -> receive _ -> ok end end),
    Dag = make_dag(26, {0, 0}),
    Sink ! Dag,
    ok.

add_monitors(0, _Child) -> ok;
add_monitors(N, Child) ->
    monitor(process, Child),
    add_monitors(N - 1, Child).

exit_dag_multi_watchers() ->
    % Small DAG (~4095 tuples = ~12k words = ~96 KiB flattened) copied across 10 monitors:
    % 1 copy fits under 256 KiB, but 1 + 10 = 11 copies (~1 MiB) must exceed 256 KiB quota.
    Self = self(),
    Child = spawn(fun() ->
        receive go -> exit(make_dag(11, {0, 0})) end
    end),
    add_monitors(10, Child),
    Child ! go,
    receive
        {'DOWN', _, process, Child, _} -> Self
    after 200 ->
        timeout
    end.
"#;
    let beam = compile_erl_to_bytes(&scratch, "dag_quota_probe", dag_src);

    // 1. Normal return of shared exponential DAG under 256 KiB isolate quota terminates cleanly
    //    instead of flattening > 1 GiB.
    {
        let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::TerminateIsolate,
            ..IsolateMemoryQuota::unlimited()
        });
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        load_module(&mut cs, &atoms, &beam);
        let mut cluster = SimCluster::with_code_and_atoms(1, 7, Arc::new(cs), atoms);
        let pid = cluster.spawn_beam_mfa("dag_quota_probe", "return_dag", &[]);
        with_isolate_quota(Some(&acct), || {
            cluster.run_until_quiescent(1_000, 4_000);
        });
        assert!(
            acct.is_terminated_by_quota(),
            "DAG normal return exceeding isolate quota must trigger quota termination instead of OOM"
        );
        let _ = cluster.completed_record(pid);
    }

    // 2. Inter-process send of shared exponential DAG under 256 KiB quota fails with system_limit
    //    / quota termination instead of flattening > 1 GiB.
    {
        let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        load_module(&mut cs, &atoms, &beam);
        let mut cluster = SimCluster::with_code_and_atoms(1, 8, Arc::new(cs), atoms);
        let pid = cluster.spawn_beam_mfa("dag_quota_probe", "send_dag", &[]);
        with_isolate_quota(Some(&acct), || {
            cluster.run_until_quiescent(1_000, 4_000);
        });
        let rec = cluster.completed_record(pid).expect("send_dag must finish");
        assert!(
            rec.uncaught_exception.is_some() || acct.last_refusal_kind().is_some(),
            "DAG send exceeding quota must raise system_limit / record hard refusal, got {rec:?}"
        );
    }

    // 3. `detach_fault_reasons` multiplies reason size by `1 + is_watched + links + monitors`.
    {
        let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        load_module(&mut cs, &atoms, &beam);
        let mut cluster = SimCluster::with_code_and_atoms(1, 9, Arc::new(cs), atoms);
        let _pid = cluster.spawn_beam_mfa("dag_quota_probe", "exit_dag_multi_watchers", &[]);
        with_isolate_quota(Some(&acct), || {
            cluster.run_until_quiescent(2_000, 4_000);
        });
        assert!(
            acct.last_refusal_kind().is_some(),
            "11x multiplied exit reason copies (~1 MiB) must trigger quota refusal under 256 KiB cap"
        );
    }

    let _ = std::fs::remove_dir_all(&scratch);
}
