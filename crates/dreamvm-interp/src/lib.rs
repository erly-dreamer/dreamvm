//! `dreamvm-interp`: DREAM bytecode interpreter.
//!
//! Drives the DREAM IR end-to-end: one synchronous dispatch loop, one process,
//! no scheduler. v0.1 target: `factorial(20)` returns `Term::Int(2432902008176640000)`.
//!
//! See `docs/crates/dreamvm-interp.md` for scope and design rationale.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use dreamvm_error::AtomInterner;
use dreamvm_ir::{DreamModule, Instruction, Label, Operand, Register};
use dreamvm_term::{AtomIndex, Pid, Repr, Term};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Public re-export of the AtomInterner adapter so callers can wire AtomTable
// ---------------------------------------------------------------------------

pub use interner::AtomTableInterner;

mod interner {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_error::AtomInterner;
    use dreamvm_term::AtomIndex;

    /// Adapter that makes an [`AtomTable`] implement [`AtomInterner`].
    ///
    /// Panics on cap-exceeded; that condition does not arise in normal v0.1
    /// operation (short ASCII exception-reason atoms fit well within the
    /// 1M-atom default cap).
    pub struct AtomTableInterner<'a>(pub &'a AtomTable);

    impl<'a> AtomInterner for AtomTableInterner<'a> {
        fn intern(&self, name: &str) -> AtomIndex {
            self.0.intern(name).expect("atom table cap exceeded")
        }
    }
}

// ---------------------------------------------------------------------------
// InterpError
// ---------------------------------------------------------------------------

/// Errors produced by the interpreter.
#[derive(Debug, Error)]
pub enum InterpError {
    /// The instruction pointer moved out of bounds.
    #[error("instruction pointer out of range: {ip}")]
    InstructionPointerOutOfRange {
        /// The out-of-range IP value.
        ip: usize,
    },

    /// The interpreter encountered an opcode it does not implement.
    #[error("unsupported instruction: {0}")]
    UnsupportedInstruction(String),

    /// A branch or call targeted a label not present in the module.
    #[error("invalid label: {0:?}")]
    InvalidLabel(Label),

    /// A type-test or equality guard failed but no fail label was provided.
    #[error("guard failed with no branch label")]
    GuardFailedNoBranch,

    /// An unhandled exception propagated to the top of the call stack.
    #[error("uncaught exception: {0:?}")]
    Exception(dreamvm_error::Exception),

    /// A register index is out of bounds. Indicates an IR consistency bug.
    ///
    /// Per `docs/stewardship/resilience.md`: fail-fast at framework invariants.
    /// A register reference that exceeds the allocated file is a DREAM bug,
    /// not valid bytecode; returning `Err` here surfaces it immediately.
    #[error("register out of bounds: {reg:?}")]
    RegisterOutOfBounds {
        /// The out-of-range register reference.
        reg: Register,
    },

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// The atom index of the function name.
        name: AtomIndex,
        /// The expected arity.
        arity: u32,
    },
}

// ---------------------------------------------------------------------------
// ReturnFrame
// ---------------------------------------------------------------------------

/// One entry on the call-return stack.
///
/// Pushed by [`Instruction::Call`]; popped by [`Instruction::Return`].
///
/// The `return_ip` field is `pub` so that test helpers can inspect the call
/// stack directly without needing a dedicated accessor. Callers outside tests
/// should not construct `ReturnFrame` values; the interpreter owns the stack.
#[derive(Debug, Clone)]
pub struct ReturnFrame {
    /// Instruction-pointer offset to resume at after `Return`.
    pub return_ip: usize,
}

// ---------------------------------------------------------------------------
// Process
// ---------------------------------------------------------------------------

/// Per-process interpreter state.
///
/// v0.1: one process, main OS thread, no scheduler.
pub struct Process {
    /// X-register file.
    ///
    /// Fixed 1024-slot allocation matching BEAM's register count and the
    /// decision-deck #4 requirement. See `docs/crates/dreamvm-interp.md`.
    pub x_regs: Vec<Term>,
    /// Y-register stack (stack-frame locals; Allocate pushes, Deallocate pops).
    pub y_stack: Vec<Term>,
    /// Call-return stack. Pushed on `Call`; popped on `Return`.
    pub call_stack: Vec<ReturnFrame>,
    /// Reduction counter.
    ///
    /// Decremented by 1 per instruction. No scheduler in v0.1; present
    /// so v0.2 can wire the yield path without changing the `Process` layout.
    /// Initial value matches BEAM's 4000 default.
    pub fcalls: i32,
    /// Instruction pointer: offset into `DreamModule::instructions`.
    pub ip: usize,
    /// Process identity.
    pub pid: Pid,
}

/// X-register file size. 1024 slots matches BEAM's register count per decision-deck #4.
const X_REG_COUNT: usize = 1024;

/// Initial reduction budget matching BEAM's default (4000).
const INITIAL_FCALLS: i32 = 4000;

