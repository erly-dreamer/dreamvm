//! Native code settles each BIF outcome as the interpreter does, without calling the
//! BIF again, and faults where the interpreter faults.

#![forbid(unsafe_code)]

use core::cell::Cell;
use std::sync::Arc;

use crate::JitEngine;
use crate::module_admission::{compile_beam_src, fixture};
use dreamvm_core_actor::{Actor, ExecutionHome, LocalTimerWheel, XRegFile};
use dreamvm_core_bif::yielding::{
    CoreYieldStep, CoreYieldingBif, ExcClass, decline_call, raise_cold_raw, trap_to, yield_core_bif,
};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    CodeModule, CodeServer, FAULT_BAD_ARITH, FAULT_BAD_INSN, FAULT_BAD_MAP_GET, Insn, NUM_F_REGS,
    Opcode,
};
use dreamvm_core_exec::beam_ops::{BeamExecResult, ensure_cold_state, execute_beam_mfa};
use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord};

thread_local! {
    /// Probe calls on this thread.
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

fn count_call() {
    CALLS.set(CALLS.get() + 1);
}

fn fail<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    dreamvm_core_bif::registry::set_error_cause("probe");
    BifRet::err(BifErr::BadArg)
}

/// Fails after allocating more than a small nursery holds.
fn fail_big<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    let _ = env.ctx.heap.alloc_tuple(&[RawWord::small(1); 2_000]);
    BifRet::err(BifErr::BadArg)
}

fn raise<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    raise_cold_raw(ExcClass::Error, args[0].raw())
}

/// Declines its argument unless that is 0, which lets a test resolve the call site.
fn decline<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    if args[0].raw() == RawWord::small(0) {
        return BifRet::ok(args[0]);
    }
    decline_call()
}

/// Traps unless its argument is 0, as [`decline`] does.
fn trap<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    if args[0].raw() == RawWord::small(0) {
        return BifRet::ok(args[0]);
    }
    trap_to("bif_probe_calls", "trapped", &[args[0].raw()])
}

struct Doubled;

impl CoreYieldingBif for Doubled {
    fn step(
        &mut self,
        _: &mut BifCtx<'_>,
        _: &AtomTable,
        _: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        _: u32,
    ) -> CoreYieldStep {
        let value = roots[0].as_small().expect("a small");
        CoreYieldStep::Complete {
            result: RawWord::small(value * 2),
            reductions: 1,
        }
    }
}

fn yields<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    let mut roots = ProcWordVec::new_in(OriginAlloc::new());
    roots.push(args[0].raw());
    yield_core_bif(Box::new(Doubled), roots)
}

macro_rules! probes {
    ($(($module:literal, $name:literal, $func:path)),* $(,)?) => {
        $(dreamvm_core_code::inventory::submit! {
            CoreBifRegistration {
                module: $module,
                function: $name,
                arity: 1,
                base_cost: 1,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $func,
                native_impl: "test",
                origin: module_path!(),
                reentrant: None,
            }
        })*
    };
}

probes![
    ("erlang", "probe_fail", fail),
    ("erlang", "probe_fail_big", fail_big),
    ("erlang", "probe_raise", raise),
    ("erlang", "probe_decline", decline),
    ("erlang", "probe_trap", trap),
    ("erlang", "probe_yield", yields),
];

const PROBES: [&str; 5] = ["fail", "fail_big", "raise", "decline", "yield"];

