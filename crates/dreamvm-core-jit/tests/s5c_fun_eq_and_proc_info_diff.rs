#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Stage 5-C 3-way differential verification (`erl` OTP 29.1.2 vs `dreamvm-core-exec`
//! interpreter vs `dreamvm-core-jit` Tier-2 `SharedJitEngine` across 4 schedulers):
//! 1. 0-free-var and N-free-var (including nested boxed tuple free vars) local funs `F`:
//!    `binary_to_term(term_to_binary(F)) =:= F`, `=/=`, `==`, `/=`, dynamic `erlang:'=:='/2`,
//!    `FlatMap` (`<= 32` keys) and `HAMT` (`> 32` keys) lookup/assoc/exact-update/remove,
//!    `BIsEqExact` / `BIsNeExact` / `BGetMapElements` / `BHasMapFields` / `BPutMapExact`
//!    in a 5,000-iteration Tier-2 native JIT loop, process dictionary keys, `--`, and
//!    `erlang:phash2(binary_to_term(term_to_binary(F))) =:= erlang:phash2(F)`.
//! 2. `process_info(Pid, parent | monitors | monitored_by | message_queue_data | last_calls)`
//!    and `process_flag(message_queue_data | save_calls)` + `erlang:process_flag/3` across
//!    `self()` and foreign cross-scheduler `OtherPid`.

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_jit::compiler::SharedJitEngine;
use dreamvm_core_word::{ATOM_TRUE, AtomTable, RawWord};

fn retain_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor()
}

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dreamvm-s5c-jit-diff-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const PROBE_ERL: &str = r#"-module(s5c_probe).
-export([
    run_fun_eq_and_maps/1,
    hot_fun_eq_loop/6,
    run_proc_info_and_flags/1,
    exported_step/1,
    run_ystack_watermark_stress/1
]).

make_zero_fun() ->
    fun(X) -> X + 10 end.

make_zero_fun_other() ->
    fun(X) -> X + 11 end.

make_boxed_fun(A, BoxedTuple, Bin) ->
    fun(Y) -> {A, BoxedTuple, Bin, Y} end.

build_hamt(0, Acc) ->
    Acc;
build_hamt(K, Acc) ->
    build_hamt(K - 1, maps:put({noise_key, K}, K * 10, Acc)).

%% Tier-2 hot loop exercising inline `BIsEqExact`, `BIsNeExact`, `BGetMapElements`,
%% `BHasMapFields`, and `BPutMapExact` over round-tripped wire funs!
hot_fun_eq_loop(0, _F0, _D0, _FN, _DN, Acc) ->
    Acc;
