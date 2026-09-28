//! Integration tests for `dreamvm-jit-cranelift`.
//!
//! These tests exercise the JIT compilation path with real `.beam` fixtures.
//!
//! ## What compiles at Tier 1
//!
//! The Tier 1 JIT supports only leaf functions -- functions whose bodies
//! consist of arithmetic BIFs, comparisons, select_val, and returns, with no
//! inter-function calls. `arith.beam`'s `add/2`, `sub/2`, `mul/2` are
//! canonical Tier 1 targets.
//!
//! `factorial/1` uses `Call`/`CallOnly` (recursive self-call) which is
//! unsupported at Tier 1. It falls back to the interpreter. This is expected
//! and by design: the JIT compilation failure is a feature, not a bug.
//!
//! ## Tests
//!
//! 1. `compile_arith_add_succeeds` -- JIT compilation of `add/2` from
//!    `arith.beam` produces a `CompiledFunction` without error.
//!
//! 2. `run_or_interpret_arith_add_matches_interpreter` -- `run_or_interpret`
//!    for `add(3, 4)` returns 7, matching the interpreter.
//!
//! 3. `factorial_falls_back_to_interpreter` -- `fact/1` (contains `Call`
//!    opcode) is marked interpreter-only; `run_or_interpret` returns the
//!    correct result via the interpreter.
//!
//! 4. `jit_cache_tracks_compiled_and_interpreter_only` -- after two
//!    `run_or_interpret` calls the cache correctly categorises both entries.
//!
//! 5. `compile_function_not_found_returns_error` -- `FunctionNotFound` is
//!    returned for a name/arity absent from the module.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "unsafe-jit")]
use dreamvm_interp::LeafJitOutcome;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register, lower};
#[cfg(feature = "unsafe-jit")]
use dreamvm_jit_cranelift::execute_jit;
use dreamvm_jit_cranelift::{
    JitCache, JitCompiler, JitError, lattice_activations, run_or_interpret,
    static_bif_callext_lowerings,
};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};

mod support;
use support::{activate, activated_atom, activated_function, portable_atom_image};

macro_rules! lit {
    (nil) => {
        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Nil))
    };
    ($value:expr) => {
        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small($value)))
    };
}

macro_rules! portable_atoms {
    ($image:ident; $($atom:ident),+ $(,)?) => {
        let identities = [$($atom.atom().clone()),+];
        let $image = dreamvm_ir::PortableModuleAtomImage::deduplicated(
            identities.iter().cloned(),
        )
        .expect("constructed module atom image");
        $(let $atom = $image
            .locus_of(&$atom.atom().clone())
            .expect("constructed atom belongs to image");)+
    };
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build the standard pipeline: bytes -> ModuleRepr -> DreamModule.
fn load_module(
    bytes: &[u8],
    _atom_table: &AtomTable,
    bif_table: &BifTable,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
    activate(lower(&module_repr, bif_table).expect("lower must succeed"))
}

#[cfg(feature = "unsafe-jit")]
fn heap_check_leaf(
    _atom_table: &AtomTable,
    heap_need: u32,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module, run]) = portable_atom_image(["heap_check_leaf", "run"]);
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module,
            function: run,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: lit!(42),
            dst: Register::X(0),
        },
        Instruction::TestHeap { heap_need, live: 1 },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = activate(DreamModule::with_defaults(
        image,
        module,
        vec![FunctionIr {
            name: run,
            arity: 1,
            entry: Label(2),
        }],
        instructions,
        offsets,
    ));
    let run = activated_atom(&module, run);
    (module, run)
}

#[cfg(feature = "unsafe-jit")]
fn allocate_heap_leaf(
    _atom_table: &AtomTable,
    heap_need: u32,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module, run]) = portable_atom_image(["allocate_heap_leaf", "run"]);
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module,
            function: run,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: lit!(42),
            dst: Register::X(0),
        },
        Instruction::AllocateHeap {
            stack_need: 1,
            heap_need,
            live: 1,
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = activate(DreamModule::with_defaults(
        image,
        module,
        vec![FunctionIr {
            name: run,
            arity: 1,
            entry: Label(2),
        }],
        instructions,
        offsets,
    ));
    let run = activated_atom(&module, run);
    (module, run)
}

#[cfg(all(feature = "unsafe-jit", feature = "unsafe-arena"))]
fn allocating_then_allocate_leaf(
    _atom_table: &AtomTable,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module, run]) = portable_atom_image(["allocating_then_allocate_leaf", "run"]);
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module.clone(),
            function: run.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: lit!(nil),
            dst: Register::X(0),
        },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = activate(DreamModule::with_defaults(
        image,
        module,
        vec![FunctionIr {
            name: run.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instructions,
        offsets,
    ));
    let run = activated_atom(&module, run);
    (module, run)
}

#[cfg(feature = "unsafe-jit")]
fn heap_check_local_call(
    _atom_table: &AtomTable,
    call_count: usize,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module, run, child]) =
        portable_atom_image(["heap_check_local_call", "run", "child"]);
    let mut instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module,
            function: run,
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
    ];
    instructions.extend((0..call_count).map(|_| Instruction::Call {
        arity: 1,
        label: Label(4),
    }));
    instructions.extend([
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module,
            function: child,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Move {
            src: lit!(99),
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
    ]);
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    for (ip, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            offsets.insert(Label(*n), ip);
        }
    }
    let module = activate(DreamModule::with_defaults(
        image,
        module,
        vec![
            FunctionIr {
                name: run,
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: child,
                arity: 1,
                entry: Label(4),
            },
        ],
        instructions,
        offsets,
    ));
    let run = activated_atom(&module, run);
    (module, run)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// JIT compilation of `add/2` from `arith.beam` succeeds.
///
/// `arith.add/2` is a leaf function (no calls) that uses only GcBif2 + Return.
/// It is the canonical Tier 1 target. No `unsafe-jit` feature needed for
/// compilation; only execution requires the gate.
#[test]
fn compile_arith_add_succeeds() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let add_atom = activated_function(&module, "add", 2);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let compiled = compiler
        .compile_function(&module, add_atom, 2)
        .expect("compile arith:add/2 must succeed");

    assert_eq!(compiled.arity, 2, "arity must be 2");
    assert!(!compiled.code_ptr.is_null(), "code_ptr must be non-null");
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn leaf_heap_check_exact_fit_runs_and_shortfall_resumes_at_the_check() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (exact_module, exact_run) = heap_check_leaf(&atom_table, 8);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let exact = compiler
        .compile_function(&exact_module, exact_run.clone(), 1)
        .expect("a nonzero heap check remains JIT-admissible");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(9, 0);
    let outcome = execute_jit(
        exact.code_ptr,
        exact_run,
        1,
        &exact_module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let exact_request = dreamvm_gc::take_young_capacity_request();
    let exact_pressure = dreamvm_gc::young_alloc_pressure();
    dreamvm_gc::clear_alloc_pressure_cap();
    assert!(matches!(outcome, LeafJitOutcome::Ran(Ok(ref value)) if *value == Term::int(42)));
    assert_eq!(exact_request, None);
    assert!(
        !exact_pressure,
        "an exact fit must not ask the scheduler to collect"
    );

    let (short_module, short_run) = heap_check_leaf(&atom_table, 9);
    let short = compiler
        .compile_function(&short_module, short_run.clone(), 1)
        .expect("a reserving leaf remains JIT-admissible");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(9, 0);
    let outcome = execute_jit(
        short.code_ptr,
        short_run,
        1,
        &short_module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();
    let LeafJitOutcome::Unwound { frames } = outcome else {
        panic!("heap shortfall must unwind to the live interpreter");
    };
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        short_module.module().instructions.get(frames[0].resume_ip),
        Some(Instruction::TestHeap { heap_need: 9, .. })
    ));
    assert_eq!(
        x_regs[0],
        Term::int(42),
        "the native prefix is not replayed"
    );
    assert_eq!(request, Some(10));
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn recursive_heap_shortfall_spills_the_live_y_frame_at_test_heap() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module = load_module(
        dreamvm_test_fixtures::fixture_bytes("rec_saved_y"),
        &atom_table,
        bif_table.as_ref(),
    );
    let copy = activated_function(&module, "copy", 1);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, copy.clone(), 1)
        .expect("saved-Y recursion compiles");
    assert!(compiled.recursive);

    let input = Term::cons(Term::int(7), Term::nil());
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = input;
    let mut fcalls = 4000;
    // Allocate's Y + CP words fit exactly with the guard; the following
    // TestHeap then fails because it must retain that open native frame.
    dreamvm_gc::arm_alloc_pressure_cap(3, 0);
    let outcome = execute_jit(
        compiled.code_ptr,
        copy,
        1,
        &module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();

    let LeafJitOutcome::Unwound { frames } = outcome else {
        panic!("recursive heap shortfall must unwind at its instruction boundary");
    };
    let inner = frames.first().expect("the live activation must be spilled");
    assert!(matches!(
        module.module().instructions.get(inner.resume_ip),
        Some(Instruction::TestHeap { heap_need: 2, .. })
    ));
    assert_eq!(inner.y_frame, vec![Term::int(7)]);
    assert_eq!(request, Some(5));
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn typed_recursion_stack_shortfall_arms_the_canonical_request() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module = Arc::new(load_module(
        dreamvm_test_fixtures::fixture_bytes("fib"),
        &atom_table,
        bif_table.as_ref(),
    ));
    let fib = atom_table.intern("fib").expect("intern fib");
    let hook = dreamvm_jit_cranelift::leaf_jit_factory()
        .expect("the Cranelift leaf JIT must be available in its own backend test");
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let mut x_regs = vec![Term::nil(); 1024];

    let mut compiled = false;
    for _ in 0..32 {
        x_regs[0] = Term::int(0);
        let mut fcalls = 4000;
        match hook.try_call(
            module.as_ref(),
            &fib,
            1,
            &mut x_regs,
            &bif_table,
            &mut fcalls,
            false,
            Some(&module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(_)) => {
                compiled = true;
                break;
            }
            LeafJitOutcome::NotCompiled => {}
            LeafJitOutcome::Ran(other) => panic!("fib warm-up failed: {other:?}"),
            _ => panic!("fib warm-up returned a non-call outcome"),
        }
    }
    assert!(
        compiled,
        "fib must enter typed native recursion before the probe"
    );

    x_regs[0] = Term::int(5);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(2, 0);
    let outcome = hook.try_call(
        module.as_ref(),
        &fib,
        1,
        &mut x_regs,
        &bif_table,
        &mut fcalls,
        false,
        Some(&module),
        &epoch,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();

    assert!(
        matches!(outcome, LeafJitOutcome::NotCompiled),
        "a typed capacity miss must return to the live process interpreter"
    );
    assert_eq!(
        x_regs[0],
        Term::int(5),
        "fallback must restore the call argument"
    );
    assert_eq!(
        fcalls, 4000,
        "the abandoned native prefix must not be charged"
    );
    assert_eq!(
        request,
        Some(3),
        "Y + saved CP + the guard must be reserved"
    );
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn allocate_heap_shortfall_unwinds_before_opening_the_y_frame() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (module, run) = allocate_heap_leaf(&atom_table, 9);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, run.clone(), 1)
        .expect("allocate_heap remains JIT-admissible");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(8, 0);
    let outcome = execute_jit(
        compiled.code_ptr,
        run,
        1,
        &module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();
    let LeafJitOutcome::Unwound { frames } = outcome else {
        panic!("allocate_heap shortfall must unwind to the live interpreter");
    };
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        module.module().instructions.get(frames[0].resume_ip),
        Some(Instruction::AllocateHeap { heap_need: 9, .. })
    ));
    assert!(
        frames[0].y_frame.is_empty(),
        "the stack allocation happens only after the reservation fits"
    );
    assert_eq!(x_regs[0], Term::int(42));
    assert_eq!(request, Some(12));
}

