//! Native code settles each BIF outcome as the interpreter does, without calling the
//! BIF again, and faults where the interpreter faults.

#![forbid(unsafe_code)]

use core::cell::Cell;
use std::sync::{Arc, OnceLock};

use crate::JitEngine;
use crate::module_admission::{compile_beam_src, fixture};
use dreamvm_core_actor::{Actor, ExecutionHome, LocalTimerWheel, XRegFile};
use dreamvm_core_bif::yielding::{
    CoreYieldStep, CoreYieldingBif, ExcClass, await_dirty_bif_ret, decline_call, raise_cold_raw,
    raise_nif_error_raw, trap_to, yield_core_bif,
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
use dreamvm_core_heap::quota::{
    IsolateMemoryQuota, IsolateQuotaAccount, with_current_isolate_quota, with_isolate_quota,
};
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
    dreamvm_core_bif::registry::set_error_cause("probe_big");
    BifRet::err(BifErr::BadArg)
}

fn raise<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    dreamvm_core_bif::registry::set_error_cause("probe_raise");
    raise_cold_raw(ExcClass::Error, args[0].raw(dreamvm_core_bif::BIF_RAW))
}

/// Raises a term it allocated outside the nursery.
fn raise_big<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    let _ = env.ctx.heap.alloc_tuple(&[RawWord::small(1); 2_000]);
    let reason = env
        .ctx
        .heap
        .alloc_tuple(&[args[0].raw(dreamvm_core_bif::BIF_RAW)]);
    dreamvm_core_bif::registry::set_error_cause("probe_raise");
    raise_cold_raw(ExcClass::Error, reason)
}

fn exit<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    raise_cold_raw(ExcClass::Exit, args[0].raw(dreamvm_core_bif::BIF_RAW))
}

fn throw<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    raise_cold_raw(ExcClass::Throw, args[0].raw(dreamvm_core_bif::BIF_RAW))
}

fn nif_error<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    raise_nif_error_raw(args[0].raw(dreamvm_core_bif::BIF_RAW))
}

fn decline<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    decline_call()
}

fn trap<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    trap_to(
        "bif_probe_calls",
        "trapped",
        &[args[0].raw(dreamvm_core_bif::BIF_RAW)],
    )
}

fn await_dirty<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    await_dirty_bif_ret()
}

struct DeclineLater;

impl CoreYieldingBif for DeclineLater {
    fn step(
        &mut self,
        _: &mut BifCtx<'_>,
        _: &AtomTable,
        _: &mut ColdResourceTable,
        _: &mut ProcWordVec,
        _: u32,
    ) -> CoreYieldStep {
        CoreYieldStep::Decline { reductions: 1 }
    }
}

fn decline_later<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    yield_core_bif(
        Box::new(DeclineLater),
        ProcWordVec::new_in(OriginAlloc::new()),
    )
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
    roots.push(args[0].raw(dreamvm_core_bif::BIF_RAW));
    yield_core_bif(Box::new(Doubled), roots)
}

/// Asks the memory quota for more than it allows and returns whether it refused.
fn exceed_quota() -> bool {
    with_current_isolate_quota(|quota| !quota.check_total_bytes(1 << 40)).unwrap_or(false)
}

/// Fails if the quota refuses its first call, and returns its argument from the next one.
fn refused_once<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    if CALLS.get() == 1 && exceed_quota() {
        return BifRet::err(BifErr::SystemLimit);
    }
    BifRet::ok(args[0])
}

fn refused<'call>(_: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    assert!(exceed_quota());
    BifRet::err(BifErr::SystemLimit)
}

/// Fails with its own error after allocating more than a small nursery holds. Under a quota
/// that cannot grow the heap to take those words, the refusal outranks the error.
fn refused_fail<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, _: &[BifVal<'call>]) -> BifRet<'call> {
    count_call();
    let _ = env.ctx.heap.alloc_tuple(&[RawWord::small(1); 2_000]);
    BifRet::err(BifErr::BadArg)
}

fn refused_yield<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    assert!(exceed_quota());
    yields(env, args)
}

fn refused_trap<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    assert!(exceed_quota());
    trap(env, args)
}

