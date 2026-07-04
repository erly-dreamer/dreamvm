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
//! path, returns the callee's value), then BUMP the global epoch and run it again
//! -- WITHOUT going through the hook, exactly simulating the concurrent bump. The
//! guard must observe the moved epoch and DEOPT (the reinterpret path returns
//! `NotCompiled` with args restored), never the stale native entry.

#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_jit_cranelift::{ExtView, JitCompiler, execute_jit};
use dreamvm_term::{AtomIndex, ReprView, Term};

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
            src: Operand::Literal(Term::int(42)),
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

#[test]
fn callext_epoch_guard_deopts_on_code_load() {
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
    ext_view.insert(
        (bmod_name.clone(), bval.clone(), 0),
        (b_compiled.func_id, true),
    );

    // Compile the caller with the ext view: its CallExtOnly native-lowers to an
    // epoch-guarded call to the callee's FuncId.
    let (amod, acall) = caller_module(&table, &bmod_name, &bval);
    let a_compiled = compiler
        .compile_function_with_ext(&amod, acall.clone(), 0, &ext_view)
        .expect("compile amod:acall/0 as a cross-module caller");
    assert!(
        a_compiled.has_ext_calls,
        "the caller must have taken the cross-module CallExt native path"
    );

    // Run 1: epoch unchanged since compile -> guard passes -> native call -> 42.
    let mut x = vec![Term::nil(); 1024];
    let mut fcalls = 4000;
    let out = execute_jit(
        a_compiled.code_ptr,
        acall.clone(),
        0,
        &amod,
        &mut x,
        &bif,
        &mut fcalls,
        true,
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
    dreamvm_interp::bump_code_load_epoch();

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
        &mut x2,
        &bif,
        &mut fcalls2,
        true,
    );
    assert!(
        matches!(out2, dreamvm_interp::LeafJitOutcome::NotCompiled),
        "after a code-load epoch bump the CallExt guard MUST deopt (reinterpret \
         -> NotCompiled), never call the stale native entry"
    );
}