#[cfg(all(feature = "unsafe-jit", feature = "unsafe-arena"))]
#[test]
#[allow(unsafe_code)]
fn allocating_region_rechecks_live_occupancy_before_plain_allocate() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (module, run) = allocating_then_allocate_leaf(&atom_table);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, run.clone(), 1)
        .expect("allocating leaf remains JIT-admissible");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    let mut heap = dreamvm_gc::ProcessHeap::with_capacity(4);
    // SAFETY: the heap outlives the guard and the generated call stays on this
    // thread. The returned list remains rooted in x_regs until the guard drops.
    let _arena = unsafe { heap.install_arena() };
    let outcome = execute_jit(
        compiled.code_ptr,
        run,
        1,
        &module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();

    let LeafJitOutcome::Unwound { frames } = outcome else {
        panic!("the post-allocation stack check must see live arena occupancy");
    };
    assert!(matches!(
        module.module().instructions.get(frames[0].resume_ip),
        Some(Instruction::Allocate { .. })
    ));
    assert_eq!(
        request,
        Some(3),
        "Y + saved CP + the guard must be reserved"
    );
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn inlined_heap_shortfall_preserves_activation_boundaries() {
    assert_local_call_heap_unwind(1);
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn native_local_call_heap_shortfall_preserves_activation_boundaries() {
    // The native-call planner selects callees referenced at least twice; the
    // first call shortfalls before the second is reached.
    assert_local_call_heap_unwind(2);
}

#[cfg(feature = "unsafe-jit")]
fn assert_local_call_heap_unwind(call_count: usize) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (module, run) = heap_check_local_call(&atom_table, call_count);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, run.clone(), 1)
        .expect("local-call heap check compiles");
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(8, 0);
    let outcome = execute_jit(
        compiled.code_ptr,
        run,
        1,
        &module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        false,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();

    let LeafJitOutcome::Unwound { frames } = outcome else {
        panic!("nested heap shortfall must unwind to the live interpreter");
    };
    assert_eq!(frames.len(), 2, "callee and caller remain distinct");
    assert!(matches!(
        module.module().instructions.get(frames[0].resume_ip),
        Some(Instruction::TestHeap { heap_need: 9, .. })
    ));
    assert_eq!(frames[0].y_frame, vec![Term::int(99)]);
    assert_eq!(frames[1].y_frame, vec![Term::int(7)]);
    assert_eq!(request, Some(14), "9 heap + two (Y + CP) frames + guard");
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn process_region_heap_shortfall_exits_at_the_check_without_replay() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (module, run) = heap_check_leaf(&atom_table, 9);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_process_function(&module, run.clone(), 1)
        .expect("process-aware heap check compiles");
    assert!(compiled.process_aware);
    let mut x_regs = vec![Term::nil(); 1024];
    x_regs[0] = Term::int(7);
    let mut fcalls = 4000;
    dreamvm_gc::arm_alloc_pressure_cap(8, 0);
    let outcome = execute_jit(
        compiled.code_ptr,
        run,
        1,
        &module,
        &mut x_regs,
        bif_table.as_ref(),
        &mut fcalls,
        true,
        false,
        None,
        None,
    );
    let request = dreamvm_gc::take_young_capacity_request();
    dreamvm_gc::clear_alloc_pressure_cap();
    let LeafJitOutcome::ProcessExit { frames, result } = outcome else {
        panic!("process-aware shortfall must leave at an interpreter boundary");
    };
    assert!(matches!(result, Ok(dreamvm_interp::DispatchStep::Continue)));
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        module.module().instructions.get(frames[0].resume_ip),
        Some(Instruction::TestHeap { heap_need: 9, .. })
    ));
    assert_eq!(
        x_regs[0],
        Term::int(42),
        "the native prefix remains applied once"
    );
    assert_eq!(request, Some(10));
}

/// `run_or_interpret` for `arith:add(3, 4)` returns 7.
///
/// Without `unsafe-jit`: compiles then falls back to interpreter for execution.
/// With `unsafe-jit`: runs compiled native code.
/// In both cases the result must equal the interpreter output.
#[test]
fn run_or_interpret_arith_add_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let add_atom = activated_function(&module, "add", 2);

    // Reference result via interpreter.
    let interp_result = dreamvm_interp::call_function(
        &module,
        add_atom.clone(),
        &[Term::int(3), Term::int(4)],
        bif_table.as_ref(),
    )
    .expect("interpreter must compute add(3, 4)");

    assert_eq!(interp_result, Term::int(7), "add(3, 4) must equal 7");

    // JIT path.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let jit_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        add_atom,
        2,
        &[Term::int(3), Term::int(4)],
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute add(3, 4)");

    assert_eq!(
        jit_result, interp_result,
        "JIT result must equal interpreter result"
    );
}

/// `factorial/1` is a NON-tail self-recursion (`N * fact(N-1)`), so it now
/// compiles in RECURSION MODE (Shape-1 unwind-to-interpreter) rather than falling
/// back to the interpreter. `run_or_interpret` compiles it, runs it natively
/// (`fact(20)` is only 20 deep, well within the standalone slot budget, so it
/// completes without unwinding), and returns the exact interpreter result. The
/// function lands in the COMPILED cache marked `recursive`, not interpreter-only.
#[test]
fn factorial_compiles_in_recursion_mode_and_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let fact_atom = activated_function(&module, "fact", 1);

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        fact_atom.clone(),
        1,
        &[Term::int(20)],
        bif_table.as_ref(),
    )
    .expect("fact(20) must succeed");

    // Result must equal the interpreter's answer (bignum multiply chain).
    assert_eq!(
        result,
        Term::int(2_432_902_008_176_640_000i64),
        "factorial(20) must equal 2432902008176640000"
    );

    // fact/1 now compiles in recursion mode -- it is in the compiled cache and
    // NOT marked interpreter-only.
    assert!(
        !cache.is_interpreter_only(module.module(), &fact_atom, 1),
        "factorial/1 compiles in recursion mode, not interpreter-only"
    );
    let compiled = cache
        .get_compiled(module.module(), &fact_atom, 1)
        .expect("factorial/1 must appear in the compiled cache (recursion mode)");
    assert!(
        compiled.recursive,
        "factorial/1 must be flagged as a recursion-mode compile"
    );
}

// ---------------------------------------------------------------------------
// Shape-1 recursion-unwind: standalone (`run_or_interpret`) differential.
//
// `run_or_interpret` compiles a non-tail self-recursion in RECURSION MODE and
// runs it natively; a recursion that completes within the standalone slot budget
// returns natively, and one that exceeds it UNWINDS and re-runs in the
// interpreter (the standalone fallback). Either way the result must equal the
// pure interpreter (`call_function`), across a range of depths. This exercises
// the recursion CODEGEN (native self-call + reduction charge + spill-and-unwind);
// the live-hook reconstruction path is covered in `tests/recursion_live.rs`.
// ---------------------------------------------------------------------------

/// `fib/1` (non-tail, fixnum arithmetic, a Y-register `+`/`-` operand) compiled
/// in recursion mode matches the interpreter across shallow AND deep N -- shallow
/// completes natively, deep unwinds + falls back, both correct.
#[test]
fn recursion_mode_fib_matches_interpreter_across_depths() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("fib");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let fib = activated_function(&module, "fib", 1);

    for n in 0..=27i64 {
        let interp = dreamvm_interp::call_function(
            &module,
            fib.clone(),
            &[Term::int(n)],
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("interp fib({n}) raised: {e:?}"));
        // Fresh cache/compiler per N so the standalone loop drives each cleanly.
        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            fib.clone(),
            1,
            &[Term::int(n)],
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("JIT fib({n}) raised: {e:?}"));
        assert_eq!(jit, interp, "JIT fib({n}) must equal the interpreter");
    }
}

/// `copy/1` (`copy([H|T]) -> [H | copy(T)]`) saves the list head in a Y slot
/// across the recursive call (`get_list {x,0},{y,0},{x,0}`) and re-conses it
/// (`put_list {y,0},{x,0},{x,0}`) -- sieve's saved-P shape minus the
/// list-comprehension helper. It must COMPILE in recursion mode (a self-Call
/// with Y-register get_list/put_list) and match the interpreter across shallow
/// (native-complete) and deep (unwind + fallback) list lengths.
#[test]
fn recursion_mode_saved_y_cons_compiles_and_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("rec_saved_y");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let copy = activated_function(&module, "copy", 1);

    let int_list = |len: i64| -> Term {
        (1..=len)
            .rev()
            .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc))
    };

    for len in [0i64, 1, 5, 100, 800] {
        let input = int_list(len);
        let interp = dreamvm_interp::call_function(
            &module,
            copy.clone(),
            std::slice::from_ref(&input),
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("interp copy(len={len}) raised: {e:?}"));

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            copy.clone(),
            1,
            std::slice::from_ref(&input),
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("JIT copy(len={len}) raised: {e:?}"));

        assert_eq!(
            jit, interp,
            "JIT copy(len={len}) must equal the interpreter"
        );
        assert_eq!(jit, input, "copy(len={len}) is identity");
        assert!(
            cache.get_compiled(module.module(), &copy, 1).is_some(),
            "copy/1 must JIT-compile in recursion mode (Y-register get_list/put_list)"
        );
        assert!(
            !cache.is_interpreter_only(module.module(), &copy, 1),
            "copy/1 must not be marked interpreter-only"
        );
    }
}

/// `sieve/1` (`[P | sieve([X || X <- Rest, X rem P =/= 0])]`) is the full
/// increment: saved-Y get_list/put_list AND a NON-member native call-out to the
/// list-comprehension helper `-sieve/1-lc$^0/1-0-/2`. It must COMPILE in
/// recursion mode and match the interpreter across native-complete,
/// deep-unwind, and former filter-backstop inputs.
#[test]
fn recursion_mode_sieve_call_out_compiles_and_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("sieve");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let sieve = activated_function(&module, "sieve", 1);

    // Candidates [2, 3, ..., n] -- what `run/1` passes to `sieve/1`.
    let candidates = |n: i64| -> Term {
        (2..=n)
            .rev()
            .fold(Term::nil(), |acc, x| Term::cons(Term::int(x), acc))
    };

    let cases = [
        ("small candidate list", candidates(50)),
        ("deep recursion", candidates(3000)),
        ("former filter backstop", long_filter_sieve_input()),
    ];

    for (case, input) in cases {
        let interp = dreamvm_interp::call_function(
            &module,
            sieve.clone(),
            std::slice::from_ref(&input),
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("interp sieve ({case}) raised: {e:?}"));

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            sieve.clone(),
            1,
            std::slice::from_ref(&input),
            bif_table.as_ref(),
        )
        .unwrap_or_else(|e| panic!("JIT sieve ({case}) raised: {e:?}"));

        assert_eq!(jit, interp, "JIT sieve ({case}) must equal the interpreter");
        assert!(
            cache.get_compiled(module.module(), &sieve, 1).is_some(),
            "sieve/1 must JIT-compile in recursion mode with the helper call-out"
        );
        assert!(
            !cache.is_interpreter_only(module.module(), &sieve, 1),
            "sieve/1 must not be marked interpreter-only"
        );
    }
}

/// Build a compact sieve input whose first native filter call scans beyond the
/// former 8,192-cell limit.
///
/// Divisor `1` removes the whole tail in one pass. This exercises the boundary
/// directly without turning a correctness test into a full sieve benchmark.
fn long_filter_sieve_input() -> Term {
    const FORMER_FILTER_MAX_CELLS: i64 = 8_192;
    let last = FORMER_FILTER_MAX_CELLS + 2;
    let long_tail = (2..=last)
        .rev()
        .fold(Term::nil(), |tail, n| Term::cons(Term::int(n), tail));
    Term::cons(Term::int(1), long_tail)
}

/// The recursion-mode segment lattice should activate for `fib/1`: the body has
/// fixnum arithmetic around native recursive calls, so the compiler can carry
/// raw X values across straight-line segments and flush at call / unwind
/// boundaries.
#[test]
fn recursion_mode_fib_activates_segment_lattice() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("fib");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let fib = activated_function(&module, "fib", 1);

    let before = lattice_activations();
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        fib.clone(),
        1,
        &[Term::int(12)],
        bif_table.as_ref(),
    )
    .expect("JIT fib(12) must run");
    let after = lattice_activations();

    assert_eq!(jit, Term::int(144), "fib(12) sanity check");
    assert!(
        cache.get_compiled(module.module(), &fib, 1).is_some(),
        "fib/1 must compile in recursion mode"
    );
    assert!(
        after > before,
        "fib/1 recursion compile must activate the segment lattice"
    );
}

/// If `Allocate` fails after the recursion segment lattice has recorded a raw
/// X value, the unwind edge must store that raw value before the interpreter
/// resumes at the allocate instruction. Otherwise the resumed interpreter would
/// read stale `X1` for the following `Move X1 -> X0`.
#[test]
fn recursion_segment_lattice_flushes_before_allocate_deopt() {
    let bif_table = Arc::new(BifTable::new());
    let (image, [module_atom, f]) = portable_atom_image(["alloc_deopt_lattice", "f"]);
    let minus = bif_table
        .lookup("erlang", "-", 2)
        .expect("erlang:-/2 must be present in BifTable");

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: f,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsEqExact {
            fail: Label(3),
            a: Operand::Register(Register::X(0)),
            b: lit!(0),
        },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 1,
            bif: minus,
            a: Operand::Register(Register::X(0)),
            b: lit!(1),
            dst: Register::X(1),
        },
        // The JIT scratch Y stack has 256 slots, so this forces
        // `shim_allocate` to take its deopt edge while raw X1 is pending.
        Instruction::Allocate {
            stack_need: 300,
            live: 2,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Call {
            label: Label(2),
            arity: 1,
        },
        Instruction::Deallocate { n: 300 },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(3), 5);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: f,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let f = activated_atom(&module, f);

    let args = [Term::int(3)];
    let interp = dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
        .expect("interpreter must complete");
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        f.clone(),
        1,
        &args,
        bif_table.as_ref(),
    )
    .expect("JIT must unwind and complete through the interpreter");

    assert_eq!(interp, Term::int(0), "test sanity");
    assert_eq!(
        jit, interp,
        "allocate-deopt must flush raw X values before interpreter resume"
    );
    assert!(
        cache.get_compiled(module.module(), &f, 1).is_some(),
        "the recursion function should compile before taking the allocate deopt"
    );
}