/// `body_P(X)` and `guard_P(X)` call `erlang:probe_P/1` by `bif` instructions, which the
/// Erlang compiler only emits for the BIFs it knows.
fn bif_sites_source() -> String {
    let names = [&PROBES[..], &["trap"]].concat();
    let exports: Vec<_> = names
        .iter()
        .map(|p| format!("{{body_{p},1}},{{guard_{p},1}}"))
        .collect();
    let mut src = format!(
        "{{module, bif_probe_sites}}.\n{{exports, [{}]}}.\n{{attributes, []}}.\n{{labels, {}}}.\n",
        exports.join(","),
        names.len() * 5 + 1
    );
    for (i, p) in names.iter().enumerate() {
        let l = i * 5 + 1;
        src += &format!(
            "{{function, body_{p}, 1, {body}}}.
{{label,{l}}}.
  {{func_info,{{atom,bif_probe_sites}},{{atom,body_{p}}},1}}.
{{label,{body}}}.
  {{bif,probe_{p},{{f,0}},[{{x,0}}],{{x,0}}}}.
  return.
{{function, guard_{p}, 1, {guard}}}.
{{label,{info}}}.
  {{func_info,{{atom,bif_probe_sites}},{{atom,guard_{p}}},1}}.
{{label,{guard}}}.
  {{bif,probe_{p},{{f,{other}}},[{{x,0}}],{{x,0}}}}.
  return.
{{label,{other}}}.
  {{move,{{atom,other_clause}},{{x,0}}}}.
  return.
",
            body = l + 1,
            info = l + 2,
            guard = l + 3,
            other = l + 4,
        );
    }
    src
}

const CALLS_SOURCE: &str = "-module(bif_probe_calls).
-export([fail/1, fail_big/1, raise/1, trap/1, yield/1, decline/1, trapped/1]).
-export([body_fail/1, body_fail_big/1, body_raise/1]).

-define(CAUGHT(Call), try Call catch C:R:S -> {caught, erlang:phash2({C, R, S}), info(S)} end).

fail(X) -> result(?CAUGHT(erlang:probe_fail(X))).
fail_big(X) -> result(?CAUGHT(erlang:probe_fail_big({X, [X]}))).
raise(X) -> result(?CAUGHT(erlang:probe_raise({X, [X]}))).
trap(X) -> erlang:probe_trap(X) + 1.
yield(X) -> erlang:probe_yield(X) + 1.
%% `lists:seq/2` declines a range its Erlang definition rejects.
decline(X) -> result(?CAUGHT(lists:seq(X, 1))).

body_fail(X) -> result(?CAUGHT(bif_probe_sites:body_fail(X))).
body_fail_big(X) -> result(?CAUGHT(bif_probe_sites:body_fail_big({X, [X]}))).
body_raise(X) -> result(?CAUGHT(bif_probe_sites:body_raise({X, [X]}))).

trapped(X) -> X * 3.

%% A small that tells both the exception with its trace and its error_info apart.
result({caught, Hash, true}) -> Hash;
result({caught, Hash, false}) -> -Hash.

info([{_, _, _, [{error_info, _} | _]} | _]) -> true;
info(_) -> false.
";

struct Vm {
    atoms: AtomTable,
    cs: CodeServer,
    jit: JitEngine,
}

impl Vm {
    fn with_probes() -> Self {
        let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
        let mut vm = Self::new();
        for (file, src) in [
            ("bif_probe_sites.S", bif_sites_source()),
            ("bif_probe_calls.erl", CALLS_SOURCE.to_owned()),
        ] {
            let beam = compile_beam_src(file, file, &src);
            let module = load_beam_module(&beam, &vm.atoms).expect("load probe module");
            vm.cs.register_module(module);
        }
        vm
    }

    fn new() -> Self {
        Self {
            atoms: AtomTable::with_bootstrap(),
            cs: CodeServer::new(),
            jit: JitEngine::new(false).expect("host JIT"),
        }
    }

    /// Runs `module:function(args)` in the interpreter and natively, and returns both
    /// outcomes with the number of probe calls each made.
    fn run_both(&mut self, module: &str, function: &str, args: &[RawWord]) -> [(Ended, u32); 2] {
        CALLS.set(0);
        let interpreted = execute_beam_mfa(&self.cs, &self.atoms, module, function, args, 128, 0)
            .expect("export");
        let interpreted = (Ended::from(interpreted), CALLS.take());
        let (native, stats) = self
            .jit
            .execute_beam_mfa_with_stats(&self.cs, &self.atoms, module, function, args, 128, 0)
            .expect("compile");
        assert!(stats.native_turns > 0, "{module}:{function} ran natively");
        let native = (Ended::from(native.expect("export")), CALLS.take());
        [interpreted, native]
    }

