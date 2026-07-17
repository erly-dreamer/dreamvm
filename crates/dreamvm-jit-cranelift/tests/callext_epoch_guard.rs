//! Isolated codegen test for the cross-module `CallExt` hot-swap epoch guard (P1).
//!
//! The two-module integration test (`crates/dreamvm/tests/jit_callext_reload.rs`)
//! proves end-to-end correctness across a real `code:load_binary` reload, but in
//! a single-threaded reload the whole-cache `sync_epoch` clear (P0) fires at the
//! next hook entry BEFORE the native caller runs, so the in-body epoch guard is
//! never observed there. The guard's UNIQUE contribution is the CONCURRENT
//! mid-flight reload: another scheduler thread bumps the epoch while this thread
//! is already executing the caller's native region, so `sync_epoch` cannot help
//! and the per-`CallExt`-site guard must deopt.
//!
//! That concurrent window is not deterministically reproducible from a test, so
//! this test drives the guard directly at the codegen level: compile a caller
//! that native-calls a compiled callee, run it raw (epoch unchanged -> native
//! path, returns the callee's value), then bump the owning VM epoch and run it again
//! -- WITHOUT going through the hook, exactly simulating the concurrent bump. The
//! guard must observe the moved epoch and DEOPT (the reinterpret path returns
//! `NotCompiled` with args restored), never the stale native entry.

#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_jit_cranelift::{
    DispatchTable, ExtDispatchMode, ExtTargetView, ExtView, JitCompiler, execute_jit,
};
use dreamvm_term::{AtomIndex, ReprView, Term};

macro_rules! lit {
    ($term:expr) => {
        Operand::Literal(dreamvm_term::OffHeapTerm::detach(&$term))
    };
}