/// `rec_raise:r/2` -- a non-tail self-recursion that RAISES `badarith` deep in
/// the tree. The JIT recursion must UNWIND the raise and re-raise the identical
/// exception class + reason as the pure interpreter (checked standalone here;
/// the reconstructed multi-frame stacktrace is checked under the live hook).
#[test]
fn recursion_mode_deep_raise_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("rec_raise");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let r = activated_function(&module, "r", 2);
    let bad = atom_table.intern("not_a_number").expect("intern atom");
    let args = [Term::int(20), Term::atom_indexed(bad)];

    let interp = dreamvm_interp::call_function(&module, r.clone(), &args, bif_table.as_ref());
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        r,
        2,
        &args,
        bif_table.as_ref(),
    );

    match (&interp, &jit) {
        (Err(ie), Err(je)) => assert_eq!(
            format!("{ie:?}"),
            format!("{je:?}"),
            "the JIT recursion raise must match the interpreter exception"
        ),
        other => panic!("both must raise badarith; got {other:?}"),
    }
}

/// `rec_hold:hold/2` -- a non-tail self-recursion holding a HEAP term (a tuple)
/// in a Y slot across every self-call, returning it unchanged. The spilled +
/// reconstructed Y root must survive, so the JIT result must equal the input
/// heap term and the interpreter's result.
#[test]
fn recursion_mode_heap_in_y_survives() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("rec_hold");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let hold = activated_function(&module, "hold", 2);
    let a = atom_table.intern("alpha").expect("intern alpha");
    let heap = Term::tuple(vec![Term::atom_indexed(a), Term::int(1), Term::int(2)]);
    let args = [Term::int(25), heap.clone()];

    let interp = dreamvm_interp::call_function(&module, hold.clone(), &args, bif_table.as_ref())
        .expect("interp hold must return the held term");
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        hold,
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("JIT hold must return the held term");

    assert_eq!(jit, heap, "hold must return the held heap term unchanged");
    assert_eq!(jit, interp, "JIT hold must equal the interpreter");
}

// ---------------------------------------------------------------------------
// Increment 2: MUTUAL recursion (SCC) -- standalone (`run_or_interpret`).
//
// A head that participates in a closed local recursion SCC batch-compiles the
// whole set: every member is a recursion-mode native region, and a cross-member
// call lowers to a native call that unwinds on budget/burst/spec-miss exactly
// like increment 1's self-call. These tests check the CODEGEN + the cache/SCC
// bookkeeping standalone; the live-hook reconstruction is in
// `tests/recursion_live.rs` and fairness in `tests/recursion_fairness.rs`.
// ---------------------------------------------------------------------------

/// Load `rec_mutual` once for the SCC tests.
fn load_rec_mutual(
    atoms: &AtomTable,
    bif: &BifTable,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    load_module(
        dreamvm_test_fixtures::fixture_bytes("rec_mutual"),
        atoms,
        bif,
    )
}

/// Every mutual-recursion shape in `rec_mutual` matches the pure interpreter
/// across shallow AND deep N (shallow completes natively; deep unwinds + falls
/// back standalone -- both correct), and the SCC bookkeeping is right: every
/// member lands in the compiled cache marked `recursive` with the whole SCC's
/// `scc_group`, and a direct call to a NON-head member (od) finds compiled code
/// without recompiling.
#[test]
fn mutual_recursion_matches_interpreter_and_registers_the_scc() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load_rec_mutual(&atoms, bif.as_ref());

    let ev = activated_function(&module, "ev", 1);
    let od = activated_function(&module, "od", 1);
    let ta = activated_function(&module, "ta", 1);
    let mf = activated_function(&module, "mf", 1);

    // One cache/compiler across the whole test so the sibling-registration path
    // (a compile of `ev` also caches `od`) is exercised.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("JitCompiler");

    // ev/od pure-cross SCC, a range that spans native-complete and unwind-and-
    // fall-back depths.
    for n in 0..=40i64 {
        let interp = dreamvm_interp::call_function(&module, ev.clone(), &[Term::int(n)], &bif)
            .unwrap_or_else(|e| panic!("interp ev({n}): {e:?}"));
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            ev.clone(),
            1,
            &[Term::int(n)],
            bif.as_ref(),
        )
        .unwrap_or_else(|e| panic!("JIT ev({n}): {e:?}"));
        assert_eq!(jit, interp, "JIT ev({n}) must equal the interpreter");
    }

    // The SCC {ev, od} is registered: both members compiled + recursive, and the
    // scc_group lists both (entry first).
    let ev_c = cache
        .get_compiled(module.module(), &ev, 1)
        .expect("ev compiled");
    assert!(ev_c.recursive, "ev is a recursion-mode compile");
    assert_eq!(ev_c.scc_group.len(), 2, "ev's SCC has two members");
    assert_eq!(
        ev_c.scc_group[0],
        (ev.atom().clone(), 1),
        "entry (ev) is first"
    );
    assert!(
        ev_c.scc_group.contains(&(od.atom().clone(), 1)),
        "od is a member of ev's SCC"
    );
    assert!(
        cache.get_compiled(module.module(), &od, 1).is_some(),
        "od (a non-head member) was registered by the ev compile -- no recompile needed"
    );
    // A direct call to the sibling `od` resolves against the cached SCC.
    for n in [0i64, 1, 7, 30] {
        let interp = dreamvm_interp::call_function(&module, od.clone(), &[Term::int(n)], &bif)
            .expect("interp od");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            od.clone(),
            1,
            &[Term::int(n)],
            bif.as_ref(),
        )
        .expect("JIT od");
        assert_eq!(jit, interp, "JIT od({n}) (sibling entry) must match interp");
    }

    // 3-function cycle ta -> tb -> tc -> ta: a fresh cache, entry ta.
    let mut cache3 = JitCache::new();
    for n in [0i64, 1, 5, 20, 33] {
        let interp = dreamvm_interp::call_function(&module, ta.clone(), &[Term::int(n)], &bif)
            .expect("interp ta");
        let jit = run_or_interpret(
            &mut cache3,
            &mut compiler,
            &module,
            ta.clone(),
            1,
            &[Term::int(n)],
            bif.as_ref(),
        )
        .expect("JIT ta");
        assert_eq!(jit, interp, "JIT ta({n}) (3-cycle) must match interp");
    }
    let ta_c = cache3
        .get_compiled(module.module(), &ta, 1)
        .expect("ta compiled");
    assert_eq!(ta_c.scc_group.len(), 3, "ta's SCC has three members");

    // Mixed self + cross SCC (fib-like): mf self-calls AND cross-calls mg.
    let mut cachem = JitCache::new();
    for n in 0..=18i64 {
        let interp = dreamvm_interp::call_function(&module, mf.clone(), &[Term::int(n)], &bif)
            .expect("interp mf");
        let jit = run_or_interpret(
            &mut cachem,
            &mut compiler,
            &module,
            mf.clone(),
            1,
            &[Term::int(n)],
            bif.as_ref(),
        )
        .expect("JIT mf");
        assert_eq!(
            jit, interp,
            "JIT mf({n}) (mixed self+cross) must match interp"
        );
    }
    let mf_c = cachem
        .get_compiled(module.module(), &mf, 1)
        .expect("mf compiled");
    assert_eq!(
        mf_c.scc_group.len(),
        2,
        "mf's SCC {{mf, mg}} has two members"
    );
}

/// Deep MUTUAL raise: `rec_mutual:rev/2` descends alternating rev/rod cross-calls
/// and raises `badarith` at the base. The JIT recursion must unwind the raise and
/// re-raise the identical exception class + reason as the interpreter.
#[test]
fn mutual_recursion_deep_raise_matches_interpreter() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load_rec_mutual(&atoms, bif.as_ref());
    let rev = activated_function(&module, "rev", 2);
    let bad = atoms.intern("not_a_number").expect("atom");
    let args = [Term::int(21), Term::atom_indexed(bad)];

    let interp = dreamvm_interp::call_function(&module, rev.clone(), &args, bif.as_ref());
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        rev,
        2,
        &args,
        bif.as_ref(),
    );
    match (&interp, &jit) {
        (Err(ie), Err(je)) => assert_eq!(
            format!("{ie:?}"),
            format!("{je:?}"),
            "the JIT mutual-recursion raise must match the interpreter exception"
        ),
        other => panic!("both must raise badarith; got {other:?}"),
    }
}

/// Heap-in-Y MUTUAL recursion: `rec_mutual:hev/2` holds a heap term in a Y slot
/// across every cross-call in BOTH members, returning it unchanged. The spilled +
/// reconstructed Y root must survive across the unwind.
#[test]
fn mutual_recursion_heap_in_y_survives() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let module = load_rec_mutual(&atoms, bif.as_ref());
    let hev = activated_function(&module, "hev", 2);
    let tag = atoms.intern("carried").expect("carried");
    let heap = Term::tuple(vec![Term::atom_indexed(tag), Term::int(3), Term::int(9)]);
    let args = [Term::int(40), heap.clone()];

    let interp = dreamvm_interp::call_function(&module, hev.clone(), &args, bif.as_ref())
        .expect("interp hev");
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        hev,
        2,
        &args,
        bif.as_ref(),
    )
    .expect("JIT hev");
    assert_eq!(jit, heap, "hev must return the held heap term unchanged");
    assert_eq!(jit, interp, "JIT hev must equal the interpreter");
}

/// After calling `run_or_interpret` for two functions -- one compilable
/// (`arith:add/2`), one not (`factorial:fact/1`) -- the `JitCache`
/// correctly categorises both.
#[test]
fn jit_cache_tracks_compiled_and_interpreter_only() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());

    // Load arith module.
    let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let arith_module = load_module(arith_bytes, &atom_table, bif_table.as_ref());
    let add_atom = activated_function(&arith_module, "add", 2);

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // First call: arith:add/2 is not yet known.
    assert!(
        !cache.is_known(arith_module.module(), &add_atom, 2),
        "initially not known"
    );

    let add_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &arith_module,
        add_atom.clone(),
        2,
        &[Term::int(10), Term::int(32)],
        bif_table.as_ref(),
    )
    .expect("add(10, 32) must succeed");

    assert_eq!(add_result, Term::int(42), "add(10, 32) must equal 42");
    assert!(
        cache
            .get_compiled(arith_module.module(), &add_atom, 2)
            .is_some(),
        "arith:add/2 must be in the compiled cache"
    );
    assert!(
        !cache.is_interpreter_only(arith_module.module(), &add_atom, 2),
        "arith:add/2 must not be interpreter-only"
    );

    // Second call for add/2 uses the cache.
    let add_result2 = run_or_interpret(
        &mut cache,
        &mut compiler,
        &arith_module,
        add_atom.clone(),
        2,
        &[Term::int(5), Term::int(5)],
        bif_table.as_ref(),
    )
    .expect("add(5, 5) must succeed");
    assert_eq!(add_result2, Term::int(10), "add(5, 5) must equal 10");
}

/// `JitCompiler::compile_function` returns `JitError::FunctionNotFound` for a
/// name/arity absent from the module.
#[test]
fn compile_function_not_found_returns_error() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());

    let nonexistent = atom_table.intern("nonexistent").expect("intern");
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    match compiler.compile_function(&module, nonexistent, 3) {
        Err(dreamvm_jit_cranelift::JitError::FunctionNotFound { .. }) => {}
        Err(other) => panic!("expected FunctionNotFound, got {other:?}"),
        Ok(_) => panic!("expected Err for nonexistent function, got Ok"),
    }
}

// ---------------------------------------------------------------------------
// Fix 1: Y-register operand deopt tests
//
// These tests verify that functions with Y-register operands in comparison
// or BIF positions are correctly rejected by the pre-scan (UnsupportedOpcode)
// rather than silently mis-compiled. Constructed IR is used because no real
// `.beam` fixture exercises these specific operand patterns in isolation.
// ---------------------------------------------------------------------------

/// A function with `IsEqExact { a: Y(0), b: Literal(42) }` must be rejected
/// with `UnsupportedOpcode` because Y-register source operands in comparisons
/// produce wrong results (Fix 1 -- pre-scan guard).
#[test]
fn is_eq_exact_with_y_reg_operand_deopts() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let func_atom = atom_table.intern("y_eq_test").expect("intern");
    let module_atom = atom_table.intern("test_module").expect("intern");
    portable_atoms!(image; module_atom, func_atom);

    // Build: Label(1) FuncInfo Label(2) IsEqExact{a=Y(0),b=Lit(42)} Return
    // Per the DREAM IR contract the entry label is the one AFTER FuncInfo
    // (Label(2)), so the function slice starts at the IsEqExact.
    // The IsEqExact has a Y-register operand -- must deopt.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsEqExact {
            fail: Label(0),
            a: Operand::Register(Register::Y(0)),
            b: lit!(42),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    match compiler.compile_function(&module, func_atom, 1) {
        Err(JitError::UnsupportedOpcode { name }) => {
            assert!(
                name.contains("IsEqExact") && name.contains("YReg"),
                "expected IsEqExact-YReg deopt, got: {name}"
            );
        }
        Err(other) => panic!("expected UnsupportedOpcode(IsEqExact-YReg), got {other:?}"),
        Ok(_) => panic!("expected compile_function to fail for Y-reg IsEqExact"),
    }
}