    /// Runs `bif_probe_sites:function(7)` natively once its call site is resolved.
    fn resolved_native(&mut self, function: &str) -> (Ended, u32) {
        let module = "bif_probe_sites";
        self.run_both(module, function, &[RawWord::small(0)]);
        let native = self
            .jit
            .execute_beam_mfa(&self.cs, &self.atoms, module, function, SEVEN, 128, 0)
            .expect("compile")
            .expect("export");
        (Ended::from(native), CALLS.take())
    }

    /// Runs one turn of `bif_probe_sites:function(1)` and returns the collections it made
    /// and the probe calls.
    fn turn(&mut self, function: &str, gc_delayed: bool, native: bool) -> (u32, u32) {
        let name = self.atoms.intern("bif_probe_sites");
        let entry = (name, self.atoms.intern(function), 1);
        let (mod_id, pc) = self
            .cs
            .resolve_export(entry.0, entry.1, entry.2)
            .expect("export");
        let module = self.cs.get_arc_by_id(mod_id).expect("module");
        let mut actor = Actor::new_beam(RawWord::pid(1, 1), Arc::clone(module), 128, 0);
        ensure_cold_state(&mut actor.exec.cold_suspended).gc_delayed = gc_delayed;
        actor.hot.pc = pc;
        actor.hot.reds = 1_000;
        actor.hot.x[0] = RawWord::small(1);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
            unreachable!()
        };
        beam.active_mod_id = mod_id;
        CALLS.set(0);
        if native {
            let compiled = self.jit.get_or_compile(&self.cs, mod_id).expect("compile");
            actor.hot.young_top = actor.exec.heap.young_top as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            let mut ctx = crate::helpers::JitTurnCtx::new(crate::helpers::JitRustEnv {
                exec: &mut actor.exec,
                module,
                active_mod_id: mod_id,
                code_server: Some(&self.cs),
                atoms: Some(&self.atoms),
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                xregs: &mut xregs,
                fregs: &mut fregs,
                kernel: None,
                callout_count: 0,
            });
            compiled
                .artifact
                .enter_jit_module(&mut actor.hot, &mut ctx)
                .expect("enter native code");
        } else {
            let mut active_mod_id = mod_id;
            run_turn(&mut InterpTurnEnv {
                raising_bif: None,
                self_pid: actor.hot.pid,
                regs: xregs.regs(),
                x_window,
                fregs: &mut fregs,
                pc: &mut actor.hot.pc,
                reductions_left: &mut actor.hot.reds,
                msg_head: &mut actor.hot.msg_head,
                save_cursor: &mut actor.hot.save_cursor,
                heap: &mut actor.exec.heap,
                gc_reductions: &mut actor.exec.gc_reductions,
                mailbox: &mut actor.exec.mailbox,
                cold_suspended: &mut actor.exec.cold_suspended,
                call_frames: &mut beam.call_frames,
                catch_frames: &mut beam.catch_frames,
                saved_words: &mut beam.saved_words,
                young_stack_watermark: &mut beam.young_stack_watermark,
                ic_table: &mut beam.ic_table,
                module,
                active_mod_id: &mut active_mod_id,
                code_server: Some(&self.cs),
                atoms: Some(&self.atoms),
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
            });
        }
        (actor.exec.heap.gc_count, CALLS.take())
    }
}

/// How a call ended, with immediate words only.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ended {
    Ok(RawWord),
    Raised(RawWord, RawWord),
    /// The fault code and `x0`.
    Fault(u32, RawWord),
}

