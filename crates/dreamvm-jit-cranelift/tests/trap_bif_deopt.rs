//! #208 -- a trapping BIF must never be served by JIT'd code.
//!
//! A BIF that returns `NativeOutcome::Trap` SUSPENDS the calling process until an
//! async future resolves (recv/send/accept/pg/io/dist). A JIT `bif`/`gc_bif`
//! shim cannot carry a `TrapFuture` across the C ABI, so only the INTERPRETER --
//! with its `InterpError::Trapped` suspend/resume machinery -- can serve one.
//!
//! The JIT keeps a `bif`/`gc_bif` opcode whose BIF may trap INTERPRETER-ONLY
//! (`unsupported_name` -> `BifTable::bif_may_trap`), so a trap is handled
//! identically to a pure-interpreter run. This is the same discipline the JIT
//! applies to the process-dictionary BIFs. (The `shim_bif1`/`shim_bif2` Trap arm
//! additionally DEGRADES a stray `Trap` to a deopt-to-interpreter rather than
//! panicking -- defense in depth; this test pins the primary compile-time guard.)
//!
//! `dreamvm_internal:connect_node/1` is a concrete, source-verified trapping BIF: it
//! enqueues a dial request and traps until the daemon answers.

use std::sync::Arc;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};

mod support;
use support::{activate, activated_atom, portable_atom_image};

macro_rules! lit {
    ($value:expr) => {
        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small($value)))
    };
}
use dreamvm_jit_cranelift::{JitCompiler, JitError};

/// A leaf whose body is a single `Bif1` calling `bif` on X0, then `Return`.
fn single_bif1_leaf(
    bif_ref: dreamvm_term::BifRef,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
) {
    let (image, [module_atom, func_atom]) = portable_atom_image(["trapmod", "callit"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Bif1 {
            fail: Label(0),
            bif: bif_ref,
            a: Operand::Register(Register::X(0)),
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
    let owner = activate(module);
    let function = activated_atom(&owner, func_atom);
    (owner, function)
}

#[test]
fn trapping_bif_is_rejected_and_stays_interpreter_only() {
    let bif = BifTable::new();

    let connect = bif
        .lookup("dreamvm_internal", "connect_node", 1)
        .expect("dreamvm_internal:connect_node/1 must be registered");
    assert!(
        bif.bif_may_trap(connect),
        "connect_node/1 must be classified as trapping"
    );

    let (module, func) = single_bif1_leaf(connect);
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    match compiler.compile_function(&module, func, 1) {
        Err(JitError::UnsupportedOpcode { name }) => assert_eq!(
            name, "Bif1-trap",
            "the trapping BIF must be the rejection reason"
        ),
        Err(other) => panic!("expected UnsupportedOpcode(Bif1-trap), got {other:?}"),
        Ok(_) => panic!("a leaf calling a trapping BIF must NOT JIT-compile"),
    }
}

#[test]
fn non_trapping_arith_bif_still_compiles() {
    // The reject must be SURGICAL: an ordinary (non-trapping) `bif`/`gc_bif` such
    // as `erlang:+/2` still JIT-compiles. Guards against `bif_may_trap`
    // over-matching and silently forcing arithmetic back to the interpreter.
    let bif = BifTable::new();
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");
    assert!(
        !bif.bif_may_trap(plus),
        "erlang:+/2 must NOT be classified as trapping"
    );

    let (image, [module_atom, func_atom]) = portable_atom_image(["okmod", "addone"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Bif2 {
            fail: Label(0),
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: lit!(1),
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

    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    compiler
        .compile_function(&module, func_atom, 1)
        .expect("a leaf calling erlang:+/2 must JIT-compile");
}