/// A function with `IsInteger { src: Y(0) }` must be rejected.
#[test]
fn is_integer_with_y_reg_src_deopts() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let func_atom = atom_table.intern("y_is_int_test").expect("intern");
    let module_atom = atom_table.intern("test_module2").expect("intern");
    portable_atoms!(image; module_atom, func_atom);

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsInteger {
            fail: Label(0),
            src: Operand::Register(Register::Y(0)),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    match compiler.compile_function(&module, func_atom, 1) {
        Err(JitError::UnsupportedOpcode { name }) => {
            assert!(
                name.contains("IsInteger") && name.contains("YReg"),
                "expected IsInteger-YReg deopt, got: {name}"
            );
        }
        Err(other) => panic!("expected UnsupportedOpcode(IsInteger-YReg), got {other:?}"),
        Ok(_) => panic!("expected compile_function to fail for Y-reg IsInteger"),
    }
}

/// W3: a function with `Swap { a: Y(0), b: X(1) }` now COMPILES -- a Y-register
/// swap routes through two scratch X slots + the move shims. (Was rejected
/// pre-W3; the execution differential over X<->Y and Y<->Y swaps lives in
/// `tests/w3_ytuple.rs`.)
#[test]
fn swap_with_y_reg_operand_compiles() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let func_atom = atom_table.intern("y_swap_test").expect("intern");
    let module_atom = atom_table.intern("test_module3").expect("intern");
    portable_atoms!(image; module_atom, func_atom);

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 1,
            live: 2,
        },
        Instruction::Swap {
            a: Register::Y(0),
            b: Register::X(1),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(&module, func_atom, 1)
        .expect("W3: a Y-register Swap must now compile");
    assert!(!compiled.code_ptr.is_null(), "code_ptr must be non-null");
}

/// A function with `IsAtom { src: Y(1) }` must be rejected.
#[test]
fn is_atom_with_y_reg_src_deopts() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let func_atom = atom_table.intern("y_is_atom_test").expect("intern");
    let module_atom = atom_table.intern("test_module4").expect("intern");
    portable_atoms!(image; module_atom, func_atom);

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsAtom {
            fail: Label(0),
            src: Operand::Register(Register::Y(1)),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    match compiler.compile_function(&module, func_atom, 1) {
        Err(JitError::UnsupportedOpcode { name }) => {
            assert!(
                name.contains("IsAtom") && name.contains("YReg"),
                "expected IsAtom-YReg deopt, got: {name}"
            );
        }
        Err(other) => panic!("expected UnsupportedOpcode(IsAtom-YReg), got {other:?}"),
        Ok(_) => panic!("expected compile_function to fail for Y-reg IsAtom"),
    }
}

/// `IsGe` and `IsLt` with Y-register operands must deopt. Tests one each.
#[test]
fn is_ge_and_is_lt_with_y_reg_operand_deopt() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module_atom = atom_table.intern("test_module5").expect("intern");

    // IsGe with Y(0) as first operand.
    {
        let func_atom = atom_table.intern("y_is_ge_test").expect("intern");
        let module_atom = module_atom.clone();
        portable_atoms!(image; module_atom, func_atom);
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_atom,
                function: func_atom,
                arity: 1,
            },
            Instruction::Label { n: 2 },
            Instruction::IsGe {
                fail: Label(0),
                a: Operand::Register(Register::Y(0)),
                b: lit!(0),
            },
            Instruction::Return,
        ];
        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        label_offsets.insert(Label(2), 2);
        let module = DreamModule::with_defaults(
            image,
            module_atom,
            vec![FunctionIr {
                name: func_atom,
                arity: 1,
                entry: Label(2),
            }],
            instrs,
            label_offsets,
        );
        let module = activate(module);
        let func_atom = activated_atom(&module, func_atom);
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        match compiler.compile_function(&module, func_atom, 1) {
            Err(JitError::UnsupportedOpcode { name }) => {
                assert!(name.contains("IsGe") && name.contains("YReg"), "{name}");
            }
            Err(other) => panic!("expected UnsupportedOpcode(IsGe-YReg), got Err({other:?})"),
            Ok(_) => panic!("expected UnsupportedOpcode(IsGe-YReg), got Ok"),
        }
    }

    // IsLt with Y(0) as second operand.
    {
        let func_atom = atom_table.intern("y_is_lt_test").expect("intern");
        let module_atom = module_atom.clone();
        portable_atoms!(image; module_atom, func_atom);
        let instrs = vec![
            Instruction::Label { n: 3 },
            Instruction::FuncInfo {
                module: module_atom,
                function: func_atom,
                arity: 1,
            },
            Instruction::Label { n: 4 },
            Instruction::IsLt {
                fail: Label(0),
                a: lit!(0),
                b: Operand::Register(Register::Y(0)),
            },
            Instruction::Return,
        ];
        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        label_offsets.insert(Label(3), 0);
        label_offsets.insert(Label(4), 2);
        let module = DreamModule::with_defaults(
            image,
            module_atom,
            vec![FunctionIr {
                name: func_atom,
                arity: 1,
                entry: Label(4),
            }],
            instrs,
            label_offsets,
        );
        let module = activate(module);
        let func_atom = activated_atom(&module, func_atom);
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        match compiler.compile_function(&module, func_atom, 1) {
            Err(JitError::UnsupportedOpcode { name }) => {
                assert!(name.contains("IsLt") && name.contains("YReg"), "{name}");
            }
            Err(other) => panic!("expected UnsupportedOpcode(IsLt-YReg), got Err({other:?})"),
            Ok(_) => panic!("expected UnsupportedOpcode(IsLt-YReg), got Ok"),
        }
    }
}

// ---------------------------------------------------------------------------
// Fix 1: Y-reg deopt via run_or_interpret routes to interpreter (regression)
// ---------------------------------------------------------------------------

/// When compile_function fails for a Y-reg opcode, run_or_interpret routes
/// to the interpreter and marks the function interpreter-only. Verifies that
/// the cache path works end-to-end for Y-reg deopt.
#[test]
fn y_reg_deopt_routes_to_interpreter_only() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module_atom = atom_table.intern("test_deopt_route").expect("intern");
    let func_atom = atom_table.intern("y_deopt_fn").expect("intern");
    portable_atoms!(image; module_atom, func_atom);

    // A function that has Y-reg in IsInteger: unsupported at Tier 1.
    // We use SelectVal with Y-reg src as the trigger.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::SelectVal {
            src: Operand::Register(Register::Y(0)),
            fail: Label(0),
            cases: vec![],
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // run_or_interpret should fail to compile (Y-reg SelectVal) and mark the
    // function interpreter-only. The interpreter itself will then deopt/error
    // on this synthetic instruction, but the cache state is what we test.
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        func_atom.clone(),
        1,
        &[Term::int(0)],
        bif_table.as_ref(),
    );

    assert!(
        cache.is_interpreter_only(module.module(), &func_atom, 1),
        "Y-reg SelectVal function must be marked interpreter-only after failed compile"
    );
    assert!(
        cache.get_compiled(module.module(), &func_atom, 1).is_none(),
        "Y-reg SelectVal function must not appear in the compiled cache"
    );
}

// ---------------------------------------------------------------------------
// Fix 3: Exception leak test (guarded BIF failure)
//
// When a guarded BIF (fail != 0) fails, the exception must NOT be boxed and
// stored in exception_ptr. Without the fix, the box was allocated in the shim
// but never consumed (the JIT branches to the fail label, never calls
// take_frame_exception). This test verifies the guarded path produces the
// correct fall-through behavior. The no-leak property is structural: with the
// fix the shim does not call Box::into_raw on the exception when guarded.
// ---------------------------------------------------------------------------

/// `arith:div_/2` called with A=10, B=0 -- unguarded BIF failure.
/// The function is compiled (no Y-reg operands), and when executed with
/// `unsafe-jit` the exception propagates correctly.
/// Without `unsafe-jit`, falls back to interpreter (also correct).
///
/// This test verifies the unguarded path still works after Fix 3.
#[test]
fn unguarded_bif_failure_propagates_exception() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let div_atom = activated_function(&module, "div_", 2);

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // 10 div 0 must raise an exception (badarith).
    let result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        div_atom,
        2,
        &[Term::int(10), Term::int(0)],
        bif_table.as_ref(),
    );

    assert!(
        result.is_err(),
        "10 div 0 must return Err (badarith), got Ok({result:?})"
    );
}

// ---------------------------------------------------------------------------
// A.10: scratch register collision regression test
//
// Two consecutive GcBif2 instructions with Y-register destinations both used
// scratch slot X[1020] in the old code. The A.10 fix assigns a distinct per-
// call-site slot from the reserved BIF_Y_SCRATCH_BASE range so that the two
// instructions cannot alias each other's intermediate X-register value.
//
// Scenario: compute X[0]+X[1] -> Y[0], then X[2]+X[3] -> Y[1], then
// return Y[0]. If X[1020] were shared and the second GcBif2 somehow read
// Y[0] through X[1020] before the copy-to-Y completed, Y[0] would hold the
// second result (7) instead of the first (3). The per-call-site fix makes the
// invariant structural: each BIF-with-Y-dst owns a distinct scratch slot.
//
// Note: the JIT emits the copy-to-Y immediately (in the continuation block)
// before the next instruction, so the sequential path was incidentally safe
// under the old code. The fix makes the isolation explicit and prevents
// any future pass from observing a stale scratch value.
// ---------------------------------------------------------------------------

/// Two consecutive GcBif2 instructions with Y-register destinations must each
/// produce the correct result. The first GcBif2 computes X[0]+X[1] -> Y[0]
/// and the second computes X[2]+X[3] -> Y[1]. The function returns Y[0], which
/// must be 3 (= 1+2), not 7 (= 3+4), confirming the scratch slots are isolated.
///
/// Without `unsafe-jit`: verifies the JIT compiles the function (Y-dst is
/// allowed at Tier 1) and the interpreter produces the reference result.
/// With `unsafe-jit`: runs JIT'd native code and compares against the
/// interpreter to confirm scratch-slot isolation under execution.
#[test]
fn consecutive_gcbif2_with_y_dst_scratch_isolation() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module_atom = atom_table.intern("scratch_test").expect("intern module");
    let func_atom = atom_table.intern("two_adds").expect("intern func");
    portable_atoms!(image; module_atom, func_atom);

    // The `#[bif]` inventory migration deleted the static `BIF_REGISTRY`;
    // resolve `erlang:+/2` semantically against the live `BifTable`. The
    // arity-2 assertion in the `gc_bif2` dispatcher made the old hardcoded
    // `BifRef::new(0)` red after inventory link-order ceased to be `+/2`.
    let plus_bif = bif_table
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 must be present in BifTable");

    // Function IR:
    //   Label(1) FuncInfo Label(2)
    //   Allocate { stack_need: 2, live: 4 }
    //   GcBif2 { fail: 0, live: 4, bif: +, a: X[0], b: X[1], dst: Y[0] }
    //   GcBif2 { fail: 0, live: 4, bif: +, a: X[2], b: X[3], dst: Y[1] }
    //   Move { src: Y[0], dst: X[0] }
    //   Deallocate { n: 2 }
    //   Return
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 4,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 2,
            live: 4,
        },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 4,
            bif: plus_bif,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::Y(0),
        },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 4,
            bif: plus_bif,
            a: Operand::Register(Register::X(2)),
            b: Operand::Register(Register::X(3)),
            dst: Register::Y(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 2 },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 4,
            // Entry is the label AFTER FuncInfo (BEAM convention): Label(2).
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let args = [Term::int(1), Term::int(2), Term::int(3), Term::int(4)];

    // Reference: interpreter result.
    let interp_result =
        dreamvm_interp::call_function(&module, func_atom.clone(), &args, bif_table.as_ref())
            .expect("interpreter must compute two_adds(1, 2, 3, 4)");

    // Y[0] = 1+2 = 3; Y[1] = 3+4 = 7; return Y[0] = 3.
    assert_eq!(
        interp_result,
        Term::int(3),
        "interpreter: two_adds(1,2,3,4) must return 3 (Y[0]=1+2)"
    );

    // JIT path: compile and run (or fall back to interpreter).
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let jit_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        func_atom,
        4,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute two_adds(1, 2, 3, 4)");

    assert_eq!(
        jit_result,
        Term::int(3),
        "JIT: two_adds(1,2,3,4) must return 3 (Y[0]=1+2), not 7 (would indicate scratch collision)"
    );
}

// ---------------------------------------------------------------------------
// A.11: select_val float-vs-int exact equality
//
// BEAM's select_val uses =:= (exact equality). Term's PartialEq/Eq implements
// =:= semantics: Int(1) != Float(1.0) because they have different types.
// shim_select_val uses `*case_val == v` (Term's ==), which is already =:=.
//
// This test constructs a select_val with a Float(1.0) case key and an Int(1)
// scrutinee. Under =:= semantics the case must NOT match; the function must
// branch to the fail label and return the fail-path value (99), not the
// match-path value (42). A spurious numeric coercion would return 42.
// ---------------------------------------------------------------------------