macro_rules! probes {
    ($(($module:literal, $name:literal / $arity:literal, $func:path)),* $(,)?) => {
        $(dreamvm_core_code::inventory::submit! {
            CoreBifRegistration {
                module: $module,
                function: $name,
                arity: $arity,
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
    ("erlang", "probe_fail" / 1, fail),
    ("erlang", "probe_fail_big" / 1, fail_big),
    ("erlang", "probe_fail_big" / 3, fail_big),
    ("erlang", "probe_raise" / 1, raise),
    ("erlang", "probe_raise_big" / 1, raise_big),
    ("erlang", "probe_exit" / 1, exit),
    ("erlang", "probe_throw" / 1, throw),
    ("erlang", "probe_nif_error" / 1, nif_error),
    ("erlang", "probe_decline" / 1, decline),
    ("erlang", "probe_decline_later" / 1, decline_later),
    ("erlang", "probe_trap" / 1, trap),
    ("erlang", "probe_await_dirty" / 1, await_dirty),
    ("erlang", "probe_yield" / 1, yields),
    ("erlang", "probe_refused_once" / 1, refused_once),
    ("erlang", "probe_refused" / 1, refused),
    ("erlang", "probe_refused_fail" / 1, refused_fail),
    ("erlang", "probe_refused_yield" / 1, refused_yield),
    ("erlang", "probe_refused_trap" / 1, refused_trap),
    ("bif_probe_declined", "now" / 1, decline),
    ("bif_probe_declined", "later" / 1, decline_later),
];

const PROBES: [&str; 13] = [
    "fail",
    "fail_big",
    "raise",
    "raise_big",
    "exit",
    "throw",
    "nif_error",
    "decline",
    "decline_later",
    "trap",
    "await_dirty",
    "yield",
    "refused_fail",
];

/// `body_P(X)` and `guard_P(X)` call `erlang:probe_P/1` by `bif` instructions, which the
/// Erlang compiler only emits for the BIFs it knows.
fn bif_sites_source() -> String {
    let exports: Vec<_> = PROBES
        .iter()
        .map(|p| format!("{{body_{p},1}},{{guard_{p},1}}"))
        .collect();
    let mut src = format!(
        "{{module, bif_probe_sites}}.\n{{exports, [{},{{operands,2}}]}}.\n{{attributes, []}}.\n{{labels, {}}}.\n",
        exports.join(","),
        PROBES.len() * 5 + 3
    );
    for (i, p) in PROBES.iter().enumerate() {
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
    let l = PROBES.len() * 5 + 1;
    src += &format!(
        "{{function, operands, 2, {entry}}}.
{{label,{l}}}.
  {{func_info,{{atom,bif_probe_sites}},{{atom,operands}},2}}.
{{label,{entry}}}.
  {{allocate,1,2}}.
  {{move,{{x,1}},{{y,0}}}}.
  {{gc_bif,probe_fail_big,{{f,0}},1,[{{x,0}},{{y,0}},{{literal,{{lit,[1]}}}}],{{x,0}}}}.
  {{deallocate,1}}.
  return.
",
        entry = l + 1,
    );
    src
}

/// Each function returns `ok` when its probe ended exactly as expected.
const CALLS_SOURCE: &str = "-module(bif_probe_calls).
-export([fail/1, fail_big/1, raise/1, raise_big/1, exit/1, throw/1, nif_error/1]).
-export([body_fail/1, body_fail_big/1, body_raise/1, body_raise_big/1, body_exit/1]).
-export([body_throw/1, body_nif_error/1, body_operands/1]).
-export([declined_now/1, declined_later/1, declined_tail/1, seq/1]).
-export([trap/1, trapped/1, yield/1]).
-export([refused_once/1, refused/1, refused_fail/1, refused_yield/1, refused_trap/1]).

-define(CAUGHT(Call), try Call catch C:R:S -> {C, R, hd(S)} end).
-define(INFO(Cause), [{error_info, #{module => erl_erts_errors, cause => Cause}}]).

fail(X) -> is_fail(X, ?CAUGHT(erlang:probe_fail(X))).
fail_big(X) -> T = {X, [X]}, is_fail_big([T], ?CAUGHT(erlang:probe_fail_big(T))).
raise(X) -> T = {X, [X]}, is_raise(T, ?CAUGHT(erlang:probe_raise(T))).
raise_big(X) -> T = {X, [X]}, is_raise_big(T, ?CAUGHT(erlang:probe_raise_big(T))).
exit(X) -> is_class(exit, {X}, ?CAUGHT(erlang:probe_exit({X}))).
throw(X) -> is_class(throw, {X}, ?CAUGHT(erlang:probe_throw({X}))).
nif_error(X) -> is_nif_error({X}, ?CAUGHT(erlang:probe_nif_error({X}))).

body_fail(X) -> is_fail(X, ?CAUGHT(bif_probe_sites:body_fail(X))).
body_fail_big(X) -> T = {X, [X]}, is_fail_big([T], ?CAUGHT(bif_probe_sites:body_fail_big(T))).
body_raise(X) -> T = {X, [X]}, is_raise(T, ?CAUGHT(bif_probe_sites:body_raise(T))).
body_raise_big(X) -> T = {X, [X]}, is_raise_big(T, ?CAUGHT(bif_probe_sites:body_raise_big(T))).
body_exit(X) -> is_class(exit, {X}, ?CAUGHT(bif_probe_sites:body_exit({X}))).
body_throw(X) -> is_class(throw, {X}, ?CAUGHT(bif_probe_sites:body_throw({X}))).
body_nif_error(X) -> is_nif_error({X}, ?CAUGHT(bif_probe_sites:body_nif_error({X}))).
%% An x register, a y register and a literal.
body_operands(X) -> is_fail_big([{X}, [X], {lit, [1]}], ?CAUGHT(bif_probe_sites:operands({X}, [X]))).

is_fail(X, Got) ->
    is({error, badarg, {erlang, probe_fail, [X], ?INFO(probe)}}, Got).
is_fail_big(Args, Got) ->
    is({error, badarg, {erlang, probe_fail_big, Args, ?INFO(probe_big)}}, Got).
is_raise(X, Got) ->
    is({error, X, {erlang, probe_raise, [X], ?INFO(probe_raise)}}, Got).
is_raise_big(X, Got) ->
    is({error, {X}, {erlang, probe_raise_big, [X], ?INFO(probe_raise)}}, Got).
is_class(Class, X, Got) -> is({Class, X}, {element(1, Got), element(2, Got)}).
%% `erlang:nif_error/1` gives no error_info.
is_nif_error(X, Got) -> is({error, X, {erlang, probe_nif_error, [X], []}}, Got).

is(Expected, Expected) -> ok;
is(_, _) -> unexpected.

declined_now(X) -> declined(now, X, ?CAUGHT(bif_probe_declined:now(X))).
declined_later(X) -> declined(later, X, ?CAUGHT(bif_probe_declined:later(X))).
declined_tail(X) -> declined(now, X, ?CAUGHT(tail(X))).
tail(X) -> bif_probe_declined:now(X).

declined(F, X, Got) -> is({error, undef, {bif_probe_declined, F, [X], []}}, Got).

%% `lists:seq/2` declines a range its Erlang definition rejects.
seq(X) -> is({error, function_clause}, try lists:seq(X, 1) catch C:R -> {C, R} end).

trap(X) -> erlang:probe_trap(X) + 1.
trapped(X) -> X * 3.
yield(X) -> erlang:probe_yield(X) + 1.

refused_once(X) -> erlang:probe_refused_once(X) + 1.
refused(X) -> erlang:probe_refused(X) + 1.
refused_fail(X) -> erlang:probe_refused_fail(X) + 1.
refused_yield(X) -> erlang:probe_refused_yield(X) + 1.
refused_trap(X) -> erlang:probe_refused_trap(X) + 1.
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
        static BEAMS: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
        let beams = BEAMS.get_or_init(|| {
            [
                ("bif_probe_sites.S", bif_sites_source()),
                ("bif_probe_calls.erl", CALLS_SOURCE.to_owned()),
            ]
            .map(|(file, src)| compile_beam_src(file, file, &src))
        });
        for beam in beams {
            let module = load_beam_module(beam, &vm.atoms).expect("load probe module");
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

    fn run(&mut self, module: &str, function: &str, native: bool) -> (Ended, u32) {
        CALLS.set(0);
        let (cs, atoms) = (&self.cs, &self.atoms);
        let result = if native {
            let (result, stats) = self
                .jit
                .execute_beam_mfa_with_stats(cs, atoms, module, function, SEVEN, 128, 0)
                .expect("compile");
            assert!(stats.native_turns > 0, "{module}:{function} ran natively");
            result
        } else {
            execute_beam_mfa(cs, atoms, module, function, SEVEN, 128, 0)
        };
        (Ended::from(result.expect("export")), CALLS.take())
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

/// Runs `module:function(7)` in both engines, before and after its call sites are
/// resolved, with and without a memory quota. Every run must make one probe call and end
/// as the returned one did.
fn settled(module: &str, function: &str) -> Ended {
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::unlimited());
    let mut first = None;
    for native in [false, true] {
        for quota in [None, Some(&quota)] {
            let mut vm = Vm::with_probes();
            for state in ["cold", "warm"] {
                let run = with_isolate_quota(quota, || vm.run(module, function, native));
                let case = format!(
                    "{function}: native {native}, {state}, quota {}",
                    quota.is_some()
                );
                assert_eq!(run.1, 1, "{case}: {run:?}");
                assert_eq!(*first.get_or_insert(run.0), run.0, "{case}");
            }
        }
    }
    first.expect("ran")
}

#[test]
fn failed_bifs_raise_the_same_exception_from_every_call_site() {
    let ok = Ended::Ok(RawWord::atom(dreamvm_core_word::ATOM_OK));
    for probe in [
        "fail",
        "fail_big",
        "raise",
        "raise_big",
        "exit",
        "throw",
        "nif_error",
    ] {
        assert_eq!(settled("bif_probe_calls", probe), ok, "{probe}");
        let body = format!("body_{probe}");
        assert_eq!(settled("bif_probe_calls", &body), ok, "{body}");
    }
    assert_eq!(settled("bif_probe_calls", "body_operands"), ok);
}

#[test]
fn external_calls_continue_a_bif_that_traps_or_yields() {
    for (function, value) in [("trap", 22), ("yield", 15)] {
        let expected = Ended::Ok(RawWord::small(value));
        assert_eq!(settled("bif_probe_calls", function), expected, "{function}");
    }
}

#[test]
fn bif_instructions_settle_what_is_neither_a_value_nor_a_failure() {
    let module = "bif_probe_sites";
    for function in ["body_yield", "guard_yield"] {
        let expected = Ended::Ok(RawWord::small(14));
        assert_eq!(settled(module, function), expected, "{function}");
    }
    let undef = Ended::Raised(
        RawWord::atom(dreamvm_core_word::ATOM_ERROR),
        RawWord::atom(dreamvm_core_word::ATOM_UNDEF),
    );
    for function in ["body_decline", "body_decline_later"] {
        assert_eq!(settled(module, function), undef, "{function}");
    }
    // Failing the guard would silently pick another clause.
    for function in [
        "body_trap",
        "body_await_dirty",
        "guard_trap",
        "guard_await_dirty",
        "guard_decline",
        "guard_decline_later",
    ] {
        let ended = settled(module, function);
        assert!(
            matches!(ended, Ended::Fault(FAULT_BAD_INSN, _)),
            "{function}: {ended:?}"
        );
    }
}

#[test]
fn a_failed_guard_bif_picks_the_next_clause() {
    let mut vm = Vm::with_probes();
    let other_clause = Ended::Ok(RawWord::atom(vm.atoms.intern("other_clause")));
    for function in ["guard_fail", "guard_fail_big", "guard_raise", "guard_exit"] {
        for native in [false, true, false, true] {
            let run = vm.run("bif_probe_sites", function, native);
            assert_eq!(run, (other_clause, 1), "{function}, native {native}");
        }
    }
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::unlimited());
    let run = with_isolate_quota(Some(&quota), || {
        vm.run("bif_probe_sites", "guard_fail_big", true)
    });
    assert_eq!(run, (other_clause, 1));
}

#[test]
fn a_declined_call_without_a_definition_is_undefined_after_one_bif_call() {
    for function in ["declined_now", "declined_later", "declined_tail"] {
        let ok = Ended::Ok(RawWord::atom(dreamvm_core_word::ATOM_OK));
        assert_eq!(settled("bif_probe_calls", function), ok, "{function}");
    }
}

#[test]
fn a_declined_call_continues_in_its_loaded_definition() {
    let mut vm = Vm::with_probes();
    let lists = load_beam_module(&fixture("lists"), &vm.atoms).expect("load lists");
    vm.cs.register_module(lists);
    for native in [false, true] {
        let (ended, _) = vm.run("bif_probe_calls", "seq", native);
        assert_eq!(ended, Ended::Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)));
    }
}

/// A refused allocation is retried after a sweep only if the BIF failed: work it has
/// already started must not start twice.
#[test]
fn a_memory_quota_refusal_retries_only_failed_bifs() {
    for native in [false, true] {
        let mut vm = Vm::with_probes();
        let system_limit = Ended::Raised(
            RawWord::atom(dreamvm_core_word::ATOM_ERROR),
            RawWord::atom(vm.atoms.intern("system_limit")),
        );
        for (function, expected) in [
            ("refused_once", (Ended::Ok(RawWord::small(8)), 2)),
            ("refused", (system_limit, 2)),
            ("refused_yield", (Ended::Ok(RawWord::small(15)), 1)),
            ("refused_trap", (Ended::Ok(RawWord::small(22)), 1)),
        ] {
            for state in ["cold", "warm"] {
                let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::default());
                let run = with_isolate_quota(Some(&quota), || {
                    vm.run("bif_probe_calls", function, native)
                });
                assert_eq!(run, expected, "{function}: native {native}, {state}");
            }
        }
    }
}

/// A BIF that fails while the quota refuses the memory it allocated ends the call as
/// `system_limit`, not as its own error. A failed guard BIF keeps no memory, so it still
/// just fails its guard.
#[test]
fn a_memory_quota_refusal_outranks_the_error_of_a_failed_bif() {
    for native in [false, true] {
        let mut vm = Vm::with_probes();
        let system_limit = Ended::Raised(
            RawWord::atom(dreamvm_core_word::ATOM_ERROR),
            RawWord::atom(vm.atoms.intern("system_limit")),
        );
        for (module, function) in [
            ("bif_probe_calls", "refused_fail"),
            ("bif_probe_sites", "body_refused_fail"),
        ] {
            for state in ["cold", "warm"] {
                let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_total_bytes: 4096,
                    ..IsolateMemoryQuota::default()
                });
                let (ended, calls) =
                    with_isolate_quota(Some(&quota), || vm.run(module, function, native));
                let case = format!("{module}:{function}: native {native}, {state}");
                assert_eq!(ended, system_limit, "{case}");
                assert!(calls >= 1, "{case}");
            }
        }
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 4096,
            ..IsolateMemoryQuota::default()
        });
        let (ended, _) = with_isolate_quota(Some(&quota), || {
            vm.run("bif_probe_sites", "guard_refused_fail", native)
        });
        let next_clause = Ended::Ok(RawWord::atom(vm.atoms.intern("other_clause")));
        assert_eq!(
            ended, next_clause,
            "a failed guard keeps no memory: native {native}"
        );
    }
}

#[test]
fn failed_bifs_do_not_collect_while_gc_is_delayed() {
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::unlimited());
    for (function, collections) in [("body_fail_big", 1), ("guard_fail_big", 0)] {
        for (gc_delayed, collections) in [(false, collections), (true, 0)] {
            for native in [false, true] {
                for quota in [None, Some(&quota)] {
                    let mut vm = Vm::with_probes();
                    for state in ["cold", "warm"] {
                        let turn =
                            with_isolate_quota(quota, || vm.turn(function, gc_delayed, native));
                        let case = format!(
                            "{function}: delayed {gc_delayed}, native {native}, {state}, quota {}",
                            quota.is_some()
                        );
                        assert_eq!(turn, (collections, 1), "{case}");
                    }
                }
            }
        }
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
