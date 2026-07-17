//! Gate-2 A0: versioned per-MFA dispatch-slot correctness.
//!
//! Codegen-level coverage for the A0 checkpoint contract
//! (`docs/design/gate2-jit-program.md`):
//!
//! - a caller compiles against a NOT-YET-COMPILED callee (the admission
//!   relaxation the slot buys) and routes through the interpreter trampoline
//!   -- a whole-region deopt with the entry arguments restored;
//! - installing the compiled callee upgrades the slot IN PLACE: the caller's
//!   unchanged machine code goes native-to-native on its next run;
//! - retirement (`JitCache::retire`, the deopt-demotion path) returns the
//!   slot to the trampoline, so a demoted callee is never entered natively
//!   again in the same generation;
//! - an epoch move (reload/purge) resets every slot to the trampoline under
//!   the new generation, and a new-generation install selects the NEW code;
//! - the pre-A0 baked mode (kept for the A0 interleaved measurement) still
//!   defers an uncompiled callee and still native-lowers a seeded one.
//!
//! End-to-end reload coverage over real `.beam` fixtures stays in
//! `crates/dreamvm/tests/jit_callext_reload.rs`, which now exercises the slot
//! path by default. These tests pin the slot mechanics the integration test
//! cannot isolate (trampoline routing, in-place upgrade, retirement,
//! generation movement).

#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_jit_cranelift::{
    DispatchTable, ExtDispatchMode, ExtTargetView, ExtView, JitCache, JitCompiler, JitError,
    dispatch_trampoline_hits, execute_jit,
};
use dreamvm_term::{AtomIndex, ReprView, Term};

macro_rules! lit {
    ($term:expr) => {
        Operand::Literal(dreamvm_term::OffHeapTerm::detach(&$term))
    };
}