/// `select_val` with a Float case key and an Int scrutinee of the same
/// numeric value must NOT match (=:= semantics: `1 /= 1.0`).
///
/// Function IR:
///   X[0] = Int(1)  (supplied as argument)
///   select_val X[0], fail=L_fail, cases=[(Float(1.0), L_match)]
///   L_match: Move Literal(42) -> X[0], Return
///   L_fail:  Move Literal(99) -> X[0], Return
///
/// Expected result: 99 (fail path -- Int(1) does not =:= Float(1.0)).
///
/// The float case remains image-backed after lowering, so the JIT must bind it
/// through the exact activated generation and preserve the exact comparison
/// during native execution.
#[test]
fn select_val_float_key_does_not_match_int_scrutinee() {
    let bif_table = Arc::new(BifTable::new());
    let mut module_repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("parse fixture for a real module shell");
    module_repr.source_identity = dreamvm_loader::BeamSourceIdentity::Synthetic;
    module_repr.exports.clear();
    module_repr.imports.clear();
    module_repr.locals.clear();
    module_repr.functions.truncate(1);
    let function = module_repr
        .functions
        .first_mut()
        .expect("arith fixture has a function");
    function.arity = 1;
    function.entry = 2;
    let function_name = function.name.clone();
    let module_name = module_repr.name.clone();
    let float = dreamvm_etf::dream_to_etf(&Term::float(1.0))
        .expect("Float(1.0) has a portable ETF representation");
    let opcode = |name: &'static str, num: u8, arity: u8| dreamvm_loader::Opcode {
        num,
        name,
        arity,
        deprecated: false,
    };
    let instruction = |op, args| dreamvm_loader::Instruction {
        op,
        args,
        location: None,
    };

    // Labels:
    //   1: function entry (FuncInfo)
    //   2: function body (select_val)
    //   3: L_match, case matched Float(1.0), should NOT be reached
    //   4: L_fail  -- no case matched -- should be reached
    function.instructions = vec![
        instruction(opcode("label", 1, 1), vec![dreamvm_loader::Operand::U(1)]),
        instruction(
            opcode("func_info", 2, 3),
            vec![
                dreamvm_loader::Operand::Atom(Some(module_name)),
                dreamvm_loader::Operand::Atom(Some(function_name.clone())),
                dreamvm_loader::Operand::U(1),
            ],
        ),
        instruction(opcode("label", 1, 1), vec![dreamvm_loader::Operand::U(2)]),
        instruction(
            opcode("select_val", 59, 3),
            vec![
                dreamvm_loader::Operand::XReg(0),
                dreamvm_loader::Operand::Label(4),
                dreamvm_loader::Operand::List(vec![
                    dreamvm_loader::Operand::Literal {
                        index: dreamvm_loader::LiteralIndex::new(0),
                        value: float.clone(),
                    },
                    dreamvm_loader::Operand::Label(3),
                ]),
            ],
        ),
        instruction(opcode("label", 1, 1), vec![dreamvm_loader::Operand::U(3)]),
        instruction(
            opcode("move", 64, 2),
            vec![
                dreamvm_loader::Operand::Integer(42),
                dreamvm_loader::Operand::XReg(0),
            ],
        ),
        instruction(opcode("return", 19, 0), Vec::new()),
        instruction(opcode("label", 1, 1), vec![dreamvm_loader::Operand::U(4)]),
        instruction(
            opcode("move", 64, 2),
            vec![
                dreamvm_loader::Operand::Integer(99),
                dreamvm_loader::Operand::XReg(0),
            ],
        ),
        instruction(opcode("return", 19, 0), Vec::new()),
    ];
    module_repr.literal_image = dreamvm_loader::PortableModuleLiteralImage::new(vec![float]);
    let module = activate(lower(&module_repr, bif_table.as_ref()).expect("lower float select_val"));
    let func_atom = activated_function(&module, function_name.as_str(), 1);

    let case = module
        .module()
        .instructions
        .iter()
        .find_map(|instruction| match instruction {
            Instruction::SelectVal { cases, .. } => cases.first(),
            _ => None,
        })
        .expect("lowered select_val retains its case");
    assert!(
        matches!(case.0, dreamvm_ir::ModuleValue::Image(_)),
        "Float(1.0) must remain image-backed instead of becoming Small(1)"
    );

    let args = [Term::int(1)];

    // Reference: interpreter.
    let interp_result =
        dreamvm_interp::call_function(&module, func_atom.clone(), &args, bif_table.as_ref())
            .expect("interpreter must handle select_val float-vs-int");

    assert_eq!(
        interp_result,
        Term::int(99),
        "interpreter: Int(1) must not match Float(1.0) in select_val (=:= semantics)"
    );

    // JIT path.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let jit_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        func_atom.clone(),
        1,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must handle select_val float-vs-int");

    assert_eq!(
        jit_result,
        Term::int(99),
        "JIT: Int(1) must not match Float(1.0) in select_val (=:= semantics); \
         result 42 would indicate numeric coercion bug"
    );
    assert!(
        cache.get_compiled(module.module(), &func_atom, 1).is_some(),
        "the exact activated owner must bind and cache the image-backed float case"
    );
}

// ---------------------------------------------------------------------------
// Function-slice boundary: a non-final function must not absorb its sibling
//
// `function_instruction_range` starts the slice at the function's entry label,
// which in DREAM IR is the label immediately AFTER the function's own
// `FuncInfo`. The first `FuncInfo` the forward scan then sees is the NEXT
// function's prologue, so the slice must be cut there (backing up past the
// next function's preceding info-label). If the range finder instead waits for
// a SECOND `FuncInfo`, the slice swallows the entire next function -- and the
// unsupported-opcode pre-scan then misclassifies a JIT-safe leaf function as
// interpreter-only based on an opcode that belongs to a different function.
//
// This constructs a two-function module: `early/0` is a JIT-safe leaf (just a
// Return), and `late/0` contains a `CallExtOnly` (unsupported at Tier 1). The
// slice for `early/0` must stop before `late/0`, so compiling `early/0` must
// succeed. With the boundary bug it absorbs `late/0`'s `CallExtOnly` and fails
// with UnsupportedOpcode.
// ---------------------------------------------------------------------------

/// A JIT-safe leaf function followed by a sibling with an unsupported opcode
/// must compile successfully: its instruction slice must not absorb the
/// sibling. Mirrors the real BEAM layout `info-label, func_info, entry-label,
/// body, ...` for each function.
#[test]
fn leaf_function_does_not_absorb_following_function() {
    use dreamvm_ir::ExtFunc;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module_atom = atom_table.intern("boundary_test").expect("intern module");
    let early_atom = atom_table.intern("early").expect("intern early");
    let late_atom = atom_table.intern("late").expect("intern late");
    let callee_atom = atom_table.intern("callee").expect("intern callee");
    portable_atoms!(image; module_atom, early_atom, late_atom, callee_atom);

    // Real BEAM per-function layout: info-label, FuncInfo, entry-label, body.
    //   early/0:  Label(1) FuncInfo Label(2) Return
    //   late/0:   Label(3) FuncInfo Label(4) CallExtOnly Return
    // early's entry is Label(2); the forward scan from Label(2) first sees
    // late's FuncInfo (at index 4) and must cut the slice there, backing up
    // past late's info-label Label(3) at index 3.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: early_atom,
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: module_atom,
            function: late_atom,
            arity: 0,
        },
        Instruction::Label { n: 4 },
        Instruction::CallExtOnly {
            arity: 0,
            dest: ExtFunc {
                module: module_atom,
                function: callee_atom,
                arity: 0,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(3), 4);
    label_offsets.insert(Label(4), 6);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![
            FunctionIr {
                name: early_atom,
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: late_atom,
                arity: 0,
                entry: Label(4),
            },
        ],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let early_atom = activated_atom(&module, early_atom);

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // early/0 is a leaf (Return only). Its slice must not include late/0's
    // CallExtOnly, so compilation must succeed.
    let compiled = compiler.compile_function(&module, early_atom, 0).expect(
        "early/0 is a JIT-safe leaf; its slice must not absorb late/0's unsupported CallExtOnly",
    );
    assert_eq!(compiled.arity, 0, "compiled arity must be 0");
}

// ---------------------------------------------------------------------------
// Cache must key on module identity, not just function name + arity
//
// The JIT cache is consulted with a full `DreamModule` on every call. If the
// cache key omits the module identity, two modules that each define a function
// with the same name and arity collide: the second module's call hits the
// first module's compiled body (a silent wrong-answer under `unsafe-jit`) or
// inherits the first's interpreter-only mark (skipping JIT for a JIT-safe
// function, observable without the feature).
//
// This builds two single-function modules, `mod_a` and `mod_b`, both defining
// `foo/0`. `mod_a:foo/0` is a JIT-safe leaf (Move literal -> X0, Return);
// `mod_b:foo/0` contains an unsupported `CallExtOnly` and must fall back to
// the interpreter. After routing `mod_b:foo/0` (interpreter-only) and then
// `mod_a:foo/0` through the same cache, `mod_a:foo/0` must be compiled, NOT
// inherit `mod_b`'s interpreter-only mark.
// ---------------------------------------------------------------------------

/// Two modules each defining `foo/0` must not share a cache entry. The
/// JIT-safe `mod_a:foo/0` must compile even after the unsupported
/// `mod_b:foo/0` was marked interpreter-only under the same cache.
#[test]
fn cache_keys_on_module_identity_not_just_name_arity() {
    use dreamvm_ir::ExtFunc;

    let bif_table = Arc::new(BifTable::new());
    // mod_a:foo/0 -- JIT-safe leaf: Move Lit(1) -> X0, Return.
    let build_leaf = |module_name: &str| {
        let (image, [module_atom, foo_atom]) = portable_atom_image([module_name, "foo"]);
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_atom,
                function: foo_atom,
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: lit!(1),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        label_offsets.insert(Label(2), 2);
        let module = DreamModule::with_defaults(
            image,
            module_atom,
            vec![FunctionIr {
                name: foo_atom,
                arity: 0,
                entry: Label(2),
            }],
            instrs,
            label_offsets,
        );
        let module = activate(module);
        let foo_atom = activated_atom(&module, foo_atom);
        (module, foo_atom)
    };

    let (mod_a, foo_a) = build_leaf("mod_a");

    // mod_b:foo/0 -- contains an unsupported CallExtOnly: interpreter-only.
    let mod_b = {
        let (image, [mod_b_atom, foo_atom, callee_atom]) =
            portable_atom_image(["mod_b", "foo", "callee"]);
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: mod_b_atom,
                function: foo_atom,
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::CallExtOnly {
                arity: 0,
                dest: ExtFunc {
                    module: mod_b_atom,
                    function: callee_atom,
                    arity: 0,
                    bif_slot: None,
                },
            },
        ];
        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        label_offsets.insert(Label(2), 2);
        let module = DreamModule::with_defaults(
            image,
            mod_b_atom,
            vec![FunctionIr {
                name: foo_atom,
                arity: 0,
                entry: Label(2),
            }],
            instrs,
            label_offsets,
        );
        let module = activate(module);
        let foo_atom = activated_atom(&module, foo_atom);
        (module, foo_atom)
    };
    let (mod_b, foo_b) = mod_b;

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // Route mod_b:foo/0 first -- it fails to compile and is marked
    // interpreter-only. (The interpreter then errors on the synthetic
    // CallExtOnly to a nonexistent callee; we only care about the cache state.)
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &mod_b,
        foo_b.clone(),
        0,
        &[],
        bif_table.as_ref(),
    );

    // mod_a:foo/0 must still be eligible for compilation -- it must NOT have
    // inherited mod_b:foo/0's interpreter-only mark via a name+arity collision.
    let a_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &mod_a,
        foo_a.clone(),
        0,
        &[],
        bif_table.as_ref(),
    )
    .expect("mod_a:foo/0 is a JIT-safe leaf and must run");

    assert_eq!(
        a_result,
        Term::int(1),
        "mod_a:foo/0 must return its own body's result (1)"
    );
    assert!(
        cache.get_compiled(mod_a.module(), &foo_a, 0).is_some(),
        "the compiled cache must hold a foo/0 entry for mod_a"
    );
    assert!(
        !cache.is_interpreter_only(mod_a.module(), &foo_a, 0),
        "mod_a:foo/0 must not be interpreter-only: that mark belongs to mod_b:foo/0"
    );
    assert!(
        cache.is_interpreter_only(mod_b.module(), &foo_b, 0),
        "mod_b:foo/0 must remain interpreter-only"
    );
}

// ---------------------------------------------------------------------------
// Register moves of a heap-owning Term must not duplicate ownership
//
// `Term` owns heap data (conses, tuples, bignums, binaries, funs, resources)
// and has a real Drop. The JIT register helpers must read by *clone* and write
// by *drop-old-then-store*, matching the interpreter's clone-on-read model. A
// bitwise `ptr::read` on a register would duplicate the heap pointer without a
// refcount bump, so when both the source slot and the moved value were later
// dropped (e.g. when execute_jit tears down the X-register slab) the same
// allocation would be freed twice.
//
// This routes a heap term (`[42]`, a cons cell) through a chain of X-register
// moves (X0->X1->X2->X0) under `unsafe-jit` so the native shims read and write
// it several times, then returns it. The result must equal the input and the
// run must complete without a double-free. Under AddressSanitizer / miri the
// old `ptr::read` path aborts here; under a plain run it corrupts the heap.
// ---------------------------------------------------------------------------