/// A leaf callee module `bmod` exporting `bval/0 -> 42`.
fn callee_module(table: &AtomTable) -> (DreamModule, AtomIndex, AtomIndex) {
    let bmod = table.intern("bmod").expect("intern bmod");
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
            src: lit!(Term::int(42)),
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

/// A caller module `amod` exporting `acall/0 -> bmod:bval()` (a cross-module tail
/// call, lowered as `CallExtOnly`).
fn caller_module(
    table: &AtomTable,
    bmod: &AtomIndex,
    bval: &AtomIndex,
) -> (DreamModule, AtomIndex) {
    let amod = table.intern("amod").expect("intern amod");
    let acall = table.intern("acall").expect("intern acall");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: amod.clone(),
            function: acall.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::CallExtOnly {
            arity: 0,
            dest: ExtFunc {
                module: bmod.clone(),
                function: bval.clone(),
                arity: 0,
                bif_slot: None,
            },
        },
    ];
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

/// A module-agnostic callee whose native heap check can exit under pressure.
fn heap_callee_module(table: &AtomTable) -> (DreamModule, AtomIndex, AtomIndex) {
    let bmod = table.intern("heap_bmod").expect("intern heap_bmod");
    let keep = table.intern("keep").expect("intern keep");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: bmod.clone(),
            function: keep.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::TestHeap {
            heap_need: 9,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        bmod.clone(),
        vec![FunctionIr {
            name: keep.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, bmod, keep)
}

fn heap_caller_module(
    table: &AtomTable,
    bmod: &AtomIndex,
    keep: &AtomIndex,
    tail: bool,
) -> (DreamModule, AtomIndex) {
    let amod = table
        .intern(if tail { "heap_tail_amod" } else { "heap_amod" })
        .expect("intern heap caller module");
    let call = table.intern("call").expect("intern call");
    let dest = ExtFunc {
        module: bmod.clone(),
        function: keep.clone(),
        arity: 1,
        bif_slot: None,
    };
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: amod.clone(),
            function: call.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
    ];
    if tail {
        instrs.push(Instruction::CallExtOnly { arity: 1, dest });
    } else {
        instrs.extend([Instruction::CallExt { arity: 1, dest }, Instruction::Return]);
    }
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        amod,
        vec![FunctionIr {
            name: call.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, call)
}

/// A MIXED caller module `cmod` where `cmixed/0` combines a cross-module
/// `CallExt` (`bmod:bval/0`, non-tail) with a LOCAL same-module tail call
/// (`cinc/1`) -- the #110 mixed-head admission. `cinc/1` is a pure,
/// module-agnostic leaf (`X0 = X0 + 1`). So `cmixed/0 = cinc(bmod:bval()) =
/// 42 + 1 = 43`: the cross-module leg is epoch-guarded + native, and the local
/// leg is a native JIT->JIT tail call over the SAME shared frame.
fn mixed_caller_module(
    table: &AtomTable,
    bif: &BifTable,
    bmod: &AtomIndex,
    bval: &AtomIndex,
) -> (DreamModule, AtomIndex) {
    let cmod = table.intern("cmod").expect("intern cmod");
    let cmixed = table.intern("cmixed").expect("intern cmixed");
    let cinc = table.intern("cinc").expect("intern cinc");
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");

    let instrs = vec![
        // cmixed/0: X0 = bmod:bval(); tail-call cinc(X0).
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: cmod.clone(),
            function: cmixed.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: bmod.clone(),
                function: bval.clone(),
                arity: 0,
                bif_slot: None,
            },
        },
        Instruction::CallOnly {
            arity: 1,
            label: Label(4), // local same-module tail call to cinc/1
        },
        // cinc/1: X0 = X0 + 1; return.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: cmod.clone(),
            function: cinc.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: lit!(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    offsets.insert(Label(3), 5);
    offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        cmod.clone(),
        vec![
            FunctionIr {
                name: cmixed.clone(),
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: cinc.clone(),
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs,
        offsets,
    );
    (module, cmixed)
}

/// #110 mixed-head admission: a head that MIXES a local same-module tail call
/// with a cross-module `CallExt` native-lowers BOTH legs (the local via the
/// shared-frame native tail call, the cross-module via the epoch-guarded native
/// call), returns the combined value, and STILL deopts the whole head when the
/// code-load epoch bumps (hot-swap correctness for the cross-module leg is
/// preserved through the mix).
#[test]
fn mixed_local_and_cross_module_head_native_lowers_and_deopts_on_reload() {
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");

    // The cross-module callee must be compiled + ext_callable first.
    let (bmod, bmod_name, bval) = callee_module(&table);
    let b_compiled = compiler
        .compile_function(&bmod, bval.clone(), 0)
        .expect("compile bmod:bval/0");
    assert!(b_compiled.ext_callable, "bmod:bval/0 must be ext_callable");

    let mut ext_view = ExtView::new();
    let mut dispatch = DispatchTable::default();
    ext_view.insert(
        (bmod_name.clone(), bval.clone(), 0),
        ExtTargetView::new(b_compiled.func_id, true).with_code_ptr(b_compiled.code_ptr),
    );

    // Compile the MIXED head with the ext view.
    let (cmod, cmixed) = mixed_caller_module(&table, bif.as_ref(), &bmod_name, &bval);
    let c_compiled = compiler
        .compile_function_with_ext(
            &cmod,
            cmixed.clone(),
            0,
            &ext_view,
            &epoch,
            &mut dispatch,
            ExtDispatchMode::Slot,
        )
        .expect("compile cmod:cmixed/0 as a MIXED cross-module + local caller");
    assert!(
        c_compiled.has_ext_calls,
        "the mixed head must have taken the cross-module CallExt native path \
         (has_ext_calls) -- otherwise the epoch-guard hot-swap protection is absent"
    );

    // Run 1: epoch unchanged -> native path. cmixed() = cinc(bval()) = 42 + 1 = 43.
    let mut x = vec![Term::nil(); 1024];
    let mut fcalls = 4000;
    let out = execute_jit(
        c_compiled.code_ptr,
        cmixed.clone(),
        0,
        &cmod,
        None,
        &mut x,
        &bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    match out {
        dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => {
            assert!(
                matches!(t.view(), ReprView::Int(43)),
                "the mixed head must combine the cross-module call (42) and the \
                 local +1 into 43, got {t:?}"
            );
        }
        _ => panic!("the epoch-unchanged mixed run must take the native path (Ran(Ok(43)))"),
    }

    // Simulate a CONCURRENT code load: bump the epoch WITHOUT clearing the cache.
    // The mixed head's per-CallExt-site guard must observe the moved epoch and
    // deopt the WHOLE head (the reinterpret path returns NotCompiled), never the
    // stale native cross-module entry.
    epoch.bump();
    let mut x2 = vec![Term::nil(); 1024];
    let mut fcalls2 = 4000;
    let out2 = execute_jit(
        c_compiled.code_ptr,
        cmixed.clone(),
        0,
        &cmod,
        None,
        &mut x2,
        &bif,
        &mut fcalls2,
        true,
        false,
        None,
        None,
    );
    assert!(
        matches!(out2, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "after a code-load epoch bump the mixed head's CallExt guard MUST deopt \
         (reinterpret -> NotCompiled), never call the stale native entry"
    );
}

#[test]
fn cross_module_heap_shortfall_reenters_the_live_interpreter() {
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
    let (bmod, bmod_name, keep) = heap_callee_module(&table);
    let b_compiled = compiler
        .compile_function(&bmod, keep.clone(), 1)
        .expect("compile heap-checking cross-module target");
    assert!(b_compiled.ext_callable);

    let arg = Term::int(37);
    let expected =
        dreamvm_interp::call_function(&bmod, keep.clone(), std::slice::from_ref(&arg), &bif)
            .expect("interpreter oracle");
    assert_eq!(expected, arg);

    let mut ext_view = ExtView::new();
    let mut dispatch = DispatchTable::default();
    ext_view.insert(
        (bmod_name.clone(), keep.clone(), 1),
        ExtTargetView::new(b_compiled.func_id, true).with_code_ptr(b_compiled.code_ptr),
    );

    for tail in [false, true] {
        let (amod, call) = heap_caller_module(&table, &bmod_name, &keep, tail);
        let compiled = compiler
            .compile_function_with_ext(
                &amod,
                call.clone(),
                1,
                &ext_view,
                &epoch,
                &mut dispatch,
                ExtDispatchMode::Slot,
            )
            .expect("compile cross-module heap caller");
        assert!(compiled.has_ext_calls);

        let mut x = vec![Term::nil(); 1024];
        x[0] = arg.clone();
        let mut fcalls = 4000;
        let normal = execute_jit(
            compiled.code_ptr,
            call.clone(),
            1,
            &amod,
            None,
            &mut x,
            &bif,
            &mut fcalls,
            true,
            false,
            None,
            None,
        );
        assert!(
            matches!(normal, dreamvm_interp::LeafJitOutcome::Ran(Ok(ref value)) if *value == expected),
            "unpressured native CallExt must match the interpreter oracle"
        );

        let mut x = vec![Term::nil(); 1024];
        x[0] = arg.clone();
        let mut fcalls = 4000;
        dreamvm_gc::arm_alloc_pressure_cap(8, 0);
        let pressured = execute_jit(
            compiled.code_ptr,
            call,
            1,
            &amod,
            None,
            &mut x,
            &bif,
            &mut fcalls,
            true,
            false,
            None,
            None,
        );
        let request = dreamvm_gc::take_young_capacity_request();
        dreamvm_gc::clear_alloc_pressure_cap();

        assert!(
            matches!(pressured, dreamvm_interp::LeafJitOutcome::NotCompiled),
            "a foreign-module unwind must deopt for live interpreter re-entry"
        );
        assert_eq!(x[0], arg, "deopt restores the caller's entry argument");
        assert_eq!(
            request,
            Some(12),
            "the scheduler sees 9 heap words + the callee's Y/CP frame + guard"
        );
    }
}

#[test]
fn callext_epoch_guard_deopts_on_code_load() {
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let unrelated_vm_epoch = dreamvm_interp::CodeLoadEpoch::new();
    let table = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");

    // Compile the callee first (into the shared JITModule) so its FuncId is a
    // stable, referenceable native cross-module target.
    let (bmod, bmod_name, bval) = callee_module(&table);
    let b_compiled = compiler
        .compile_function(&bmod, bval.clone(), 0)
        .expect("compile bmod:bval/0");
    assert!(
        b_compiled.ext_callable,
        "a module-agnostic leaf must be ext_callable (a valid cross-module target)"
    );

    // Cross-module target view: bmod:bval/0 -> (its FuncId, ext_callable).
    let mut ext_view = ExtView::new();
    let mut dispatch = DispatchTable::default();
    ext_view.insert(
        (bmod_name.clone(), bval.clone(), 0),
        ExtTargetView::new(b_compiled.func_id, true).with_code_ptr(b_compiled.code_ptr),
    );

    // Compile the caller with the ext view: its CallExtOnly native-lowers to an
    // epoch-guarded call to the callee's FuncId.
    let (amod, acall) = caller_module(&table, &bmod_name, &bval);
    let a_compiled = compiler
        .compile_function_with_ext(
            &amod,
            acall.clone(),
            0,
            &ext_view,
            &epoch,
            &mut dispatch,
            ExtDispatchMode::Slot,
        )
        .expect("compile amod:acall/0 as a cross-module caller");
    assert!(
        Arc::strong_count(&epoch) >= 2,
        "compiled guards must retain the epoch whose address they embed"
    );
    assert!(
        a_compiled.has_ext_calls,
        "the caller must have taken the cross-module CallExt native path"
    );

    // A code change in another VM must not perturb this generated guard.
    unrelated_vm_epoch.bump();

    // Run 1: this VM's epoch is unchanged -> guard passes -> native call -> 42.
    let mut x = vec![Term::nil(); 1024];
    let mut fcalls = 4000;
    let out = execute_jit(
        a_compiled.code_ptr,
        acall.clone(),
        0,
        &amod,
        None,
        &mut x,
        &bif,
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    match out {
        dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => {
            assert!(
                matches!(t.view(), ReprView::Int(42)),
                "native cross-module call must return the callee's value (42), got {t:?}"
            );
        }
        _ => panic!("epoch-unchanged run must take the native path (Ran(Ok(42)))"),
    }

    // Simulate a CONCURRENT code load: bump the epoch WITHOUT clearing the cache
    // or re-entering the hook (exactly the mid-flight window `sync_epoch` cannot
    // cover). The baked callee FuncId is now potentially stale.
    epoch.bump();

    // Run 2: the per-CallExt-site epoch guard observes the moved epoch and DEOPTS.
    // The reinterpret path (has_ext_calls) restores the args and returns
    // NotCompiled so the interpreter re-runs the caller in context -- it must
    // NEVER take the stale native entry.
    let mut x2 = vec![Term::nil(); 1024];
    let mut fcalls2 = 4000;
    let out2 = execute_jit(
        a_compiled.code_ptr,
        acall.clone(),
        0,
        &amod,
        None,
        &mut x2,
        &bif,
        &mut fcalls2,
        true,
        false,
        None,
        None,
    );
    assert!(
        matches!(out2, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "after a code-load epoch bump the CallExt guard MUST deopt (reinterpret \
         -> NotCompiled), never call the stale native entry"
    );
}