hot_fun_eq_loop(I, F0, D0, FN, DN, {SmallM, HamtM, Sum}) ->
    Eq0 = (D0 =:= F0) andalso not (D0 =/= F0),
    EqN = (DN =:= FN) andalso not (DN =/= FN),
    Cross = (D0 =/= FN) andalso not (D0 =:= FN),
    case {Eq0, EqN, Cross, SmallM, HamtM} of
        {true, true, true, #{D0 := V0, DN := VN}, #{D0 := HV0, DN := HVN}}
          when is_map_key(D0, SmallM), is_map_key(DN, HamtM) ->
            SmallM2 = SmallM#{D0 := V0 + 1, DN := VN + 2},
            hot_fun_eq_loop(I - 1, F0, D0, FN, DN, {SmallM2, HamtM, Sum + HV0 + HVN})
    end.

run_fun_eq_and_maps(Iters) ->
    F0 = make_zero_fun(),
    F0Other = make_zero_fun_other(),
    Boxed = {nested, {pair, 42, -99}, [a, b, c]},
    FN = make_boxed_fun(alpha, Boxed, <<"payload">>),
    FNDiff = make_boxed_fun(alpha, {nested, {pair, 43, -99}, [a, b, c]}, <<"payload">>),

    D0 = erlang:binary_to_term(erlang:term_to_binary(F0)),
    DN = erlang:binary_to_term(erlang:term_to_binary(FN)),

    %% 1. Exact/arith equality, dynamic BIFs, phash2, pdict, and list `--`.
    TrueChecks = [
        D0 =:= F0,
        not (D0 =/= F0),
        D0 == F0,
        not (D0 /= F0),
        DN =:= FN,
        not (DN =/= FN),
        DN == FN,
        not (DN /= FN),
        erlang:apply(erlang, '=:=', [D0, F0]),
        erlang:apply(erlang, '=:=', [DN, FN]),
        not erlang:apply(erlang, '=/=', [DN, FN]),
        not (D0 =:= F0Other),
        not (DN =:= FNDiff),
        erlang:phash2(D0) =:= erlang:phash2(F0),
        erlang:phash2(DN) =:= erlang:phash2(FN),
        erlang:phash2(D0, 1000000) =:= erlang:phash2(F0, 1000000),
        erlang:phash2(DN, 1000000) =:= erlang:phash2(FN, 1000000),
        D0(5) =:= 15,
        DN(ok) =:= {alpha, Boxed, <<"payload">>, ok}
    ],

    undefined = erlang:put(F0, zero_val),
    undefined = erlang:put(FN, boxed_val),
    PdictChecks = [
        erlang:get(D0) =:= zero_val,
        erlang:get(DN) =:= boxed_val,
        erlang:put(D0, zero_val_2) =:= zero_val,
        erlang:erase(D0) =:= zero_val_2,
        erlang:erase(DN) =:= boxed_val,
        erlang:get(F0) =:= undefined,
        ([F0, FN, keep] -- [DN, D0]) =:= [keep]
    ],

    %% 2. FlatMap (<= 32 keys) and HAMT (> 32 keys: 42 keys total) operations.
    Small0 = #{F0 => 10, FN => 20, extra => 99},
    HamtBase = build_hamt(40, #{}),
    Hamt0 = maps:put(FN, 200, maps:put(F0, 100, HamtBase)),

    MapBifChecks = [
        maps:get(D0, #{F0 => ok}) =:= ok,
        maps:get(DN, #{FN => ok}) =:= ok,
        maps:get(D0, Small0) =:= 10,
        maps:get(DN, Small0) =:= 20,
        erlang:map_get(D0, Small0) =:= 10,
        erlang:map_get(DN, Hamt0) =:= 200,
        maps:get(D0, Hamt0) =:= 100,
        maps:get(DN, Hamt0) =:= 200,
        erlang:is_map_key(D0, Small0),
        erlang:is_map_key(DN, Hamt0),
        erlang:map_size(maps:put(D0, 11, Small0)) =:= 3,
        erlang:map_size(maps:put(DN, 201, Hamt0)) =:= 42,
        maps:get(F0, maps:update(D0, 77, Small0)) =:= 77,
        maps:get(FN, maps:update(DN, 888, Hamt0)) =:= 888,
        erlang:map_size(maps:remove(D0, Small0)) =:= 2,
        erlang:map_size(maps:remove(DN, Hamt0)) =:= 41,
        not erlang:is_map_key(FN, maps:remove(DN, Hamt0))
    ],

    %% 3. Hot Tier-2 loop checks.
    {SmallFinal, _HamtFinal, LoopSum} = hot_fun_eq_loop(Iters, F0, D0, FN, DN, {Small0, Hamt0, 0}),
    #{F0 := FinalV0, FN := FinalVN} = SmallFinal,
    LoopChecks = [
        FinalV0 =:= 10 + Iters,
        FinalVN =:= 20 + (2 * Iters),
        LoopSum =:= 300 * Iters
    ],

    assert_all_true(true_checks, TrueChecks),
    assert_all_true(pdict_checks, PdictChecks),
    assert_all_true(map_bif_checks, MapBifChecks),
    assert_all_true(loop_checks, LoopChecks),
    FinalV0 + FinalVN + LoopSum.

assert_all_true(Tag, List) ->
    assert_all_true(Tag, List, 1).

assert_all_true(_Tag, [], _Idx) ->
    ok;
assert_all_true(Tag, [true | Rest], Idx) ->
    assert_all_true(Tag, Rest, Idx + 1);
assert_all_true(Tag, [Bad | _Rest], Idx) ->
    erlang:error({check_failed, Tag, Idx, Bad}).

has_elem(_Elem, []) ->
    false;
has_elem(Elem, [Elem | _]) ->
    true;
has_elem(Elem, [_ | Rest]) ->
    has_elem(Elem, Rest).

ins_elem(X, []) ->
    [X];
ins_elem(X, [H | T]) when X =< H ->
    [X, H | T];
ins_elem(X, [H | T]) ->
    [H | ins_elem(X, T)].

sort_terms([]) ->
    [];
sort_terms([H | T]) ->
    ins_elem(H, sort_terms(T)).

exported_step(X) ->
    X + 1.

run_proc_info_and_flags(CheckRootUndefined) ->
    Self = self(),
    RootParentOk = case CheckRootUndefined of
        true -> erlang:process_info(Self, parent) =:= {parent, undefined};
        false -> erlang:process_info(whereis(init), parent) =:= {parent, undefined}
    end,

    %% 1. `parent` and `message_queue_data` across self and foreign child.
    SysMqd = erlang:system_info(message_queue_data),
    Child1 = erlang:spawn(fun() ->
        SelfParent = erlang:process_info(self(), parent),
        DefaultMqd = erlang:process_info(self(), message_queue_data),
        Old1 = erlang:process_flag(message_queue_data, off_heap),
        SelfOff = erlang:process_info(self(), message_queue_data),
        Self ! {child1_ready, SelfParent, DefaultMqd, Old1, SelfOff},
        receive
            switch_on_heap ->
                Old2 = erlang:process_flag(message_queue_data, on_heap),
                Self ! {child1_switched, Old2, erlang:process_info(self(), message_queue_data)},
                receive stop -> ok end
        end
    end),
    OuterParent = erlang:process_info(Child1, parent),
    {ChildSelfParent, ChildDefaultMqd, ChildOld1, ChildSelfOff} = receive
        {child1_ready, A1, A2, A3, A4} -> {A1, A2, A3, A4}
    after 5000 ->
        erlang:error(child1_ready_timeout)
    end,
    ForeignOff = erlang:process_info(Child1, message_queue_data),
    Child1 ! switch_on_heap,
    {ChildOld2, ChildSelfOn} = receive
        {child1_switched, B1, B2} -> {B1, B2}
    after 5000 ->
        erlang:error(child1_switched_timeout)
    end,
    ForeignOn = erlang:process_info(Child1, message_queue_data),
    Child1 ! stop,

    ParentAndMqdOk = [
        RootParentOk,
        SysMqd =:= on_heap,
        OuterParent =:= {parent, Self},
        ChildSelfParent =:= {parent, Self},
        ChildDefaultMqd =:= {message_queue_data, on_heap},
        ChildOld1 =:= on_heap,
        ChildSelfOff =:= {message_queue_data, off_heap},
        ForeignOff =:= {message_queue_data, off_heap},
        ChildOld2 =:= off_heap,
        ChildSelfOn =:= {message_queue_data, on_heap},
        ForeignOn =:= {message_queue_data, on_heap}
    ],

    %% 2. Foreign `monitors` and `monitored_by` across processes (named + pid + duplicate + demonitor + alias).
    Target = erlang:spawn(fun Loop() ->
        receive
            {alias_ping, Alias, Val} ->
                Alias ! {alias_pong, Val},
                Loop();
            stop ->
                ok
        end
    end),
    true = erlang:register(s5c_mon_target, Target),

    Holder = erlang:spawn(fun() ->
        R1 = erlang:monitor(process, Target),
        R2 = erlang:monitor(process, Target),
        R3 = erlang:monitor(process, s5c_mon_target),
        SelfMons1 = erlang:process_info(self(), monitors),
        Self ! {holder_ready, R1, R2, R3, SelfMons1},
        receive
            drop_two ->
                true = erlang:demonitor(R1, [flush]),
                true = erlang:demonitor(R3, [flush]),
                Self ! {holder_after_demon, erlang:process_info(self(), monitors)},
                receive
                    test_alias ->
                        Alias = erlang:monitor(process, Target, [{alias, reply_demonitor}]),
                        Self ! {holder_with_alias, Alias, erlang:process_info(self(), monitors)},
                        receive
                            {alias_pong, 77} ->
                                Self ! {holder_after_alias, erlang:process_info(self(), monitors)},
                                receive stop -> ok end
                        end
                end
        end
    end),
    {_R1, _R2, _R3, HolderSelfMons1} = receive
        {holder_ready, HR1, HR2, HR3, HM1} -> {HR1, HR2, HR3, HM1}
    after 5000 ->
        erlang:error(holder_ready_timeout)
    end,
    {monitors, ForeignHolderMons1} = erlang:process_info(Holder, monitors),
    {monitored_by, ForeignTargetMonBy1} = erlang:process_info(Target, monitored_by),

    Holder ! drop_two,
    HolderSelfMons2 = receive
        {holder_after_demon, HM2} -> HM2
    after 5000 ->
        erlang:error(holder_after_demon_timeout)
    end,
    {monitors, ForeignHolderMons2} = erlang:process_info(Holder, monitors),
    {monitored_by, ForeignTargetMonBy2} = erlang:process_info(Target, monitored_by),

    Holder ! test_alias,
    {AliasRef, {monitors, HolderSelfWithAlias}} = receive
        {holder_with_alias, ARef, HM3} -> {ARef, HM3}
    after 5000 ->
        erlang:error(holder_with_alias_timeout)
    end,
    {monitors, ForeignHolderWithAlias} = erlang:process_info(Holder, monitors),
    {monitored_by, ForeignTargetWithAlias} = erlang:process_info(Target, monitored_by),
    Target ! {alias_ping, AliasRef, 77},
    {monitors, HolderSelfAfterAlias} = receive
        {holder_after_alias, HM4} -> HM4
    after 5000 ->
        erlang:error(holder_after_alias_timeout)
    end,
    {monitors, ForeignHolderAfterAlias} = erlang:process_info(Holder, monitors),
    {monitored_by, ForeignTargetAfterAlias} = erlang:process_info(Target, monitored_by),

    Holder ! stop,
    _ = erlang:unregister(s5c_mon_target),
    Target ! stop,

    ExpectedNamed = {process, {s5c_mon_target, erlang:node()}},
    ExpectedPid = {process, Target},
    MonitorsOk = [
        HolderSelfMons1 =:= {monitors, ForeignHolderMons1},
        sort_terms(ForeignHolderMons1) =:= sort_terms([ExpectedPid, ExpectedPid, ExpectedNamed]),
        ForeignTargetMonBy1 =:= [Holder, Holder, Holder],
        HolderSelfMons2 =:= {monitors, [ExpectedPid]},
        ForeignHolderMons2 =:= [ExpectedPid],
        ForeignTargetMonBy2 =:= [Holder],
        sort_terms(HolderSelfWithAlias) =:= sort_terms([ExpectedPid, ExpectedPid]),
        sort_terms(ForeignHolderWithAlias) =:= sort_terms([ExpectedPid, ExpectedPid]),
        ForeignTargetWithAlias =:= [Holder, Holder],
        HolderSelfAfterAlias =:= [ExpectedPid],
        ForeignHolderAfterAlias =:= [ExpectedPid],
        ForeignTargetAfterAlias =:= [Holder]
    ],

    %% 3. `process_flag(save_calls, N)` and `erlang:process_flag(Pid, save_calls, N)` + `last_calls`.
    TracedWorker = erlang:spawn(fun() ->
        DefaultLC = erlang:process_info(self(), last_calls),
        0 = erlang:process_flag(save_calls, 16),
        true = erlang:yield(),
        2 = ?MODULE:exported_step(1),
        self() ! sc_msg,
        receive sc_msg -> ok end,
        receive never_sc_msg -> ok after 1 -> ok end,
        SelfLC = erlang:process_info(self(), last_calls),
        Self ! {sc_phase1, DefaultLC, SelfLC},
        receive
            run_phase2 ->
                11 = ?MODULE:exported_step(10),
                12 = ?MODULE:exported_step(11),
                13 = ?MODULE:exported_step(12),
                14 = ?MODULE:exported_step(13),
                Self ! sc_phase2_done,
                receive stop -> ok end
        end
    end),
    {DefaultLC, {last_calls, SelfCalls1}} = receive
        {sc_phase1, DLC, SLC1} -> {DLC, SLC1}
    after 5000 ->
        erlang:error(sc_phase1_timeout)
    end,
    {last_calls, ForeignCalls1} = erlang:process_info(TracedWorker, last_calls),
    16 = erlang:process_flag(TracedWorker, save_calls, 3),
    {last_calls, ClearedAfterReset} = erlang:process_info(TracedWorker, last_calls),
    TracedWorker ! run_phase2,
    receive
        sc_phase2_done -> ok
    after 5000 ->
        erlang:error(sc_phase2_timeout)
    end,
    {last_calls, WrappedForeignCalls} = erlang:process_info(TracedWorker, last_calls),
    3 = erlang:process_flag(TracedWorker, save_calls, 0),
    OffForeignLC = erlang:process_info(TracedWorker, last_calls),
    TracedWorker ! stop,

    SaveCallsOk = [
        DefaultLC =:= {last_calls, false},
        has_elem({?MODULE, exported_step, 1}, SelfCalls1),
        has_elem('send', SelfCalls1),
        has_elem('receive', SelfCalls1),
        has_elem('timeout', SelfCalls1),
        has_elem({?MODULE, exported_step, 1}, ForeignCalls1),
        ClearedAfterReset =:= [],
        length(WrappedForeignCalls) =:= 3,
        has_elem({?MODULE, exported_step, 1}, WrappedForeignCalls),
        OffForeignLC =:= {last_calls, false}
    ],

    assert_all_true(parent_and_mqd, ParentAndMqdOk),
    assert_all_true(monitors_and_monitored_by, MonitorsOk),
    assert_all_true(save_calls_and_last_calls, SaveCallsOk),
    length(ParentAndMqdOk) * 10000 + length(MonitorsOk) * 100 + length(SaveCallsOk).

alloc_churn(0, Acc) ->
    erlang:phash2(Acc);
alloc_churn(K, Acc) ->
    alloc_churn(K - 1, [{K, K + 1, {nested, K}} | Acc]).

wm_callee(I) ->
    Tab = ets:new(wm_tmp, [set, private]),
    lists:foreach(fun(X) -> ets:insert(Tab, {X, alloc_churn(40, [])}) end, [1, 2, 3, 4]),
    [{1, V1}] = ets:lookup(Tab, 1),
    true = ets:delete(Tab),
    {young_box, I, [I, I + 1, V1]}.

wm_after_gc(Seed) ->
    H = alloc_churn(180, [Seed]),
    {after_gc, H}.

wm_round(I, Acc) ->
    KeepImm = I + 100,
    FreshYoung = wm_callee(I),
    {after_gc, Noise} = wm_after_gc(KeepImm),
    self() ! {wm_verify, FreshYoung},
    receive
        {wm_verify, {young_box, I, [I, INext, V1]}} ->
            Acc + INext + ((Noise + V1) band 15)
    end.

run_ystack_watermark_stress(Rounds) ->
    Seq = lists:seq(1, Rounds),
    lists:foldl(fun(I, Acc) -> wm_round(I, Acc) end, 0, Seq).
"#;

fn compile_probe(dir: &Path) -> Vec<u8> {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erl_path = dir.join("s5c_probe.erl");
    std::fs::write(&erl_path, PROBE_ERL).expect("write s5c_probe.erl");
    let erlc = otp.executable("erlc").expect("erlc");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir).arg(&erl_path);
    let out = dreamvm_test::toolchain::output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join("s5c_probe.beam")).expect("read s5c_probe.beam")
}

fn eval_on_otp(dir: &Path, expr: &str, tag: &str) -> i64 {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    let erl = otp.executable("erl").expect("erl");
    let eval = format!("io:format(\"RESULT|~B~n\", [{expr}]), halt(0).");
    let mut cmd = Command::new(erl);
    cmd.args(["+S", "4:4", "-noshell", "-pa"]).arg(dir).args([
        "-eval",
        &eval,
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ]);
    let out = dreamvm_test::toolchain::output_bounded(&mut cmd, Duration::from_secs(20));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "erl failed for {tag}:\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("RESULT|"))
        .unwrap_or_else(|| panic!("missing RESULT| line for {tag}: {stdout}"))
        .trim()
        .parse::<i64>()
        .expect("parse OTP integer result")
}

fn eval_on_pool(beam_bytes: &[u8], use_jit: bool, fun_name: &str, args: &[DetachedTerm]) -> i64 {
    let _ = retain_bifs();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let fixtures_base =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures");
    for baseline in [
        "otp/erlang",
        "otp/erts_internal",
        "otp/lists",
        "otp/maps",
        "otp/ets",
    ] {
        let bytes = std::fs::read(fixtures_base.join(format!("{baseline}.beam")))
            .expect("read baseline fixture");
        let base_mod = load_beam_module(&bytes, &atoms).expect("load baseline module");
        cs.register_module(base_mod);
    }
    let module = load_beam_module(beam_bytes, &atoms).expect("load s5c_probe.beam");
    let mod_atom = module.name_atom;
    cs.register_module(module);
    let cs = Arc::new(cs);

    let shared_jit = if use_jit {
        Some(SharedJitEngine::new(false).expect("SharedJitEngine"))
    } else {
        None
    };

    let pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 4_000);
    if let Some(jit) = &shared_jit {
        pool.set_custom_beam_factory(Some(jit.custom_beam_factory(4_000)));
        if fun_name == "run_fun_eq_and_maps" || fun_name == "run_ystack_watermark_stress" {
            // Warm up so `s5c_probe` compiles to native Cranelift RX before the main assertion run!
            for _ in 0..8 {
                let warm = pool.spawn_beam_mfa(
                    "s5c_probe",
                    fun_name,
                    &[DetachedTerm::immediate(RawWord::small(64))],
                );
                assert!(pool.wait_for_target_or_halt(warm, Duration::from_secs(10)));
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while {
                let m = cs.get_active(mod_atom).unwrap();
                m.jit_keepalive_ref().is_none()
                    && m.func_jit_slots()
                        .iter()
                        .all(|s| s.rx_entry(Ordering::Acquire) == 0)
            } && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            let m = cs.get_active(mod_atom).unwrap();
            assert!(
                m.jit_keepalive_ref().is_some()
                    || m.func_jit_slots()
                        .iter()
                        .any(|s| s.rx_entry(Ordering::Acquire) != 0),
                "s5c_probe must compile to native Cranelift code under SharedJitEngine"
            );
        }
    }

    let pid = pool.spawn_beam_mfa("s5c_probe", fun_name, args);
    assert!(
        pool.wait_for_target_or_halt(pid, Duration::from_secs(15)),
        "pool timed out on s5c_probe:{fun_name}"
    );
    let rec = pool.completed_record(pid).expect("completed record");
    let ret = rec.normal_return.unwrap_or_else(|| {
        let decoded = micro_oracle_harness::detached_to_etf_with_code(
            &rec.exit_reason,
            &atoms,
            &cs.global_literals(),
            Some(&cs),
        );
        panic!("s5c_probe:{fun_name} faulted (use_jit={use_jit}): {decoded:?}")
    });
    match ret {
        DetachedTerm::Immediate(w) => w
            .as_small()
            .unwrap_or_else(|| panic!("expected small int return, got {w:?}")),
        other => panic!("expected immediate small int return, got {other:?}"),
    }
}

#[test]
fn local_fun_binary_to_term_eq_exact_maps_and_phash2_match_otp_across_interp_and_jit() {
    let scratch = ScratchDir::new("fun-eq");
    let beam_bytes = compile_probe(scratch.path());

    let otp_val = eval_on_otp(
        scratch.path(),
        "s5c_probe:run_fun_eq_and_maps(5000)",
        "fun_eq_otp",
    );
    let interp_val = eval_on_pool(
        &beam_bytes,
        false,
        "run_fun_eq_and_maps",
        &[DetachedTerm::immediate(RawWord::small(5_000))],
    );
    let jit_val = eval_on_pool(
        &beam_bytes,
        true,
        "run_fun_eq_and_maps",
        &[DetachedTerm::immediate(RawWord::small(5_000))],
    );

    assert_eq!(otp_val, (10 + 5_000) + (20 + 10_000) + (300 * 5_000));
    assert_eq!(interp_val, otp_val, "Interpreter diverged from OTP");
    assert_eq!(jit_val, otp_val, "Tier-2 Cranelift JIT diverged from OTP");
}

#[test]
fn process_info_parent_monitors_monitored_by_mqd_and_save_calls_match_otp() {
    let scratch = ScratchDir::new("proc-info");
    let beam_bytes = compile_probe(scratch.path());

    let otp_val = eval_on_otp(
        scratch.path(),
        "s5c_probe:run_proc_info_and_flags(false)",
        "proc_info_otp",
    );
    let interp_val = eval_on_pool(
        &beam_bytes,
        false,
        "run_proc_info_and_flags",
        &[DetachedTerm::immediate(RawWord::atom(ATOM_TRUE))],
    );
    let jit_val = eval_on_pool(
        &beam_bytes,
        true,
        "run_proc_info_and_flags",
        &[DetachedTerm::immediate(RawWord::atom(ATOM_TRUE))],
    );

    assert_eq!(otp_val, 11 * 10_000 + 12 * 100 + 10);
    assert_eq!(interp_val, otp_val, "Interpreter diverged from OTP");
    assert_eq!(jit_val, otp_val, "JIT pool diverged from OTP");
}

#[test]
fn per_func_jit_switch_in_place_preserves_clamped_y_stack_watermark() {
    let scratch = ScratchDir::new("wm-stress");
    let beam_bytes = compile_probe(scratch.path());

    let otp_val = eval_on_otp(
        scratch.path(),
        "s5c_probe:run_ystack_watermark_stress(400)",
        "wm_stress_otp",
    );
    let interp_val = eval_on_pool(
        &beam_bytes,
        false,
        "run_ystack_watermark_stress",
        &[DetachedTerm::immediate(RawWord::small(400))],
    );
    let jit_val = eval_on_pool(
        &beam_bytes,
        true,
        "run_ystack_watermark_stress",
        &[DetachedTerm::immediate(RawWord::small(400))],
    );

    assert_eq!(interp_val, otp_val, "Interpreter diverged from OTP");
    assert_eq!(
        jit_val, otp_val,
        "Per-function JIT switch_in_place watermark diverged from OTP"
    );
}