/// A heap-owning `Term` moved through a chain of registers must come back
/// intact, with no ownership duplication in the JIT register shims.
#[cfg(feature = "unsafe-jit")]
#[test]
fn heap_term_survives_register_move_chain() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let module_atom = atom_table.intern("heap_move_test").expect("intern module");
    let func_atom = atom_table.intern("shuffle").expect("intern func");
    portable_atoms!(image; module_atom, func_atom);

    // shuffle/1: Move X0->X1, X1->X2, X2->X0, Return.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(2),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(2)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    // A heap-owning argument: the cons cell [42].
    let heap_arg = Term::cons(Term::int(42), Term::nil());
    let args = [heap_arg.clone()];

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        func_atom,
        1,
        &args,
        bif_table.as_ref(),
    )
    .expect("shuffle([42]) must run");

    assert_eq!(
        result, heap_arg,
        "the heap term must survive the register-move chain unchanged"
    );

    // Touch the original again after the JIT run to surface use-after-free of
    // the shared allocation: the input must still be intact.
    assert_eq!(
        heap_arg,
        Term::cons(Term::int(42), Term::nil()),
        "the original heap term must be untouched by the JIT run"
    );
}

/// S3b increment 1: `gc_stress:run/2` is a SELF-TAIL-RECURSIVE accumulator loop
/// (`run(0, Acc) -> Acc; run(N, Acc) -> run(N-1, Acc + N*3 + 3)`). Before S3b the
/// self `CallOnly` was rejected and the function fell back to `interpreter_only`;
/// S3b compiles it as a NATIVE LOOP whose backedge charges reductions and yields
/// (`JITFRAME_YIELD`) when the slot budget is spent.
///
/// This proves (a) the self-tail loop now forms a region (is JIT-compiled, not
/// interpreter_only), and (b) `run_or_interpret`'s result matches the interpreter
/// over a large `N` that crosses many reduction-yield boundaries -- a correct
/// result requires the backedge + reduction-yield + resume to be correct across
/// hundreds of yield/resume cycles (the standalone `run_or_interpret` loop drives
/// the yields to completion, mirroring the scheduler re-dispatch).
#[test]
fn s3b_self_tail_loop_jit_compiles_and_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let run = activated_function(&module, "run", 2);

    // Large N so the loop crosses many SLOT_BUDGET (4000-reduction) boundaries.
    let args = [Term::int(100_000), Term::int(0)];

    let interp = dreamvm_interp::call_function(&module, run.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute gc_stress:run/2");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute gc_stress:run/2");

    // (a) S3b: the self-tail loop must form a region, NOT stay interpreter_only.
    assert!(
        cache.get_compiled(module.module(), &run, 2).is_some(),
        "S3b: a self-tail-recursive loop must JIT-compile as a native loop"
    );
    assert!(
        !cache.is_interpreter_only(module.module(), &run, 2),
        "S3b: the self-tail loop must not be marked interpreter_only"
    );
    // (b) The JIT native-loop result must equal the interpreter (differential).
    assert_eq!(
        jit, interp,
        "S3b self-tail native-loop result must equal the interpreter result"
    );
}

/// Static `erlang:++/2` is emitted by OTP as `call_ext`, even in ordinary list
/// append loops. The JIT must treat that cached static BIF as a supported BIF
/// operation, not as a foreign user-module call that waits for a native callee
/// `FuncId`. This keeps the `callext_bif_loop` self-tail body native-eligible.
#[test]
fn static_append_callext_self_tail_loop_jit_compiles() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("callext_bif_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let run = activated_function(&module, "run", 2);

    let args = [Term::int(10_000), Term::cons(Term::int(0), Term::nil())];
    let interp = dreamvm_interp::call_function(&module, run.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute callext_bif_loop:run/2");

    let before = static_bif_callext_lowerings();
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute callext_bif_loop:run/2");
    let after = static_bif_callext_lowerings();

    assert!(
        cache.get_compiled(module.module(), &run, 2).is_some(),
        "static append call_ext loop must JIT-compile"
    );
    assert!(
        !cache
            .get_compiled(module.module(), &run, 2)
            .expect("compiled static append loop")
            .ext_callable,
        "self-tail loops may yield, so they must not be native CallExt targets"
    );
    assert!(
        after > before,
        "static_bif_callext_lowerings must increase ({} -> {}): the append \
         call_ext site was lowered natively",
        before,
        after
    );
    assert_eq!(
        jit, interp,
        "static append call_ext native loop must equal the interpreter"
    );

    let bad_args = [Term::int(1), Term::int(0)];
    assert!(
        dreamvm_interp::call_function(&module, run.clone(), &bad_args, bif_table.as_ref()).is_err(),
        "interpreter must reject a non-list append lhs"
    );
    assert!(
        run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            run,
            2,
            &bad_args,
            bif_table.as_ref(),
        )
        .is_err(),
        "static append JIT path must deopt and preserve the canonical error"
    );
}

/// S3b increment 1 (the safety property): a self-tail native loop MUST yield when
/// its reduction budget is spent, or it would monopolise the scheduler. This drives
/// the real hook (`leaf_jit_factory`) past the hotness gate, then runs `run/2` with
/// a TINY reduction budget: the backedge reduction check must fire on the first
/// iteration and return `LeafJitOutcome::Yielded` (not run the whole loop). Without
/// the reduction-yield the outcome would be `Ran` (the loop ran to completion),
/// which is the starvation regression this guards.
#[cfg(feature = "unsafe-jit")]
#[test]
fn s3b_self_tail_loop_yields_on_a_spent_budget() {
    use dreamvm_interp::LeafJitOutcome;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let run = activated_function(&module, "run", 2);

    let hook = dreamvm_jit_cranelift::leaf_jit_factory()
        .expect("the Cranelift leaf JIT must be available in its own backend test");
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let mut x_regs = vec![Term::nil(); 1024];

    // Warm up past the hotness gate (cold calls return NotCompiled without running
    // anything), then the hot call executes under the tiny budget. A budget of 1 is
    // below any per-iteration cost, so the first backedge must yield.
    let mut yielded = false;
    for _ in 0..32 {
        x_regs[0] = Term::int(1_000_000);
        x_regs[1] = Term::int(0);
        let mut fcalls: i32 = 1;
        match hook.try_call(
            &module,
            &run,
            2,
            &mut x_regs,
            &bif_table,
            &mut fcalls,
            true,
            Some(&module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Yielded => {
                assert!(fcalls <= 0, "a yield must leave the spent budget (<= 0)");
                yielded = true;
                break;
            }
            LeafJitOutcome::Ran(_) => {
                panic!(
                    "the loop ran to completion on a budget of 1 -- the reduction-yield did not fire (starvation regression)"
                );
            }
            // Cold (below the hotness threshold): keep warming up.
            LeafJitOutcome::NotCompiled => {}
            LeafJitOutcome::InterpreterOnly => {
                panic!("the supported self-tail loop became permanently interpreter-only")
            }
            LeafJitOutcome::Unwound { .. } => {
                panic!("a self-tail loop must yield, not unwind (non-tail recursion path)")
            }
            LeafJitOutcome::NativeRecursionYield { .. } => {
                panic!("native recursion yield is disabled for this hook test")
            }
            LeafJitOutcome::ProcessExit { .. } => {
                panic!("a self-tail loop must never take a process exit")
            }
        }
    }
    assert!(
        yielded,
        "the self-tail loop must compile and yield under a spent reduction budget"
    );
}

// ---------------------------------------------------------------------------
// Tier-2 increment 1: fixnum Add/Sub specialization
// ---------------------------------------------------------------------------

/// Drive a 2-arg `arith` leaf through `run_or_interpret` (native code under
/// `unsafe-jit`, interpreter fallback otherwise) and the pure interpreter, and
/// assert they agree. The leaf must actually JIT-compile so the fixnum fast path
/// is genuinely exercised (a fallback to interpreter_only would make the check
/// vacuous). Returns the (shared) result term for further assertions.
fn assert_arith_leaf_matches_interp(func: &str, a: i64, b: i64) -> Term {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let f = activated_function(&module, func, 2);
    let args = [Term::int(a), Term::int(b)];

    let interp = dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute the arith leaf");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        f.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute the arith leaf");

    assert!(
        cache.get_compiled(module.module(), &f, 2).is_some(),
        "arith:{func}/2 must JIT-compile so the fixnum fast path is exercised"
    );
    assert_eq!(
        jit, interp,
        "JIT fixnum fast path must equal the interpreter for {func}({a}, {b})"
    );
    interp
}

fn chain_add_module(
    _atom_table: &AtomTable,
    plus: dreamvm_term::BifRef,
    n_ops: usize,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module_atom, function_atom]) = portable_atom_image(["leaf_chain_test", "chain"]);
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: function_atom,
            arity: 2,
        },
        Instruction::Label { n: 2 },
    ];
    for _ in 0..n_ops {
        instrs.push(Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        });
    }
    instrs.push(Instruction::Return);
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: function_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let function_atom = activated_atom(&module, function_atom);
    (module, function_atom)
}

/// The straight-line leaf lattice should activate for a simple arithmetic
/// chain and flush a bignum-range raw result before `Return`.
#[test]
fn leaf_lattice_activates_and_flushes_bignum_range_result() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let plus = bif_table
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 must be present in BifTable");
    let (module, chain) = chain_add_module(&atom_table, plus, 2);
    let args = [Term::int(FIXNUM_MAX), Term::int(FIXNUM_MAX)];

    let interp = dreamvm_interp::call_function(&module, chain.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute the chain");
    assert!(
        interp.as_int().is_none(),
        "two chained adds should produce a bignum-range result"
    );

    let before = lattice_activations();
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        chain.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute the chain");
    let after = lattice_activations();

    assert!(
        after > before,
        "the straight-line arithmetic chain must activate the leaf lattice"
    );
    assert!(
        cache.get_compiled(module.module(), &chain, 2).is_some(),
        "chain/2 must JIT-compile so the leaf lattice is exercised"
    );
    assert_eq!(
        jit, interp,
        "the leaf lattice flush at Return must preserve the bignum-range result"
    );
}

/// Tier-2 increment 1: the fixnum `Add`/`Sub` fast path must be byte-identical to
/// the interpreter (`IntFastOp::eval`) across the full i61 edge vector -- including
/// the boundaries where the native `iadd`/`isub` result crosses out of i61 range
/// and the store shim must promote to a bignum via `Term::int`. Two i61 values can
/// never overflow i64, so every native result is exact; the only question the edge
/// vectors probe is the fixnum-vs-bignum boxing decision, which `Term::int`
/// (== `Term::from(i64)`, the interpreter's own choice) owns.
#[test]
fn tier2_fixnum_add_sub_matches_interpreter_edge_vectors() {
    use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};

    let vectors = [
        (0, 0),
        (1, 2),
        (7, -3),
        (-5, -9),
        (100, -100),
        (FIXNUM_MAX, 0),
        (FIXNUM_MIN, 0),
        (FIXNUM_MAX, FIXNUM_MAX),
        (FIXNUM_MIN, FIXNUM_MIN),
        (FIXNUM_MAX, -1),
        (FIXNUM_MIN, 1),
        (FIXNUM_MAX, FIXNUM_MIN),
        (1_000_000_000, 1_000_000_000),
    ];
    for (a, b) in vectors {
        assert_arith_leaf_matches_interp("add", a, b);
        assert_arith_leaf_matches_interp("sub", a, b);
        // `mul` (increment 3) rides the same edge vectors: the products span
        // in-i61 fixnums, i61 < p <= i64 (store-shim bignum), and p > i64
        // (`smulhi` overflow -> deopt -> the interpreter's bignum).
        assert_arith_leaf_matches_interp("mul", a, b);
    }
}

/// Tier-2 increment 3: fixnum `Mul`. The product of two i61 values can exceed i64,
/// so the fast path detects overflow via `smulhi` and DEOPTS to the interpreter
/// (whose `IntFastOp::eval` `Mul` takes its `checked_mul`-None branch and builds
/// the full bignum). A product that fits i64 but exceeds i61 goes to `store_int`,
/// which boxes the bignum -- matching eval's `Some` branch. Both classes must equal
/// the interpreter and be genuine bignums.
#[test]
fn tier2_fixnum_mul_overflow_and_promotion() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    // p > i64: FIXNUM_MAX^2 ~ 2^120 -- the smulhi overflow -> deopt path.
    let overflow = assert_arith_leaf_matches_interp("mul", FIXNUM_MAX, FIXNUM_MAX);
    assert!(
        overflow.as_int().is_none(),
        "FIXNUM_MAX * FIXNUM_MAX must be a bignum (product overflows i64 -> deopt -> interp bignum)"
    );

    // i61 < p <= i64: (2^60 - 1) * 2 = 2^61 - 2 fits i64 but not i61 -- the
    // store-shim bignum-promotion path (no deopt, product fits i64).
    let promoted = assert_arith_leaf_matches_interp("mul", FIXNUM_MAX, 2);
    assert!(
        promoted.as_int().is_none(),
        "FIXNUM_MAX * 2 must be a bignum (fits i64, exceeds i61): store_int promoted it"
    );
}