impl From<BeamExecResult> for Ended {
    fn from(result: BeamExecResult) -> Self {
        match result {
            BeamExecResult::Ok { value, .. } => Self::Ok(value),
            BeamExecResult::Exception { class, reason, .. } => Self::Raised(class, reason),
            BeamExecResult::Fault { actor, code } => Self::Fault(code, actor.hot.x[0]),
        }
    }
}

const SEVEN: &[RawWord] = &[RawWord::small(7)];

#[test]
fn external_calls_settle_every_bif_outcome_after_one_call() {
    let mut vm = Vm::with_probes();
    let lists = load_beam_module(&fixture("lists"), &vm.atoms).expect("load lists");
    vm.cs.register_module(lists);
    let [interpreted, native] = vm.run_both("bif_probe_calls", "decline", SEVEN);
    assert_eq!(native, interpreted);
    assert!(matches!(native.0, Ended::Ok(_)), "{native:?}");
    for (function, expected) in [
        ("fail", None),
        ("fail_big", None),
        ("raise", None),
        ("trap", Some(22)),
        ("yield", Some(15)),
    ] {
        let [interpreted, native] = vm.run_both("bif_probe_calls", function, SEVEN);
        assert_eq!(native, interpreted, "{function}");
        assert_eq!(native.1, 1, "{function}");
        match (native.0, expected) {
            (Ended::Ok(value), Some(expected)) => assert_eq!(value.as_small(), Some(expected)),
            (Ended::Ok(value), None) => assert!(value.as_small().is_some(), "{function}"),
            other => panic!("{function}: {other:?}"),
        }
    }
}

#[test]
fn body_bif_failures_raise_after_one_call_with_the_interpreters_trace() {
    let mut vm = Vm::with_probes();
    for function in ["body_fail", "body_fail_big", "body_raise"] {
        let [interpreted, native] = vm.run_both("bif_probe_calls", function, SEVEN);
        assert_eq!(native, interpreted, "{function}");
        assert_eq!(native.1, 1, "{function}");
        let Ended::Ok(trace) = native.0 else {
            panic!("{function}: {native:?}");
        };
        if function == "body_fail" {
            assert!(trace.as_small() > Some(0), "keeps its error_info");
        }
    }
    let [interpreted, native] = vm.run_both("bif_probe_sites", "body_yield", SEVEN);
    assert_eq!(native, interpreted);
    assert_eq!(native, (Ended::Ok(RawWord::small(14)), 1));
    let [interpreted, native] = vm.run_both("bif_probe_sites", "body_decline", SEVEN);
    assert_eq!(native, interpreted);
    assert_eq!(native.1, 1);
    let native = vm.resolved_native("body_trap");
    assert!(
        matches!(native, (Ended::Fault(FAULT_BAD_INSN, _), 1)),
        "{native:?}"
    );
}

#[test]
fn guard_bif_outcomes_settle_after_one_call() {
    let mut vm = Vm::with_probes();
    let other_clause = RawWord::atom(vm.atoms.intern("other_clause"));
    for (function, value) in [
        ("guard_fail", other_clause),
        ("guard_fail_big", other_clause),
        ("guard_raise", other_clause),
        ("guard_yield", RawWord::small(14)),
    ] {
        let [interpreted, native] = vm.run_both("bif_probe_sites", function, SEVEN);
        assert_eq!(native, interpreted, "{function}");
        assert_eq!(native, (Ended::Ok(value), 1), "{function}");
    }
    // Failing the guard would silently pick another clause.
    for function in ["guard_decline", "guard_trap"] {
        let native = vm.resolved_native(function);
        assert!(
            matches!(native, (Ended::Fault(FAULT_BAD_INSN, _), 1)),
            "{function}: {native:?}"
        );
    }
}