/// The trampoline-hit counter is process-global and `cargo test` runs tests
/// on parallel threads in ONE process, so every test that asserts on hit
/// deltas serializes on this lock (nextest's process-per-test makes it a
/// no-op there).
static TRAMPOLINE_COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A leaf callee module `bmod` exporting `bval/0 -> value`. `value`
/// parametrizes the body so a "reloaded" generation is observable.
fn callee_module(table: &AtomTable, value: i64) -> (DreamModule, AtomIndex, AtomIndex) {
    let bmod = table.intern("slot_bmod").expect("intern slot_bmod");
    let bval = table.intern("bval").expect("intern bval");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: bmod.clone(),
            function: bval.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: lit!(Term::int(value)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        bmod.clone(),
        vec![FunctionIr {
            name: bval.clone(),
            arity: 0,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, bmod, bval)
}

/// A caller module exporting `acall/0 -> slot_bmod:bval()`. `tail` selects the
/// `CallExtOnly` (tail) or `CallExt` + `Return` (non-tail) lowering so both
/// slot call shapes are covered.
fn caller_module(
    table: &AtomTable,
    bmod: &AtomIndex,
    bval: &AtomIndex,
    tail: bool,
) -> (DreamModule, AtomIndex) {
    let amod = table
        .intern(if tail { "slot_tail_amod" } else { "slot_amod" })
        .expect("intern caller module");
    let acall = table.intern("acall").expect("intern acall");
    let dest = ExtFunc {
        module: bmod.clone(),
        function: bval.clone(),
        arity: 0,
        bif_slot: None,
    };
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: amod.clone(),
            function: acall.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
    ];
    if tail {
        instrs.push(Instruction::CallExtOnly { arity: 0, dest });
    } else {
        instrs.extend([Instruction::CallExt { arity: 0, dest }, Instruction::Return]);
    }
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        amod.clone(),
        vec![FunctionIr {
            name: acall.clone(),
            arity: 0,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, acall)
}

/// Run a compiled caller and return the outcome (fresh X bank, fresh budget).
fn run(
    code_ptr: *const u8,
    name: &AtomIndex,
    module: &DreamModule,
    bif: &Arc<BifTable>,
) -> dreamvm_interp::LeafJitOutcome {
    let mut x = vec![Term::nil(); 1024];
    let mut fcalls = 4000;
    execute_jit(
        code_ptr,
        name.clone(),
        0,
        module,
        None,
        &mut x,
        bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    )
}

fn assert_ran_int(out: dreamvm_interp::LeafJitOutcome, expected: i64, what: &str) {
    match out {
        dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => {
            assert!(
                matches!(t.view(), ReprView::Int(v) if v == expected),
                "{what}: expected Ran(Ok({expected})), got a different Ran value"
            );
        }
        _ => panic!("{what}: expected Ran(Ok({expected})) but got a non-Ran outcome"),
    }
}

/// The A0 core loop, both call shapes: a caller ADMITS against an uncompiled
/// callee (baked mode would defer), routes through the interpreter trampoline
/// (whole-region deopt, `NotCompiled`, trampoline-hit counted), and after the
/// callee compiles + installs, the caller's UNCHANGED machine code runs
/// native-to-native through the upgraded slot.
#[test]
fn uncompiled_callee_routes_through_trampoline_then_upgrades_in_place() {
    let _hits_guard = TRAMPOLINE_COUNTER_LOCK.lock().unwrap();
    for tail in [true, false] {
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let table = AtomTable::default();
        let bif = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
        let mut dispatch = DispatchTable::default();

        let (bmod_ir, bmod, bval) = callee_module(&table, 42);
        let key = (bmod.clone(), bval.clone(), 0);

        // Compile the CALLER FIRST -- the callee is completely unknown (empty
        // ext view). Slot mode must ADMIT (pre-A0 this deferred and the caller
        // stayed interpreted).
        let (amod, acall) = caller_module(&table, &bmod, &bval, tail);
        let a_compiled = compiler
            .compile_function_with_ext(
                &amod,
                acall.clone(),
                0,
                &ExtView::new(),
                &epoch,
                &mut dispatch,
                ExtDispatchMode::Slot,
            )
            .expect("slot mode must admit a caller whose callee is not yet compiled");
        assert!(a_compiled.has_ext_calls, "caller lowered its ext site");
        let slot = Arc::clone(dispatch.get(&key).expect("caller compile created the slot"));
        assert!(
            slot.is_trampoline(),
            "an uncompiled callee's slot starts on the interpreter trampoline"
        );

        // Run 1: through the trampoline -> whole-region deopt (NotCompiled,
        // args restored by execute_jit), and the trampoline hit is counted.
        let hits0 = dispatch_trampoline_hits();
        let out = run(a_compiled.code_ptr, &acall, &amod, &bif);
        assert!(
            matches!(out, dreamvm_interp::LeafJitOutcome::NotCompiled),
            "trampoline routing must surface as a whole-region deopt (tail={tail})"
        );
        assert_eq!(
            dispatch_trampoline_hits() - hits0,
            1,
            "exactly one trampoline entry for the run (tail={tail})"
        );

        // The callee compiles (its own hotness path in production); install
        // upgrades the slot IN PLACE.
        let b_compiled = compiler
            .compile_function(&bmod_ir, bval.clone(), 0)
            .expect("compile slot_bmod:bval/0");
        assert!(b_compiled.ext_callable, "leaf callee must be ext_callable");
        dispatch.install(&key, b_compiled.code_ptr, epoch.load());
        assert!(!slot.is_trampoline(), "install must replace the trampoline");
        assert_eq!(slot.generation(), epoch.load());

        // Run 2: the caller's unchanged machine code now goes native-native.
        let hits1 = dispatch_trampoline_hits();
        assert_ran_int(
            run(a_compiled.code_ptr, &acall, &amod, &bif),
            42,
            &format!("post-upgrade native run (tail={tail})"),
        );
        assert_eq!(
            dispatch_trampoline_hits(),
            hits1,
            "no trampoline entry once the slot holds the compiled callee (tail={tail})"
        );
    }
}

/// Retirement (the deopt-demotion path) returns the slot to the trampoline
/// through the PRODUCTION wiring (`JitCache::retire`), so a demoted callee is
/// never entered natively through a slot again this generation.
#[test]
fn retire_returns_slot_to_trampoline() {
    let _hits_guard = TRAMPOLINE_COUNTER_LOCK.lock().unwrap();
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
    let mut cache = JitCache::new();

    let (bmod_ir, bmod, bval) = callee_module(&table, 42);
    let key = (bmod.clone(), bval.clone(), 0);
    let b_compiled = compiler
        .compile_function(&bmod_ir, bval.clone(), 0)
        .expect("compile slot_bmod:bval/0");
    let b_code_ptr = b_compiled.code_ptr;
    cache.compiled.insert(key.clone(), b_compiled);

    let (amod, acall) = caller_module(&table, &bmod, &bval, true);
    let a_compiled = compiler
        .compile_function_with_ext(
            &amod,
            acall.clone(),
            0,
            &ExtView::new(),
            &epoch,
            &mut cache.dispatch,
            ExtDispatchMode::Slot,
        )
        .expect("compile the slot caller");
    cache.dispatch.install(&key, b_code_ptr, epoch.load());
    assert_ran_int(
        run(a_compiled.code_ptr, &acall, &amod, &bif),
        42,
        "pre-retire native run",
    );

    // Demote the callee through the production path. The slot must return to
    // the trampoline in the same step (and the graveyard keeps the retired
    // entry's literals alive for any still-running caller).
    cache.retire(&key);
    let slot = cache
        .dispatch
        .get(&key)
        .expect("slot persists across retire");
    assert!(slot.is_trampoline(), "retire must trampoline the slot");
    let hits0 = dispatch_trampoline_hits();
    let out = run(a_compiled.code_ptr, &acall, &amod, &bif);
    assert!(
        matches!(out, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "post-retire run must deopt to the interpreter"
    );
    assert_eq!(dispatch_trampoline_hits() - hits0, 1);
}

/// An epoch move (reload/purge) resets every slot to the trampoline under the
/// NEW generation, and a new-generation install selects the NEW code -- the
/// unit-level "reload selects the new target / purge returns the slot to its
/// trampoline" contract. (The whole-cache clear + caller guard behaviour on
/// reload is pinned by `callext_epoch_guard.rs` and the `.beam` integration
/// test; this pins the slot's generation bookkeeping.)
#[test]
fn epoch_move_resets_slots_and_new_generation_install_selects_new_code() {
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
    let mut cache = JitCache::new();

    // Generation 0: callee v1 (returns 42), caller compiled + slot seeded.
    let (bmod_v1, bmod, bval) = callee_module(&table, 42);
    let key = (bmod.clone(), bval.clone(), 0);
    let gen0 = epoch.load();
    let b_v1 = compiler
        .compile_function(&bmod_v1, bval.clone(), 0)
        .expect("compile callee v1");
    let (amod, acall) = caller_module(&table, &bmod, &bval, true);
    let a_v1 = compiler
        .compile_function_with_ext(
            &amod,
            acall.clone(),
            0,
            &ExtView::new(),
            &epoch,
            &mut cache.dispatch,
            ExtDispatchMode::Slot,
        )
        .expect("compile caller (gen 0)");
    cache.dispatch.install(&key, b_v1.code_ptr, gen0);
    let slot = Arc::clone(cache.dispatch.get(&key).expect("slot exists"));
    assert_eq!(slot.generation(), gen0);
    assert_ran_int(
        run(a_v1.code_ptr, &acall, &amod, &bif),
        42,
        "gen-0 native run",
    );

    // Reload: bump the epoch and do what `sync_epoch` does -- whole-cache
    // clear, then advance every slot to the new generation.
    epoch.bump();
    let gen1 = epoch.load();
    cache.clear();
    cache.dispatch.reset_all(gen1);
    assert!(slot.is_trampoline(), "epoch clear must trampoline the slot");
    assert_eq!(slot.generation(), gen1, "reset must advance the generation");

    // The OLD caller code now deopts at its per-site guard (epoch0 != epoch),
    // never reaching the slot -- reload can never jump through stale code.
    let out = run(a_v1.code_ptr, &acall, &amod, &bif);
    assert!(
        matches!(out, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "stale-generation caller must guard-deopt"
    );

    // Generation 1: callee v2 (returns 43) compiles and installs; a caller
    // recompiled at the new generation selects the NEW code through the SAME
    // persistent slot allocation.
    let (bmod_v2, _, _) = callee_module(&table, 43);
    let b_v2 = compiler
        .compile_function(&bmod_v2, bval.clone(), 0)
        .expect("compile callee v2");
    cache.dispatch.install(&key, b_v2.code_ptr, gen1);
    assert_eq!(slot.generation(), gen1);
    assert!(!slot.is_trampoline());
    let a_v2 = compiler
        .compile_function_with_ext(
            &amod,
            acall.clone(),
            0,
            &ExtView::new(),
            &epoch,
            &mut cache.dispatch,
            ExtDispatchMode::Slot,
        )
        .expect("recompile caller (gen 1)");
    assert_ran_int(
        run(a_v2.code_ptr, &acall, &amod, &bif),
        43,
        "gen-1 run must select the NEW code generation",
    );
}

/// The pre-A0 baked mode is unchanged: an uncompiled callee DEFERS the caller,
/// and a seeded view native-lowers to a direct call. Kept until the A0
/// measurement gate adjudicates between the schemes.
#[test]
fn baked_mode_defers_uncompiled_callee_and_lowers_seeded_one() {
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
    let mut dispatch = DispatchTable::default();

    let (bmod_ir, bmod, bval) = callee_module(&table, 42);
    let (amod, acall) = caller_module(&table, &bmod, &bval, true);

    // Uncompiled callee -> Defer (the pre-A0 retry-window contract).
    let deferred = compiler.compile_function_with_ext(
        &amod,
        acall.clone(),
        0,
        &ExtView::new(),
        &epoch,
        &mut dispatch,
        ExtDispatchMode::Baked,
    );
    assert!(
        matches!(deferred, Err(JitError::ExtCallerDeferred)),
        "baked mode must defer an uncompiled callee"
    );
    assert!(
        dispatch.is_empty(),
        "baked mode must not create dispatch slots"
    );

    // Seeded view -> direct baked call, native result.
    let b_compiled = compiler
        .compile_function(&bmod_ir, bval.clone(), 0)
        .expect("compile callee");
    let mut ext_view = ExtView::new();
    ext_view.insert(
        (bmod.clone(), bval.clone(), 0),
        ExtTargetView::new(b_compiled.func_id, true).with_code_ptr(b_compiled.code_ptr),
    );
    let a_compiled = compiler
        .compile_function_with_ext(
            &amod,
            acall.clone(),
            0,
            &ext_view,
            &epoch,
            &mut dispatch,
            ExtDispatchMode::Baked,
        )
        .expect("baked mode must lower a seeded callee");
    assert!(
        dispatch.is_empty(),
        "baked mode must not create dispatch slots even when admitting"
    );
    assert_ran_int(
        run(a_compiled.code_ptr, &acall, &amod, &bif),
        42,
        "baked-mode native run",
    );
}