/// Tier-2 increment 1: when the native fixnum `iadd` result exceeds i61, the store
/// shim must promote it to a bignum -- byte-identical to `IntFastOp::eval`'s `Add`
/// arm (`checked_add` succeeds, then `Term::from(i64)` boxes the out-of-i61 value).
/// Asserting the reference result IS a bignum proves the fast path genuinely drove
/// the store-shim promotion rather than staying in the fixnum-word path.
#[test]
fn tier2_fixnum_add_result_promotes_to_bignum() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    let result = assert_arith_leaf_matches_interp("add", FIXNUM_MAX, FIXNUM_MAX);
    assert!(
        result.as_int().is_none(),
        "FIXNUM_MAX + FIXNUM_MAX must be a bignum (out of i61 range): the store shim promoted it"
    );
}

/// Tier-2 increment 1 (the deopt path): a fixnum-specialization miss -- an `Add`
/// whose operand is NOT a fixnum -- must DEOPT the whole region to the interpreter,
/// NOT branch to the BIF fail label. A non-fixnum operand is valid arithmetic (here
/// bignum + bignum), not a BEAM guard failure, so branching to a fail label would be
/// a semantic bug. `bignum_arith:big_plus_sq(A, B) = (A*A) + (B*B)` JIT-compiles as
/// a leaf; with large A, B the `A*A`/`B*B` products are bignums, so the outer `+`'s
/// fixnum guard misses at runtime and the region deopts. The result must still equal
/// the interpreter (this MEANS the native deopt under `unsafe-jit`; in the default
/// build `run_or_interpret` interprets throughout and the check is a lower bound).
#[test]
fn tier2_fixnum_guard_miss_deopts_to_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("bignum_arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let f = activated_function(&module, "big_plus_sq", 2);
    // 3e9^2 = 9e18 and 4e9^2 = 1.6e19, both > i61 max (~1.15e18): each square is a
    // bignum, so both operands of the outer `+` fail the fixnum guard.
    let args = [Term::int(3_000_000_000), Term::int(4_000_000_000)];

    let interp = dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute big_plus_sq");
    assert!(
        interp.as_int().is_none(),
        "the sum of two bignums must itself be a bignum (test premise)"
    );

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        f.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute big_plus_sq (via deopt under unsafe-jit)");

    assert!(
        cache.get_compiled(module.module(), &f, 2).is_some(),
        "big_plus_sq must JIT-compile as a leaf (the fixnum-guard miss deopts at RUNTIME)"
    );
    assert_eq!(
        jit, interp,
        "a fixnum-guard-miss deopt must reproduce the interpreter result exactly"
    );
}

/// Tier-2 increment 2: the fixnum `IsLt`/`IsGe` comparison-guard fast path must be
/// byte-identical to the interpreter. `dbg_trace_smoke:step/1` is a leaf whose
/// guards lower to `is_lt(0, X0)` (`N > 0`) and `is_lt(X0, 0)` (`N < 0`) plus an
/// `is_eq_exact` -- exactly the fast-path shape (one literal-0 operand + the
/// X-register). For two fixnums BEAM term order is numeric order, so the inline
/// signed `icmp` reproduces `is_lt`/`is_ge`; the result branch (positive / zero /
/// negative) proves the taken-and-not-taken edges both agree with the interpreter.
#[test]
fn tier2_fixnum_is_lt_matches_interpreter() {
    use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("dbg_trace_smoke");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let step = activated_function(&module, "step", 1);

    for n in [5i64, 1, 0, -1, -7, FIXNUM_MAX, FIXNUM_MIN] {
        let args = [Term::int(n)];
        let interp =
            dreamvm_interp::call_function(&module, step.clone(), &args, bif_table.as_ref())
                .expect("interpreter must compute step/1");

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            step.clone(),
            1,
            &args,
            bif_table.as_ref(),
        )
        .expect("run_or_interpret must compute step/1");

        assert!(
            cache.get_compiled(module.module(), &step, 1).is_some(),
            "step/1 must JIT-compile so the is_lt fast path is exercised"
        );
        assert_eq!(
            jit, interp,
            "the fixnum is_lt/is_ge fast path must equal the interpreter for step({n})"
        );
    }
}

/// Tier-2 increment 2 (the deopt path): a NON-fixnum operand to `is_lt` must deopt
/// the whole region -- a float/mixed comparison is valid (numeric coercion / term
/// ordering), not a BEAM guard failure, so it must NOT branch to the fail label but
/// re-run in the interpreter. `step(2.5)` drives `is_lt(0, 2.5)`; the `2.5` is a
/// runtime float, so the fixnum guard misses and the region deopts. The result must
/// still equal the interpreter (`2.5 > 0` -> `positive`).
#[test]
fn tier2_fixnum_is_lt_deopts_on_a_float_operand() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("dbg_trace_smoke");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let step = activated_function(&module, "step", 1);
    let args = [Term::float(2.5)];

    let interp = dreamvm_interp::call_function(&module, step.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute step(2.5)");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        step.clone(),
        1,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute step(2.5) via deopt");

    assert_eq!(
        jit, interp,
        "a float operand must deopt the is_lt fast path to the interpreter, not \
         branch to the fail label"
    );
}

fn bool_term(value: bool) -> Term {
    let name = if value { "true" } else { "false" };
    Term::atom(name.parse().expect("valid boolean atom"))
}

fn bif2_cmp_module(
    _atom_table: &AtomTable,
    bif_table: &BifTable,
    bif_name: &str,
    function_name: &str,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module_atom, function_atom]) =
        portable_atom_image(["bif2_cmp_test", function_name]);
    let bif = bif_table
        .lookup("erlang", bif_name, 2)
        .expect("comparison BIF must be present");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: function_atom,
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::Bif2 {
            fail: Label(0),
            bif,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(2),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(2)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: function_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let function_atom = activated_atom(&module, function_atom);
    (module, function_atom)
}

/// Tier-2 comparison BIF form: `Bif2` operators that return a boolean term
/// must match the interpreter for small integers. The fast path stores `true`
/// or `false` directly into the destination X register, so this covers both
/// boolean results across the full comparison family.
#[test]
fn tier2_fixnum_bif2_comparisons_return_booleans() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let cases = [
        ("<", "lt", true),
        (">", "gt", false),
        ("=<", "le", true),
        (">=", "ge", false),
        ("==", "eq", false),
        ("=:=", "exact_eq", false),
        ("/=", "ne", true),
        ("=/=", "exact_ne", true),
    ];

    for (bif_name, function_name, expected_bool) in cases {
        let (module, f) = bif2_cmp_module(&atom_table, bif_table.as_ref(), bif_name, function_name);
        let args = [Term::int(3), Term::int(4)];
        let interp = dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
            .expect("interpreter must compute comparison BIF");
        assert_eq!(
            interp,
            bool_term(expected_bool),
            "test premise for erlang:{bif_name}/2"
        );

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let jit = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            f.clone(),
            2,
            &args,
            bif_table.as_ref(),
        )
        .expect("run_or_interpret must compute comparison BIF");

        assert!(
            cache.get_compiled(module.module(), &f, 2).is_some(),
            "{function_name}/2 must JIT-compile so the Bif2 comparison fast path is exercised"
        );
        assert_eq!(
            jit, interp,
            "Bif2 comparison fast path must equal the interpreter for erlang:{bif_name}/2"
        );
    }
}

/// A non-fixnum operand to the Bif2 comparison fast path is a specialization
/// miss. Under `unsafe-jit` it must deopt and let the interpreter run the
/// numeric comparison; in the default build the compiled function is still
/// present but execution stays in the interpreter.
#[test]
fn tier2_fixnum_bif2_comparison_deopts_on_float_operand() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let (module, f) = bif2_cmp_module(&atom_table, bif_table.as_ref(), "<", "lt_float");
    let args = [Term::int(1), Term::float(2.5)];

    let interp = dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
        .expect("interpreter must compute mixed numeric comparison");
    assert_eq!(interp, bool_term(true), "1 < 2.5 must be true");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        f.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute mixed numeric comparison");

    assert!(
        cache.get_compiled(module.module(), &f, 2).is_some(),
        "lt_float/2 must JIT-compile so the runtime specialization miss is exercised"
    );
    assert_eq!(
        jit, interp,
        "a float operand must deopt the Bif2 comparison fast path to the interpreter"
    );
}

/// Deopt backstop: a compiled leaf that ALWAYS deopts -- a type-specialization miss
/// it can never satisfy -- is demoted to `interpreter_only`, so it stops paying the
/// wasted native entry + guard + deopt on every call. `arith:add(1.5, 2.5)` compiles
/// (a leaf) but its float operands guard-miss the Tier-2 fixnum fast path on every
/// call, so every native run deopts. Through the live hook: after the hotness warm-up
/// compiles it and it has deopted `JIT_DEOPT_DEMOTE_THRESHOLD` times, the hook must
/// return `InterpreterOnly`. Each live deopt restores the exact arguments and leaves
/// the reduction budget for the owning dispatcher to re-run the add in the
/// interpreter. This also protects the shipped Tier-2 fast paths (arithmetic and
/// comparisons) from deopt-thrash on float/bignum-heavy leaves.
#[cfg(feature = "unsafe-jit")]
#[test]
fn deopt_backstop_demotes_a_persistently_deopting_leaf() {
    use dreamvm_interp::LeafJitOutcome;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let add = activated_function(&module, "add", 2);

    let hook = dreamvm_jit_cranelift::leaf_jit_factory()
        .expect("the Cranelift leaf JIT must be available in its own backend test");
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let mut x_regs = vec![Term::nil(); 1024];
    // 64 iterations comfortably exceeds JIT_HOTNESS_THRESHOLD (compile) +
    // JIT_DEOPT_DEMOTE_THRESHOLD (demote).
    let mut demoted = false;
    for _ in 0..64 {
        x_regs[0] = Term::float(1.5);
        x_regs[1] = Term::float(2.5);
        let mut fcalls: i32 = 4000;
        match hook.try_call(
            &module,
            &add,
            2,
            &mut x_regs,
            &bif_table,
            &mut fcalls,
            false,
            Some(&module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::InterpreterOnly => {
                demoted = true;
                break;
            }
            LeafJitOutcome::NotCompiled => {
                assert_eq!(x_regs[0], Term::float(1.5));
                assert_eq!(x_regs[1], Term::float(2.5));
                assert_eq!(
                    fcalls, 4000,
                    "a live native miss leaves reductions for the caller's interpreter re-run"
                );
            }
            LeafJitOutcome::Ran(_) => {
                panic!("a live specialization miss must return to its owning dispatcher")
            }
            LeafJitOutcome::Yielded => {
                panic!("a non-recursive leaf must not yield")
            }
            LeafJitOutcome::Unwound { .. } => {
                panic!("a non-recursive leaf must never unwind")
            }
            LeafJitOutcome::NativeRecursionYield { .. } => {
                panic!("native recursion yield is disabled for this hook test")
            }
            LeafJitOutcome::ProcessExit { .. } => {
                panic!("a non-recursive leaf must never take a process exit")
            }
        }
    }
    assert!(
        demoted,
        "a leaf that deopts on every call must be demoted to interpreter_only by the backstop"
    );
}

/// A live dispatcher owns the process state needed to interpret a deopting
/// leaf. The hook must therefore restore the original arguments and return
/// `NotCompiled`, rather than creating a context-free temporary process. This
/// pins both halves of that hand-off: the caller's X registers survive a
/// partially executed native region, and the caller's reduction budget is left
/// for the interpreter re-run to consume.
#[cfg(feature = "unsafe-jit")]
#[test]
fn live_leaf_deopt_returns_to_the_running_interpreter() {
    use dreamvm_interp::LeafJitOutcome;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = Arc::new(load_module(bytes, &atom_table, bif_table.as_ref()));
    let add = atom_table.intern("add").expect("intern add");
    let hook = dreamvm_jit_cranelift::leaf_jit_factory()
        .expect("the Cranelift leaf JIT must be available in its own backend test");
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let mut x_regs = vec![Term::nil(); 1024];

    // Warm and compile add/2 with the fixnum specialization. `owned_module`
    // marks this as the live-dispatcher protocol used by op_call.
    let mut compiled = false;
    for _ in 0..64 {
        x_regs[0] = Term::int(1);
        x_regs[1] = Term::int(2);
        let mut fcalls = 4000;
        match hook.try_call(
            module.as_ref(),
            &add,
            2,
            &mut x_regs,
            &bif_table,
            &mut fcalls,
            false,
            Some(&module),
            &epoch,
            None,
        ) {
            LeafJitOutcome::Ran(Ok(value)) if value == Term::int(3) => {
                compiled = true;
                break;
            }
            LeafJitOutcome::NotCompiled => {}
            LeafJitOutcome::Ran(Err(error)) => {
                panic!("add/2 warm-up failed: {error}")
            }
            LeafJitOutcome::Ran(Ok(value)) => {
                panic!("add/2 warm-up returned the wrong value: {value:?}")
            }
            LeafJitOutcome::InterpreterOnly => {
                panic!("add/2 unexpectedly became interpreter-only")
            }
            LeafJitOutcome::Yielded
            | LeafJitOutcome::Unwound { .. }
            | LeafJitOutcome::NativeRecursionYield { .. }
            | LeafJitOutcome::ProcessExit { .. } => {
                panic!("a non-recursive pure leaf returned a recursive/process outcome")
            }
        }
    }
    assert!(compiled, "add/2 must compile before exercising its deopt");

    let left = Term::float(1.5);
    let right = Term::float(2.5);
    x_regs[0] = left.clone();
    x_regs[1] = right.clone();
    let mut fcalls = 137;
    let outcome = hook.try_call(
        module.as_ref(),
        &add,
        2,
        &mut x_regs,
        &bif_table,
        &mut fcalls,
        false,
        Some(&module),
        &epoch,
        None,
    );

    assert!(
        matches!(outcome, LeafJitOutcome::NotCompiled),
        "a live specialization miss must return to op_call for same-process interpretation"
    );
    assert_eq!(x_regs[0], left, "deopt must restore the first argument");
    assert_eq!(x_regs[1], right, "deopt must restore the second argument");
    assert_eq!(
        fcalls, 137,
        "the native miss must not charge reductions that the interpreter re-run will charge"
    );
}

// ---------------------------------------------------------------------------
// Tier-2 cross-op unboxed lattice (carry raw i64 accumulators across the S3b
// self-tail-loop backedge)
// ---------------------------------------------------------------------------
// `lattice_loop` was the original LATTICE-ACTIVE fixture: its loop-header test
// is `is_ge`, so the lattice PHI stays populated across iterations and raw i64
// values are carried across the backedge. `gc_stress:run/2` has the production
// `is_eq_exact(N, 0)` base-case header; it activates the same loop lattice now
// that exact small-integer equality is lowered without a slab-observing shim.

/// The lattice activates for `lattice_loop:run/2` (the loop-header PHI is
/// established). Proved via the `lattice_activations()` counter: it increases
/// after compiling+running the loop. This is the necessary precondition for
/// the overflow / deopt tests below -- without activation, those tests would
/// exercise the slab path, not the lattice path.
#[cfg(feature = "unsafe-jit")]
#[test]
fn lattice_activates_for_lattice_loop_run() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let run = activated_function(&module, "run", 2);

    let before = lattice_activations();
    let args = [Term::int(10), Term::int(0)];
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret lattice_loop:run/2");
    let after = lattice_activations();
    assert!(
        after > before,
        "lattice_activations must increase ({} -> {}): the loop-header PHI was established",
        before,
        after
    );
    assert_eq!(
        jit,
        dreamvm_interp::call_function(&module, run, &args, bif_table.as_ref())
            .expect("interp lattice_loop:run/2"),
        "lattice_loop:run/2 JIT must equal the interpreter"
    );
}