#[test]
fn failed_bifs_settle_alike_under_an_isolate_quota() {
    let mut vm = Vm::with_probes();
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::unlimited());
    for (module, function) in [
        ("bif_probe_calls", "fail"),
        ("bif_probe_calls", "fail_big"),
        ("bif_probe_calls", "body_fail"),
        ("bif_probe_calls", "body_fail_big"),
        ("bif_probe_sites", "guard_fail"),
        ("bif_probe_sites", "guard_fail_big"),
    ] {
        let free = vm.run_both(module, function, SEVEN);
        let limited = with_isolate_quota(Some(&quota), || vm.run_both(module, function, SEVEN));
        assert_eq!(limited[1], limited[0], "{function}");
        assert_eq!(limited[1].0, free[1].0, "{function}");
    }
}

#[test]
fn failed_bifs_do_not_collect_while_gc_is_delayed() {
    let mut vm = Vm::with_probes();
    for (function, collections) in [("body_fail_big", 1), ("guard_fail_big", 0)] {
        vm.turn(function, false, false); // Resolves the call site.
        assert_eq!(
            vm.turn(function, false, true),
            (collections, 1),
            "{function}"
        );
        assert_eq!(vm.turn(function, true, true), (0, 1), "{function}");
    }
}

#[test]
fn small_arithmetic_overflow_keeps_the_destination() {
    let mut vm = Vm::new();
    let (max, min) = ((1i64 << 60) - 1, -(1i64 << 60));
    for (name, insn, lhs, rhs) in [
        ("add", Insn::add_small(0, 0, 1), max, 1),
        ("sub", Insn::sub_small(0, 0, 1), min, 1),
    ] {
        let mut module = CodeModule::new(vm.atoms.intern(name), &[insn, Insn::ret(0)], [], &[], 0);
        module.exports.insert((vm.atoms.intern("run"), 2), 0);
        vm.cs.register_module(module);
        let args = [RawWord::small(lhs), RawWord::small(rhs)];
        for (ended, _) in vm.run_both(name, "run", &args) {
            assert_eq!(ended, Ended::Fault(FAULT_BAD_ARITH, args[0]), "{name}");
        }
        let args = [RawWord::small(5), RawWord::small(3)];
        let expected = RawWord::small(if name == "add" { 8 } else { 2 });
        for (ended, _) in vm.run_both(name, "run", &args) {
            assert_eq!(ended, Ended::Ok(expected), "{name}");
        }
    }
}

#[test]
fn a_missing_descriptor_is_a_bad_instruction() {
    let mut vm = Vm::new();
    for (name, opcode) in [
        ("no_map_op", Opcode::BGetMapElements),
        ("no_bif_site", Opcode::BBifCall),
        ("no_ext_call", Opcode::BCallExt),
        ("no_tagged_tuple", Opcode::BIsTaggedTuple),
    ] {
        let insns = [Insn::pack_ri32(opcode, 0, 0, 9), Insn::ret(0)];
        let mut module = CodeModule::new(vm.atoms.intern(name), &insns, [], &[], 0);
        module.exports.insert((vm.atoms.intern("run"), 1), 0);
        vm.cs.register_module(module);
        for (ended, _) in vm.run_both(name, "run", SEVEN) {
            assert_eq!(ended, Ended::Fault(FAULT_BAD_INSN, SEVEN[0]), "{name}");
        }
    }
}

#[test]
fn a_failed_map_lookup_keeps_its_fault() {
    let mut vm = Vm::new();
    let key = vm.atoms.intern("key");
    let insns = [Insn::pack(Opcode::MapGetAtomIc, 0, 0, 0, key), Insn::ret(0)];
    let mut module = CodeModule::new(vm.atoms.intern("map_get"), &insns, [], &[], 1);
    module.exports.insert((vm.atoms.intern("run"), 1), 0);
    vm.cs.register_module(module);
    for (ended, _) in vm.run_both("map_get", "run", SEVEN) {
        assert_eq!(ended, Ended::Fault(FAULT_BAD_MAP_GET, SEVEN[0]));
    }
}