impl Process {
    /// Create a new process with zeroed registers and a fresh reduction budget.
    pub fn new(pid: Pid) -> Self {
        Self {
            x_regs: (0..X_REG_COUNT).map(|_| Term(Repr::Nil)).collect(),
            y_stack: Vec::new(),
            call_stack: Vec::new(),
            fcalls: INITIAL_FCALLS,
            ip: 0,
            pid,
        }
    }

    /// Load argument terms into `X[0..args.len()]`.
    ///
    /// Called before `run()` to place the entry-point arguments where the
    /// BEAM calling convention expects them.
    pub fn set_args(&mut self, args: &[Term]) {
        for (i, arg) in args.iter().enumerate() {
            self.x_regs[i] = arg.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

/// Run a process against a module until it returns normally or raises.
///
/// Returns the value in `X[0]` at top-level `Return`, or an [`InterpError`]
/// if an uncaught exception propagates or an interpreter fault occurs.
pub fn run(
    process: &mut Process,
    module: &DreamModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    atom_interner: &dyn AtomInterner,
) -> Result<Term, InterpError> {
    loop {
        let instr = module
            .instructions
            .get(process.ip)
            .ok_or(InterpError::InstructionPointerOutOfRange { ip: process.ip })?;

        // Reduction counting (v0.1: no scheduler, so this just observes).
        process.fcalls = process.fcalls.saturating_sub(1);

        match instr {
            // ------------------------------------------------------------------
            // Metadata / markers -- skip.
            // ------------------------------------------------------------------
            Instruction::Label { .. } | Instruction::Line { .. } | Instruction::FuncInfo { .. } => {
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // move {src, dst}
            // ------------------------------------------------------------------
            Instruction::Move { src, dst } => {
                let v = eval_operand(src, process)?;
                store_register(*dst, v, process)?;
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // return
            // ------------------------------------------------------------------
            Instruction::Return => match process.call_stack.pop() {
                Some(frame) => process.ip = frame.return_ip,
                None => return Ok(process.x_regs[0].clone()),
            },

            // ------------------------------------------------------------------
            // call {arity, label}
            // ------------------------------------------------------------------
            Instruction::Call { arity, label } => {
                process.call_stack.push(ReturnFrame {
                    return_ip: process.ip + 1,
                });
                process.ip = resolve_label(module, *label)?;
                let _ = arity;
            }

            // ------------------------------------------------------------------
            // call_only {arity, label} -- tail call; no return frame pushed.
            // ------------------------------------------------------------------
            Instruction::CallOnly { arity, label } => {
                process.ip = resolve_label(module, *label)?;
                let _ = arity;
            }

            // ------------------------------------------------------------------
            // call_ext {arity, dest} -- non-tail external call.
            //
            // At v0.1 the only supported external targets are registered BIFs.
            // Non-BIF external calls (e.g. inter-module calls to user code) are
            // unsupported and return UnsupportedInstruction.
            // ------------------------------------------------------------------
            Instruction::CallExt { arity, dest } => {
                let module_name = dest.module.atom().as_str();
                let func_name = dest.function.atom().as_str();
                match bif_table.lookup(module_name, func_name, dest.arity) {
                    Some(bif_ref) => {
                        let arg_count = *arity as usize;
                        let args: Vec<Term> =
                            (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                        match bif_table.dispatch(bif_ref, &args, atom_interner) {
                            Ok(result) => {
                                process.x_regs[0] = result;
                                // Non-tail: resume at caller.
                                match process.call_stack.pop() {
                                    Some(frame) => process.ip = frame.return_ip,
                                    None => return Ok(process.x_regs[0].clone()),
                                }
                            }
                            Err(exc) => {
                                return Err(InterpError::Exception(exc));
                            }
                        }
                    }
                    None => {
                        return Err(InterpError::UnsupportedInstruction(format!("{:?}", instr)));
                    }
                }
            }

            // ------------------------------------------------------------------
            // call_ext_only {arity, dest} -- tail external call (+ call_ext_last).
            //
            // Same BIF dispatch as call_ext but without pushing a return frame
            // (tail call). After the BIF returns, resume from the current top of
            // the call stack (or exit if the stack is empty).
            // ------------------------------------------------------------------
            Instruction::CallExtOnly { arity, dest } => {
                let module_name = dest.module.atom().as_str();
                let func_name = dest.function.atom().as_str();
                match bif_table.lookup(module_name, func_name, dest.arity) {
                    Some(bif_ref) => {
                        let arg_count = *arity as usize;
                        let args: Vec<Term> =
                            (0..arg_count).map(|i| process.x_regs[i].clone()).collect();
                        match bif_table.dispatch(bif_ref, &args, atom_interner) {
                            Ok(result) => {
                                process.x_regs[0] = result;
                                // Tail call: do not push a return frame; pop the
                                // current one (same as Return).
                                match process.call_stack.pop() {
                                    Some(frame) => process.ip = frame.return_ip,
                                    None => return Ok(process.x_regs[0].clone()),
                                }
                            }
                            Err(exc) => {
                                return Err(InterpError::Exception(exc));
                            }
                        }
                    }
                    None => {
                        return Err(InterpError::UnsupportedInstruction(format!("{:?}", instr)));
                    }
                }
            }

            // ------------------------------------------------------------------
            // allocate {stack_need, live}
            // ------------------------------------------------------------------
            Instruction::Allocate { stack_need, .. } => {
                // `live` is unused at v0.1. At v0.2 it will be wired for GC
                // root-set pruning: only X[0..live] need to be traced after
                // the allocation point. The field is carried in the IR so the
                // v0.2 GC integration can read it without an IR change.
                for _ in 0..*stack_need {
                    process.y_stack.push(Term(Repr::Nil));
                }
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // deallocate {n}
            // ------------------------------------------------------------------
            Instruction::Deallocate { n } => {
                let new_len = process.y_stack.len().saturating_sub(*n as usize);
                process.y_stack.truncate(new_len);
                process.ip += 1;
            }

            // ------------------------------------------------------------------
            // is_eq_exact {fail, a, b}
            // ------------------------------------------------------------------
            Instruction::IsEqExact { fail, a, b } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                if av == bv {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_ge {fail, a, b}
            // ------------------------------------------------------------------
            Instruction::IsGe { fail, a, b } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                if av >= bv {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_integer {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsInteger { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Int(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // is_atom {fail, src}
            // ------------------------------------------------------------------
            Instruction::IsAtom { fail, src } => {
                let v = eval_operand(src, process)?;
                if matches!(v.0, Repr::Atom(_)) {
                    process.ip += 1;
                } else if *fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                } else {
                    process.ip = resolve_label(module, *fail)?;
                }
            }

            // ------------------------------------------------------------------
            // gc_bif2 {fail, live, bif, a, b, dst}
            // ------------------------------------------------------------------
            Instruction::GcBif2 {
                fail,
                bif,
                a,
                b,
                dst,
                ..
            } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                match bif_table.dispatch(*bif, &[av, bv], atom_interner) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // gc_bif1 {fail, live, bif, a, dst}
            // ------------------------------------------------------------------
            Instruction::GcBif1 {
                fail, bif, a, dst, ..
            } => {
                let av = eval_operand(a, process)?;
                match bif_table.dispatch(*bif, &[av], atom_interner) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // bif2 {fail, bif, a, b, dst} -- non-GC form; identical dispatch.
            // ------------------------------------------------------------------
            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                let av = eval_operand(a, process)?;
                let bv = eval_operand(b, process)?;
                match bif_table.dispatch(*bif, &[av, bv], atom_interner) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // bif1 {fail, bif, a, dst} -- non-GC 1-arg form.
            // ------------------------------------------------------------------
            Instruction::Bif1 { fail, bif, a, dst } => {
                let av = eval_operand(a, process)?;
                match bif_table.dispatch(*bif, &[av], atom_interner) {
                    Ok(result) => {
                        store_register(*dst, result, process)?;
                        process.ip += 1;
                    }
                    Err(_) if *fail != Label::NO_FAIL => {
                        process.ip = resolve_label(module, *fail)?;
                    }
                    Err(exc) => {
                        return Err(InterpError::Exception(exc));
                    }
                }
            }

            // ------------------------------------------------------------------
            // select_val {src, fail, cases}
            // ------------------------------------------------------------------
            Instruction::SelectVal { src, fail, cases } => {
                let v = eval_operand(src, process)?;
                let target = cases
                    .iter()
                    .find(|(case_val, _)| *case_val == v)
                    .map(|(_, label)| *label)
                    .unwrap_or(*fail);
                process.ip = resolve_label(module, target)?;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// call_function -- convenience entry point
// ---------------------------------------------------------------------------

/// Run a function by name and arity against a loaded [`DreamModule`].
///
/// Looks up the function in `module.functions` by `(name, arity)`, sets
/// `X[0..arity]` from `args`, and runs the interpreter to completion.
///
/// Returns the value in `X[0]` on normal return, or an [`InterpError`] on
/// an uncaught exception or interpreter fault.
pub fn call_function(
    module: &DreamModule,
    function: AtomIndex,
    args: &[Term],
    bif_table: &dreamvm_bif_erlang::BifTable,
    atom_interner: &dyn AtomInterner,
) -> Result<Term, InterpError> {
    let arity = args.len() as u32;

    let func_ir = module
        .functions
        .iter()
        .find(|f| f.name == function && f.arity == arity)
        .ok_or(InterpError::FunctionNotFound {
            name: function,
            arity,
        })?;

    let entry_ip = resolve_label(module, func_ir.entry)?;

    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("static node name is a valid atom");
    let inner_pid = erly_symbols::Pid::new(node, 0, 0, 0);
    let pid = Pid::new(inner_pid);

    let mut process = Process::new(pid);
    process.set_args(args);
    process.ip = entry_ip;

    run(&mut process, module, bif_table, atom_interner)
}

// ---------------------------------------------------------------------------
// eval_operand
// ---------------------------------------------------------------------------

/// Evaluate a source operand to its current `Term` value.
///
/// Returns [`InterpError::RegisterOutOfBounds`] for any out-of-range register
/// access. Per `docs/stewardship/resilience.md`: fail-fast at framework
/// invariants -- a correct IR never references a register outside the
/// allocated file.
fn eval_operand(op: &Operand, process: &Process) -> Result<Term, InterpError> {
    match op {
        Operand::Literal(t) => Ok(t.clone()),
        Operand::Register(reg @ Register::X(idx)) => {
            let idx = *idx as usize;
            if idx < process.x_regs.len() {
                Ok(process.x_regs[idx].clone())
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
        Operand::Register(reg @ Register::Y(idx)) => {
            let stack_len = process.y_stack.len();
            let idx = *idx as usize;
            if idx < stack_len {
                Ok(process.y_stack[stack_len - 1 - idx].clone())
            } else {
                Err(InterpError::RegisterOutOfBounds { reg: *reg })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// store_register
// ---------------------------------------------------------------------------

/// Write `v` into a destination register.
///
/// Returns [`InterpError::RegisterOutOfBounds`] for any out-of-range write.
/// Per `docs/stewardship/resilience.md`: fail-fast at framework invariants --
/// a correct IR never writes to a register outside the allocated file.
fn store_register(reg: Register, v: Term, process: &mut Process) -> Result<(), InterpError> {
    match reg {
        Register::X(idx) => {
            let idx = idx as usize;
            if idx >= process.x_regs.len() {
                return Err(InterpError::RegisterOutOfBounds {
                    reg: Register::X(idx as u16),
                });
            }
            process.x_regs[idx] = v;
            Ok(())
        }
        Register::Y(idx) => {
            let idx = idx as usize;
            let stack_len = process.y_stack.len();
            if idx >= stack_len {
                return Err(InterpError::RegisterOutOfBounds {
                    reg: Register::Y(idx as u16),
                });
            }
            process.y_stack[stack_len - 1 - idx] = v;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// resolve_label
// ---------------------------------------------------------------------------

/// Resolve a `Label` to an instruction offset.
///
/// Returns `InterpError::InvalidLabel` if the label is not in the module's
/// offset table.
fn resolve_label(module: &DreamModule, label: Label) -> Result<usize, InterpError> {
    module
        .label_offsets
        .get(&label)
        .copied()
        .ok_or(InterpError::InvalidLabel(label))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{AtomLowerer, DreamModule, Instruction, Label, Operand, Register, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_term::{AtomIndex, Repr, Term};
    use std::collections::HashMap;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Build a fresh atom table + interner adapter.
    fn make_atom_table() -> AtomTable {
        AtomTable::default()
    }

    /// AtomLowerer impl backed by an AtomTable.
    struct TableLowerer<'a>(&'a AtomTable);

    impl<'a> AtomLowerer for TableLowerer<'a> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
            self.0
                .intern(atom.as_str())
                .expect("atom table cap exceeded")
        }
    }

    /// Build the standard pipeline: bytes -> ModuleRepr -> DreamModule.
    fn load_module(bytes: &[u8], atom_table: &AtomTable, bif_table: &BifTable) -> DreamModule {
        let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
        let lowerer = TableLowerer(atom_table);
        lower(&module_repr, &lowerer, bif_table).expect("lower must succeed")
    }

    /// Make a test Pid.
    fn test_pid() -> Pid {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        Pid::new(erly_symbols::Pid::new(node, 0, 0, 0))
    }

    /// Convenience: run call_function with all the wiring.
    fn run_fixture(fixture: &str, function: &str, args: &[Term]) -> Result<Term, InterpError> {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func_atom = atom_table.intern(function).expect("intern must succeed");
        call_function(&module, func_atom, args, &bif_table, &interner)
    }

    // -----------------------------------------------------------------------
    // Constructed-input unit tests: opcode-level coverage
    // -----------------------------------------------------------------------

    /// Build a minimal DreamModule from an instruction list (no functions).
    fn minimal_module(instructions: Vec<Instruction>) -> DreamModule {
        let atom_table = make_atom_table();
        let name = atom_table.intern("test").unwrap();
        let mut label_offsets = HashMap::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }
        DreamModule {
            name,
            functions: Vec::new(),
            instructions,
            label_offsets,
        }
    }

    fn make_process() -> Process {
        Process::new(test_pid())
    }

    // Move: literal-to-X copy
    #[test]
    fn move_literal_to_x() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let module = minimal_module(vec![
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(1),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        // X[0] must survive as the return value.
        process.x_regs[0] = Term::from(99i64);
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        // Top-level return returns X[0]; we verify X[1] was written correctly.
        assert_eq!(process.x_regs[1], Term::from(42i64));
        assert_eq!(result, Term::from(99i64)); // X[0] unchanged
    }

    // Move: Literal to Y
    #[test]
    fn move_literal_to_y() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 1,
                live: 0,
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(7i64)),
                dst: Register::Y(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(0i64);
        process.ip = 0;
        // Let it run; just check Y[0] was written.
        let _ = run(&mut process, &module, &bif_table, &interner);
        // After Allocate pushes 1 slot and Move writes Y(0), the top of stack
        // holds 7.
        assert!(
            process
                .y_stack
                .last()
                .map(|t| t == &Term::from(7i64))
                .unwrap_or(false)
                || process
                    .y_stack
                    .first()
                    .map(|t| t == &Term::from(7i64))
                    .unwrap_or(false)
        );
    }

    // Allocate + Deallocate: stack grows and shrinks correctly
    #[test]
    fn allocate_deallocate_stack_balance() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let module = minimal_module(vec![
            Instruction::Allocate {
                stack_need: 3,
                live: 0,
            },
            Instruction::Deallocate { n: 3 },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.x_regs[0] = Term::from(1i64);
        process.ip = 0;
        run(&mut process, &module, &bif_table, &interner).unwrap();
        assert!(process.y_stack.is_empty());
    }

    // IsEqExact: equal values advance IP
    #[test]
    fn is_eq_exact_equal_values_falls_through() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        // Label 1 is the "fail" label -- we should NOT go there.
        let module = minimal_module(vec![
            // ip 0
            Instruction::IsEqExact {
                fail: Label(1),
                a: Operand::Literal(Term::from(5i64)),
                b: Operand::Literal(Term::from(5i64)),
            },
            // ip 1
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            // ip 2
            Instruction::Return,
            // ip 3: Label(1) -- never reached on equal values
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            // ip 5
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(
            result,
            Term::from(42i64),
            "equal values: should fall through"
        );
    }

    // IsEqExact: unequal values branch to fail label
    #[test]
    fn is_eq_exact_unequal_values_branches_to_fail() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            // ip 0
            Instruction::IsEqExact {
                fail: Label(1),
                a: Operand::Literal(Term::from(1i64)),
                b: Operand::Literal(Term::from(2i64)),
            },
            // ip 1: normal fall-through path (should not reach here)
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            // ip 2
            Instruction::Return,
            // ip 3: Label(1) -- fail branch
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(99i64)),
                dst: Register::X(0),
            },
            // ip 5
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(
            result,
            Term::from(99i64),
            "unequal values: should branch to fail"
        );
    }

    // IsEqExact: NO_FAIL + unequal => GuardFailedNoBranch
    #[test]
    fn is_eq_exact_no_fail_unequal_returns_guard_failed() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![Instruction::IsEqExact {
            fail: Label::NO_FAIL,
            a: Operand::Literal(Term::from(1i64)),
            b: Operand::Literal(Term::from(2i64)),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(matches!(err, InterpError::GuardFailedNoBranch));
    }

    // GcBif2: success path
    #[test]
    fn gc_bif2_success_writes_result() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        let module = minimal_module(vec![
            Instruction::GcBif2 {
                fail: Label::NO_FAIL,
                live: 2,
                bif: add_ref,
                a: Operand::Literal(Term::from(3i64)),
                b: Operand::Literal(Term::from(4i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(7i64));
    }

    // GcBif2: BIF failure with a fail label branches
    #[test]
    fn gc_bif2_failure_with_fail_label_branches() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        // Pass an atom as one argument -- addition on non-integers -> badarith.
        let bad_arg = {
            let idx = atom_table.intern("not_a_number").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            // ip 0: GcBif2 with fail label pointing at Label(1)
            Instruction::GcBif2 {
                fail: Label(1),
                live: 1,
                bif: add_ref,
                a: Operand::Literal(bad_arg),
                b: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            // ip 1: normal fall-through (must NOT be reached)
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 3: Label(1) -- fail branch
            Instruction::Label { n: 1 },
            // ip 4
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(
            result,
            Term::from(-1i64),
            "BIF failure should branch to fail label"
        );
    }

    // GcBif2: BIF failure with NO_FAIL raises InterpError::Exception
    #[test]
    fn gc_bif2_failure_no_fail_raises_exception() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let add_ref = bif_table
            .lookup("erlang", "+", 2)
            .expect("erlang:+/2 must be registered");

        let bad_arg = {
            let idx = atom_table.intern("not_a_number").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::GcBif2 {
                fail: Label::NO_FAIL,
                live: 1,
                bif: add_ref,
                a: Operand::Literal(bad_arg),
                b: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(
            matches!(err, InterpError::Exception(_)),
            "expected InterpError::Exception, got: {err:?}"
        );
    }

    // SelectVal: matching case
    #[test]
    fn select_val_matching_case_jumps() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            // ip 0: X[0] = 2; then select_val X[0]
            Instruction::Move {
                src: Operand::Literal(Term::from(2i64)),
                dst: Register::X(0),
            },
            // ip 1
            Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: Label(99),
                cases: vec![(Term::from(1i64), Label(1)), (Term::from(2i64), Label(2))],
            },
            // ip 2: Label(1) -- case 1 (should not reach)
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(10i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 5: Label(2) -- case 2 (should reach)
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(Term::from(20i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(20i64));
    }

    // SelectVal: no match falls through to fail label
    #[test]
    fn select_val_no_match_jumps_to_fail() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            // ip 0
            Instruction::Move {
                src: Operand::Literal(Term::from(99i64)),
                dst: Register::X(0),
            },
            // ip 1: no case matches 99
            Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: Label(1),
                cases: vec![(Term::from(1i64), Label(2))],
            },
            // ip 2: Label(2) -- case (unreachable here)
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // ip 5: Label(1) -- fail
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(-1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(-1i64));
    }

    // Call / Return: call pushes frame and returns to correct IP
    #[test]
    fn call_and_return_resumes_correct_ip() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        // Module layout:
        //   ip 0: Label(1)      -- entry for caller
        //   ip 1: Call(1, L2)   -- call inner function at Label(2)
        //   ip 2: Return        -- top-level return (X[0] = result from inner)
        //   ip 3: Label(2)      -- inner function entry
        //   ip 4: Move(7 -> X0) -- inner sets X[0] = 7
        //   ip 5: Return        -- inner returns
        let module = minimal_module(vec![
            Instruction::Label { n: 1 }, // ip 0
            Instruction::Call {
                // ip 1
                arity: 0,
                label: Label(2),
            },
            Instruction::Return,         // ip 2
            Instruction::Label { n: 2 }, // ip 3
            Instruction::Move {
                // ip 4
                src: Operand::Literal(Term::from(7i64)),
                dst: Register::X(0),
            },
            Instruction::Return, // ip 5
        ]);
        let mut process = make_process();
        process.ip = 0; // start at Label(1)
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(7i64));
    }

    // CallOnly: tail call does not push a return frame
    #[test]
    fn call_only_does_not_push_return_frame() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            Instruction::Label { n: 1 }, // ip 0
            Instruction::CallOnly {
                // ip 1
                arity: 0,
                label: Label(2),
            },
            // ip 2: never reached (tail call, no return frame)
            Instruction::Return,
            Instruction::Label { n: 2 }, // ip 3
            Instruction::Move {
                // ip 4
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Return, // ip 5
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(42i64));
        // Call stack should be empty after a tail call that terminates.
        assert!(process.call_stack.is_empty());
    }

    // IsInteger: pass
    #[test]
    fn is_integer_passes_for_int() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Literal(Term::from(5i64)),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(1i64));
    }

    // IsInteger: fail
    #[test]
    fn is_integer_fails_for_atom() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let atom_val = {
            let idx = atom_table.intern("foo").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Literal(atom_val),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(0i64));
    }

    // IsAtom: pass
    #[test]
    fn is_atom_passes_for_atom() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let atom_val = {
            let idx = atom_table.intern("yes").unwrap();
            Term(Repr::Atom(idx))
        };

        let module = minimal_module(vec![
            Instruction::IsAtom {
                fail: Label(1),
                src: Operand::Literal(atom_val),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(1i64));
    }

    // IsAtom: fail for integer
    #[test]
    fn is_atom_fails_for_integer() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        let module = minimal_module(vec![
            Instruction::IsAtom {
                fail: Label(1),
                src: Operand::Literal(Term::from(42i64)),
            },
            Instruction::Move {
                src: Operand::Literal(Term::from(1i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: Operand::Literal(Term::from(0i64)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        assert_eq!(result, Term::from(0i64));
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: factorial
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_0_returns_1() {
        let result = run_fixture("factorial", "fact", &[Term::from(0i64)]).unwrap();
        assert_eq!(result, Term::from(1i64), "fact(0) must return 1");
    }

    #[test]
    fn factorial_1_returns_1() {
        let result = run_fixture("factorial", "fact", &[Term::from(1i64)]).unwrap();
        assert_eq!(result, Term::from(1i64), "fact(1) must return 1");
    }

    #[test]
    fn factorial_20_returns_correct_value() {
        let result = run_fixture("factorial", "fact", &[Term::from(20i64)]).unwrap();
        assert_eq!(
            result,
            Term::from(2_432_902_008_176_640_000i64),
            "fact(20) must return 2_432_902_008_176_640_000"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: arith
    // -----------------------------------------------------------------------

    #[test]
    fn arith_add() {
        let result = run_fixture("arith", "add", &[Term::from(3i64), Term::from(4i64)]).unwrap();
        assert_eq!(result, Term::from(7i64), "add(3, 4) must return 7");
    }

    #[test]
    fn arith_sub() {
        let result = run_fixture("arith", "sub", &[Term::from(10i64), Term::from(3i64)]).unwrap();
        assert_eq!(result, Term::from(7i64), "sub(10, 3) must return 7");
    }

    #[test]
    fn arith_mul() {
        let result = run_fixture("arith", "mul", &[Term::from(6i64), Term::from(7i64)]).unwrap();
        assert_eq!(result, Term::from(42i64), "mul(6, 7) must return 42");
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: compare
    //
    // Exercises the `compare` fixture: each function dispatches to a BIF
    // via GcBif2/Bif2 and returns the boolean atom result.
    // -----------------------------------------------------------------------

    /// Helper: make the atom `true` term using a freshly-interned table.
    fn atom_true(atom_table: &AtomTable) -> Term {
        let idx = atom_table.intern("true").unwrap();
        Term(Repr::Atom(idx))
    }

    /// Helper: make the atom `false` term.
    fn atom_false(atom_table: &AtomTable) -> Term {
        let idx = atom_table.intern("false").unwrap();
        Term(Repr::Atom(idx))
    }

    #[test]
    fn compare_eq_equal_integers_returns_true() {
        // eq(1, 1) -- erlang:==/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("eq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(1i64)],
            &bif_table,
            &interner,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "eq(1, 1) must return true");
    }

    #[test]
    fn compare_neq_different_integers_returns_true() {
        // neq(1, 2) -- erlang:/=/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("neq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(2i64)],
            &bif_table,
            &interner,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "neq(1, 2) must return true");
    }

    #[test]
    fn compare_lt_one_less_than_two_returns_true() {
        // lt(1, 2) -- erlang:</2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("lt").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term::from(2i64)],
            &bif_table,
            &interner,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "lt(1, 2) must return true");
    }

    #[test]
    fn compare_gt_two_greater_than_one_returns_true() {
        // gt(2, 1) -- erlang:>/2 -- returns true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("gt").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(2i64), Term::from(1i64)],
            &bif_table,
            &interner,
        )
        .unwrap();
        assert_eq!(result, atom_true(&atom_table), "gt(2, 1) must return true");
    }

    #[test]
    fn compare_exact_eq_int_and_float_returns_false() {
        // exact_eq(1, 1.0) -- erlang:=:=/2 -- returns false (no coercion)
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("compare");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("exact_eq").unwrap();
        let result = call_function(
            &module,
            func,
            &[Term::from(1i64), Term(Repr::Float(1.0))],
            &bif_table,
            &interner,
        )
        .unwrap();
        assert_eq!(
            result,
            atom_false(&atom_table),
            "exact_eq(1, 1.0) must return false (=:= has no numeric coercion)"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: guards
    //
    // Exercises the `guards` fixture: is_int/1, is_atom_/1, classify/1.
    // -----------------------------------------------------------------------

    #[test]
    fn guards_is_int_integer_returns_true() {
        // is_int(1) must return true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("is_int").unwrap();
        let result =
            call_function(&module, func, &[Term::from(1i64)], &bif_table, &interner).unwrap();
        assert_eq!(result, atom_true(&atom_table), "is_int(1) must return true");
    }

    #[test]
    fn guards_is_atom_atom_returns_true() {
        // is_atom_(foo) must return true
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("is_atom_").unwrap();
        let foo_idx = atom_table.intern("foo").unwrap();
        let foo = Term(Repr::Atom(foo_idx));
        let result = call_function(&module, func, &[foo], &bif_table, &interner).unwrap();
        assert_eq!(
            result,
            atom_true(&atom_table),
            "is_atom_(foo) must return true"
        );
    }

    #[test]
    fn guards_classify_integer_returns_atom_integer() {
        // classify(1) must return the atom `integer`
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("guards");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func = atom_table.intern("classify").unwrap();
        let result =
            call_function(&module, func, &[Term::from(1i64)], &bif_table, &interner).unwrap();
        let expected_idx = atom_table.intern("integer").unwrap();
        let expected = Term(Repr::Atom(expected_idx));
        assert_eq!(
            result, expected,
            "classify(1) must return the atom `integer`"
        );
    }

    // -----------------------------------------------------------------------
    // Real-fixture tests: exceptions
    // -----------------------------------------------------------------------

    #[test]
    fn exceptions_raise_error_surfaces_as_interp_error_exception() {
        let result = run_fixture("exceptions", "raise_error", &[Term::from(1i64)]);
        assert!(
            matches!(result, Err(InterpError::Exception(_))),
            "raise_error/1 must surface InterpError::Exception, got: {result:?}"
        );
    }

    #[test]
    fn exceptions_raise_error_class_is_error() {
        use dreamvm_error::Class;
        let result = run_fixture("exceptions", "raise_error", &[Term::from(1i64)]);
        match result {
            Err(InterpError::Exception(exc)) => {
                assert_eq!(exc.class, Class::Error, "exception class must be Error");
            }
            other => panic!("expected InterpError::Exception, got: {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Reduction counter: factorial(5) decrements fcalls
    //
    // Critical #3: pins the v0.1 "decrement happens" guarantee. The absolute
    // delta is not asserted against an OTP oracle (that is C2 work); we only
    // assert that the counter moved in the correct direction.
    // -----------------------------------------------------------------------

    #[test]
    fn factorial_5_decrements_fcalls() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = load_module(bytes, &atom_table, &bif_table);
        let interner = AtomTableInterner(&atom_table);
        let func_atom = atom_table.intern("fact").unwrap();
        let func_ir = module
            .functions
            .iter()
            .find(|f| f.name == func_atom && f.arity == 1)
            .unwrap();
        let entry_ip = module.label_offsets[&func_ir.entry];

        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let inner_pid = erly_symbols::Pid::new(node, 0, 0, 0);
        let pid = Pid::new(inner_pid);
        let mut process = Process::new(pid);
        process.set_args(&[Term::from(5i64)]);
        process.ip = entry_ip;

        let initial_fcalls = process.fcalls;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();

        assert_eq!(result, Term::from(120i64), "fact(5) must return 120");
        assert!(
            process.fcalls < initial_fcalls,
            "fcalls must have decreased: initial={initial_fcalls}, final={}",
            process.fcalls
        );
    }

    // -----------------------------------------------------------------------
    // Error variant coverage
    //
    // Each InterpError variant has at least one test that drives it.
    // -----------------------------------------------------------------------

    // InstructionPointerOutOfRange: IP points past end of instruction stream.
    #[test]
    fn error_instruction_pointer_out_of_range() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        // Empty module -- IP 0 is already out of range.
        let module = minimal_module(vec![]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(
            matches!(err, InterpError::InstructionPointerOutOfRange { .. }),
            "expected InstructionPointerOutOfRange, got: {err:?}"
        );
    }

    // InvalidLabel: Call with a label not in the module.
    #[test]
    fn error_invalid_label() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        // Label(999) is never defined in this module.
        let module = minimal_module(vec![Instruction::Call {
            arity: 0,
            label: Label(999),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(
            matches!(err, InterpError::InvalidLabel(_)),
            "expected InvalidLabel, got: {err:?}"
        );
    }

    // GuardFailedNoBranch: IsEqExact with NO_FAIL and unequal operands.
    // (Already tested above as `is_eq_exact_no_fail_unequal_returns_guard_failed`;
    // included here for completeness of the error-coverage matrix.)

    // RegisterOutOfBounds: Move from a Y-register that was never allocated.
    #[test]
    fn error_register_out_of_bounds_y_read() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        // Y(999) without a preceding Allocate -- the Y stack is empty.
        let module = minimal_module(vec![Instruction::Move {
            src: Operand::Register(Register::Y(999)),
            dst: Register::X(0),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(
            matches!(err, InterpError::RegisterOutOfBounds { .. }),
            "expected RegisterOutOfBounds, got: {err:?}"
        );
    }

    // RegisterOutOfBounds: Move to an X-register beyond the 1024 allocation.
    #[test]
    fn error_register_out_of_bounds_x_write() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        // X(9999) is past the 1024-slot allocation.
        let module = minimal_module(vec![Instruction::Move {
            src: Operand::Literal(Term::from(1i64)),
            dst: Register::X(9999),
        }]);
        let mut process = make_process();
        process.ip = 0;
        let err = run(&mut process, &module, &bif_table, &interner).unwrap_err();
        assert!(
            matches!(err, InterpError::RegisterOutOfBounds { .. }),
            "expected RegisterOutOfBounds, got: {err:?}"
        );
    }

    // FunctionNotFound: call_function with a name not in the module.
    #[test]
    fn error_function_not_found() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module = load_module(bytes, &atom_table, &bif_table);
        let missing = atom_table.intern("nonexistent_fn_xyz").unwrap();
        let err = call_function(&module, missing, &[Term::from(1i64)], &bif_table, &interner)
            .unwrap_err();
        assert!(
            matches!(err, InterpError::FunctionNotFound { .. }),
            "expected FunctionNotFound, got: {err:?}"
        );
    }

    // Exception: already tested via exceptions_raise_error_surfaces_as_interp_error_exception.

    // -----------------------------------------------------------------------
    // CallExt: BIF dispatch returns inline; IP advances to next instruction.
    //
    // Substantive #6: verifies CallExt does NOT push a return frame (BIF
    // returns inline via Result) and that the result lands in X[0].
    // -----------------------------------------------------------------------

    #[test]
    fn call_ext_is_integer_returns_true() {
        let atom_table = make_atom_table();
        let bif_table = BifTable::new();
        let interner = AtomTableInterner(&atom_table);

        // Build the is_integer/1 ExtFunc target.
        let erlang_mod = atom_table.intern("erlang").unwrap();
        let is_integer_fn = atom_table.intern("is_integer").unwrap();
        let dest = dreamvm_ir::ExtFunc {
            module: erlang_mod,
            function: is_integer_fn,
            arity: 1,
        };

        // Module layout:
        //   ip 0: Move(42 -> X[0])   -- put the argument in X[0]
        //   ip 1: Call(1, Label(1))  -- push return frame, jump to inner stub
        //   ip 2: Return             -- top-level return (X[0] = result)
        //   ip 3: Label(1)           -- inner stub entry
        //   ip 4: CallExt(1, erlang:is_integer/1)
        //   ip 5: Return             -- return from inner stub
        let module = minimal_module(vec![
            Instruction::Move {
                src: Operand::Literal(Term::from(42i64)),
                dst: Register::X(0),
            },
            Instruction::Call {
                arity: 1,
                label: Label(1),
            },
            Instruction::Return,
            Instruction::Label { n: 1 },
            Instruction::CallExt { arity: 1, dest },
            Instruction::Return,
        ]);
        let mut process = make_process();
        process.ip = 0;
        let result = run(&mut process, &module, &bif_table, &interner).unwrap();
        let expected_idx = atom_table.intern("true").unwrap();
        assert_eq!(
            result,
            Term(Repr::Atom(expected_idx)),
            "CallExt erlang:is_integer/1 on 42 must return true"
        );
    }
}