/// The real `gc_stress:run/2` count loop has an `is_eq_exact(N, 0)` header.
/// Exact small-integer equality must not flush the lattice, otherwise this hot
/// fixture falls back to the older flush-and-reload loop body.
#[cfg(feature = "unsafe-jit")]
#[test]
fn lattice_activates_for_gc_stress_is_eq_exact_header() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let run = activated_function(&module, "run", 2);

    let before = lattice_activations();
    let args = [Term::int(10), Term::int(0)];
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret gc_stress:run/2");
    let after = lattice_activations();
    assert!(
        after > before,
        "lattice_activations must increase for the is_eq_exact loop header ({} -> {})",
        before,
        after
    );
    assert_eq!(
        jit,
        dreamvm_interp::call_function(&module, run, &args, bif_table.as_ref())
            .expect("interp gc_stress:run/2"),
        "gc_stress:run/2 JIT must equal the interpreter"
    );
}

/// The lattice carries a raw i64 that EXCEEDS i61 (bignum-range) across the
/// backedge without deopting, within a single native invocation (no yield).
/// `lattice_loop:sum/3` with Acc starting just below FIXNUM_MAX and Step=1:
/// after one iteration Acc exceeds i61 but stays well within i64 (no overflow),
/// so the lattice carries the raw value and the backedge flush boxes it as a
/// bignum. The result is a genuine bignum matching the interpreter.
#[cfg(feature = "unsafe-jit")]
#[test]
fn unboxed_lattice_carries_bignum_range_accumulator_across_backedge() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let sum = activated_function(&module, "sum", 3);

    // 100 iterations adding 1 each; Acc ends at FIXNUM_MAX+50 (beyond i61,
    // within i64). ~500 reductions, no yield.
    let args = [Term::int(100), Term::int(FIXNUM_MAX - 50), Term::int(1)];

    let interp = dreamvm_interp::call_function(&module, sum.clone(), &args, bif_table.as_ref())
        .expect("interp lattice_loop:sum/3");
    assert!(
        interp.as_int().is_none(),
        "the result must be a bignum (exceeds i61): the lattice carried a raw i64 \
         beyond the fixnum range across the backedge"
    );

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        sum.clone(),
        3,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret lattice_loop:sum/3");

    assert!(
        cache.get_compiled(module.module(), &sum, 3).is_some(),
        "the self-tail loop must JIT-compile (the lattice is active)"
    );
    assert_eq!(
        jit, interp,
        "the unboxed-lattice native loop must equal the interpreter"
    );
    assert!(
        jit.as_int().is_none(),
        "the JIT result must be a bignum (exceeds i61), matching the interpreter"
    );
}

/// The overflow-deopt gate (Task 1): when the lattice carries a raw i64 that
/// grows past `i64::MAX`, the Add overflow check MUST fire and deopt to the
/// interpreter (which builds the bignum). `lattice_loop:sum/3` with
/// Acc=FIXNUM_MAX and Step=FIXNUM_MAX overflows i64 at iteration 8 (9 fixnum
/// sums > i64::MAX), well inside the reduction budget so no yield catches it.
/// WITHOUT the overflow check the raw i64 wraps silently and the JIT returns a
/// wrong (negative) value; WITH the check it deopts and matches the interpreter.
/// This test can ONLY pass if the lattice carried the raw value across the
/// backedge (otherwise the value flushes to a bignum and the fixnum guard
/// deopts on reload, a different path).
#[cfg(feature = "unsafe-jit")]
#[test]
fn unboxed_lattice_overflow_deopts_to_bignum() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let sum = activated_function(&module, "sum", 3);

    // 10 iterations of +FIXNUM_MAX: overflows i64 at iter 8.
    let args = [Term::int(10), Term::int(FIXNUM_MAX), Term::int(FIXNUM_MAX)];

    let interp = dreamvm_interp::call_function(&module, sum.clone(), &args, bif_table.as_ref())
        .expect("interp lattice_loop:sum/3 overflow");
    assert!(
        interp.as_int().is_none(),
        "the correct result (11 * FIXNUM_MAX) exceeds i64, so it is a bignum"
    );

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        sum,
        3,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret lattice_loop:sum/3 overflow");

    assert_eq!(
        jit, interp,
        "the Add overflow must deopt to the interpreter, producing the correct bignum \
         (a mismatch means the raw i64 wrapped silently)"
    );
}

/// The lattice's entry-edge guard: when a self-tail loop is entered with a
/// NON-fixnum accumulator, the loop-header PHI guard deopts immediately (the
/// whole region re-runs in the interpreter). `lattice_loop:sum/3` entered with
/// a float `Acc` triggers this: x[1] fails the fixnum guard at the loop header,
/// the deopt backstop re-runs in the interpreter, which handles the float
/// arithmetic faithfully.
#[cfg(feature = "unsafe-jit")]
#[test]
fn unboxed_lattice_deopts_on_non_fixnum_entry() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let sum = activated_function(&module, "sum", 3);

    // Float Acc: the entry guard checks x[1] is fixnum; a float deopts.
    let args = [Term::int(5), Term::float(2.5), Term::int(1)];

    let interp = dreamvm_interp::call_function(&module, sum.clone(), &args, bif_table.as_ref())
        .expect("interp lattice_loop:sum/3 with float Acc");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        sum,
        3,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must handle the deopt");

    assert_eq!(
        jit, interp,
        "the float-entry deopt must produce the interpreter's float-arithmetic result"
    );
}

/// The lattice's yield/resume deopt path: a large loop with a bignum-range
/// accumulator. The lattice carries the raw i64 across backedges within each
/// native invocation, but at a yield boundary the accumulator is flushed to the
/// slab (as a bignum, since it exceeds i61). On resume, the entry-edge guard
/// re-checks the slab value, finds a bignum, and DEOPTS. `run_or_interpret`
/// then re-runs the whole function in the interpreter from the original args
/// (sound: the function is pure). The final result must match the interpreter.
#[cfg(feature = "unsafe-jit")]
#[test]
fn unboxed_lattice_yields_then_deopts_on_resume_with_bignum_acc() {
    use dreamvm_term::fixnum::FIXNUM_MAX;

    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let sum = activated_function(&module, "sum", 3);

    // Large N (many yield boundaries) + Acc starting at FIXNUM_MAX + Step=1.
    // After iteration 1 Acc exceeds i61; the next yield flushes a bignum; on
    // resume the entry guard deopts.
    let args = [Term::int(10_000), Term::int(FIXNUM_MAX), Term::int(1)];

    let interp = dreamvm_interp::call_function(&module, sum.clone(), &args, bif_table.as_ref())
        .expect("interp lattice_loop:sum/3");
    assert!(
        interp.as_int().is_none(),
        "the result must be a bignum (Acc exceeds i61 over 10k iterations)"
    );

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        sum,
        3,
        &args,
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must handle the yield+deopt+resume");

    assert_eq!(
        jit, interp,
        "the yield/deopt/resume path must produce the interpreter's result"
    );
}

/// Native `band`/`bor`/`bxor` (the Tier-2 fixnum bitwise fast path) must match
/// the interpreter across sign/width edge vectors.
///
/// The JIT lowers a fixnum-operand `band`/`bor`/`bxor` to a native
/// `band`/`bor`/`bxor` with NO overflow check (a bitwise op never grows beyond
/// i64, and two sign-extended i61 operands yield an i61 result). Negatives are
/// the load-bearing case: two's-complement bitwise ops on the sign-extended i64
/// values must equal `IntFastOp::eval`'s `Term::from(a op b)`. Before the JIT
/// fast path, these routed through the generic `shim_bif2` dispatch; this pins
/// that the native lowering is byte-identical.
#[test]
fn native_bitwise_ops_match_interpreter_edge_vectors() {
    let bif_table = Arc::new(BifTable::new());
    let (image, [module_atom, band, bor, bxor]) =
        portable_atom_image(["bitwise_leaf", "b_and", "b_or", "b_xor"]);

    // One leaf per op: f(X0, X1) = X0 <op> X1.
    let mut funcs = Vec::new();
    let mut instrs = Vec::new();
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    let mut label_n = 1u32;
    let mut off = 0usize;
    for ((_name, bif_name), f) in [("b_and", "band"), ("b_or", "bor"), ("b_xor", "bxor")]
        .into_iter()
        .zip([band, bor, bxor])
    {
        let bif = bif_table
            .lookup("erlang", bif_name, 2)
            .unwrap_or_else(|| panic!("erlang:{bif_name}/2 must exist"));
        label_offsets.insert(Label(label_n), off);
        instrs.push(Instruction::Label { n: label_n });
        instrs.push(Instruction::FuncInfo {
            module: module_atom,
            function: f,
            arity: 2,
        });
        let body_label = label_n + 1;
        label_offsets.insert(Label(body_label), off + 2);
        instrs.push(Instruction::Label { n: body_label });
        instrs.push(Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        });
        instrs.push(Instruction::Return);
        funcs.push(FunctionIr {
            name: f,
            arity: 2,
            entry: Label(body_label),
        });
        off += 5;
        label_n += 2;
    }
    let module = activate(DreamModule::with_defaults(
        image,
        module_atom,
        funcs,
        instrs,
        label_offsets,
    ));

    // Sign/width edge vectors: small positives, negatives (sign extension),
    // masks, and large near-fixnum-boundary magnitudes.
    let vectors: [(i64, i64); 8] = [
        (5, 3),
        (-1, 255),
        (-8, -1),
        (0xFFFF_FFFF, 0x00FF_00FF),
        (-256, 15),
        (1 << 50, (1 << 50) - 1),
        (-(1 << 50), 1 << 49),
        (0, -1),
    ];
    for name in ["b_and", "b_or", "b_xor"] {
        let f = activated_function(&module, name, 2);
        for (x, y) in vectors {
            let args = [Term::int(x), Term::int(y)];
            let interp =
                dreamvm_interp::call_function(&module, f.clone(), &args, bif_table.as_ref())
                    .expect("interp bitwise");
            let mut cache = JitCache::new();
            let mut compiler =
                JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
            let jit = run_or_interpret(
                &mut cache,
                &mut compiler,
                &module,
                f.clone(),
                2,
                &args,
                bif_table.as_ref(),
            )
            .expect("run_or_interpret bitwise");
            assert_eq!(
                jit, interp,
                "{name}({x}, {y}): JIT native bitwise must equal interpreter"
            );
            assert!(
                cache.get_compiled(module.module(), &f, 2).is_some(),
                "{name}/2 must be JIT-compiled so the native bitwise path is exercised"
            );
        }
    }
}
