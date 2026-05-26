//! `dreamvm-ir`: DREAM's internal representation (fixed-size).
//!
//! # What this crate is
//!
//! The IR lowering layer for DREAM. Accepts a [`dreamvm_loader::ModuleRepr`]
//! (already decoded by `erly-beam-disasm`) and lowers it into a typed,
//! fixed-size [`DreamModule`] ready for `dreamvm-interp` to execute.
//!
//! Each [`Instruction`] variant carries its operands as typed fields rather
//! than a variable-length operand list. This costs memory relative to a
//! compact encoding but eliminates secondary dispatch in the interpreter's
//! match arms.
//!
//! # Sans-io
//!
//! Pure data transformation. No `async`, no I/O, no `tokio`. Per ADR 0002,
//! IR/bytecode tier.
//!
//! # Layer
//!
//! Layer 6. Depends on layer-4 crates (`dreamvm-loader`, `dreamvm-term`)
//! and erly foundation crates.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod lower;

pub use lower::lower;

use std::collections::HashMap;

use dreamvm_term::{AtomIndex, BifRef, Repr, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Register
// ---------------------------------------------------------------------------

/// A typed register reference.
///
/// BEAM programs use X-registers for argument passing and Y-registers for
/// stack-frame (callee-saved) slots. The interpreter allocates the register
/// file; this type is purely a key into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Register {
    /// X-register at the given index (argument / result / temporaries).
    X(u16),
    /// Y-register at the given index (stack-frame locals, allocate/deallocate).
    Y(u16),
}

// ---------------------------------------------------------------------------
// Label
// ---------------------------------------------------------------------------

/// A typed jump-target label.
///
/// Labels appear in the flat instruction stream as `Instruction::Label` markers.
/// `DreamModule::label_offsets` maps each `Label` to its offset in the flat
/// `instructions` vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label(pub u32);

impl Label {
    /// The sentinel "no-fail" label. Appears as the `fail` operand of
    /// BIF-family instructions that are not guarded (i.e. they trap on
    /// arithmetic error rather than branching to an error handler).
    pub const NO_FAIL: Label = Label(0);
}

// ---------------------------------------------------------------------------
// Operand
// ---------------------------------------------------------------------------

/// An IR source operand: a resolved literal `Term` or a register reference.
///
/// Operands appear as arguments to `Instruction` variants where the source
/// may come from either a register or an immediate value.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// A literal `Term` value resolved at lowering time.
    ///
    /// Produced from `Atom`, `Integer`, `Literal`, `Nil`, and `Char`
    /// operands in the raw disassembly.
    Literal(Term),
    /// A register reference (X or Y).
    Register(Register),
}

// ---------------------------------------------------------------------------
// ExtFunc
// ---------------------------------------------------------------------------

/// A fully-resolved external call target.
///
/// Produced from `erly_beam_disasm::Operand::ExtFunc` during lowering. The
/// module and function atoms are interned through the [`AtomLowerer`] at
/// lowering time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtFunc {
    /// Module atom.
    pub module: AtomIndex,
    /// Function name atom.
    pub function: AtomIndex,
    /// Function arity.
    pub arity: u32,
}

// ---------------------------------------------------------------------------
// Instruction
// ---------------------------------------------------------------------------

/// DREAM's IR instruction. Fixed-size per variant.
///
/// Each variant carries exactly the operands its semantics require as typed
/// Rust fields. There is no secondary dispatch on an operand list; the
/// interpreter's match arms see the final typed values directly.
///
/// v0.1 covers the opcodes required for the five fixture modules (factorial,
/// arith, compare, guards, exceptions). Unsupported opcodes surface as
/// [`IrError::UnsupportedOpcode`] at lowering time.
#[derive(Debug, Clone, PartialEq)]
pub enum Instruction {
    /// `func_info {module, function, arity}` -- function header marker.
    FuncInfo {
        /// The module atom.
        module: AtomIndex,
        /// The function name atom.
        function: AtomIndex,
        /// The function arity.
        arity: u32,
    },

    /// `label {n}` -- bytecode label marker.
    ///
    /// Present in the flat instruction stream so that `DreamModule::label_offsets`
    /// can be built in one forward pass. The interpreter skips these.
    Label {
        /// The label number.
        n: u32,
    },

    /// `line {index}` -- source location hint. Carried raw; no effect at v0.1.
    Line {
        /// Raw index into the module's line table.
        index: u32,
    },

    /// `move {src, dst}` -- copy `src` into destination register `dst`.
    Move {
        /// Source operand.
        src: Operand,
        /// Destination register.
        dst: Register,
    },

    /// `allocate {stack_need, live}` -- allocate a stack frame.
    ///
    /// Also handles `allocate_zero` (deprecated; same semantics at IR level).
    Allocate {
        /// Number of Y-register slots to allocate.
        stack_need: u16,
        /// Number of live X-registers at the call site.
        live: u16,
    },

    /// `deallocate {n}` -- release the top `n` Y-register slots.
    Deallocate {
        /// Number of Y-register slots to release.
        n: u16,
    },

    /// `return` -- return from the current function.
    ///
    /// The return value is in X(0) by BEAM convention.
    Return,

    /// `call {arity, label}` -- non-tail call to a local function.
    Call {
        /// Number of argument registers.
        arity: u32,
        /// Entry label of the callee.
        label: Label,
    },

    /// `call_only {arity, label}` -- tail call to a local function.
    ///
    /// Also handles `call_last` (which additionally carries a `deallocate`
    /// operand; we emit a separate `Deallocate` then this).
    CallOnly {
        /// Number of argument registers.
        arity: u32,
        /// Entry label of the callee.
        label: Label,
    },

    /// `call_ext {arity, dest}` -- non-tail call to an external function.
    CallExt {
        /// Number of argument registers.
        arity: u32,
        /// Resolved external call target.
        dest: ExtFunc,
    },

    /// `call_ext_only {arity, dest}` -- tail call to an external function.
    ///
    /// Also handles `call_ext_last`.
    CallExtOnly {
        /// Number of argument registers.
        arity: u32,
        /// Resolved external call target.
        dest: ExtFunc,
    },

    /// `is_eq_exact {fail, a, b}` -- exact-equality guard.
    ///
    /// Branches to `fail` if `a != b` under BEAM's `=:=` semantics.
    IsEqExact {
        /// Branch target on failure.
        fail: Label,
        /// Left operand.
        a: Operand,
        /// Right operand.
        b: Operand,
    },

    /// `is_ge {fail, a, b}` -- greater-or-equal guard.
    ///
    /// Branches to `fail` if `a < b` (BEAM term order).
    IsGe {
        /// Branch target on failure.
        fail: Label,
        /// Left operand.
        a: Operand,
        /// Right operand.
        b: Operand,
    },

    /// `is_integer {fail, src}` -- integer type-test guard.
    ///
    /// Branches to `fail` if `src` is not an integer.
    IsInteger {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_atom {fail, src}` -- atom type-test guard.
    ///
    /// Branches to `fail` if `src` is not an atom.
    IsAtom {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `gc_bif2 {fail, live, bif, a, b, dst}` -- 2-argument GC-safe BIF call.
    ///
    /// Invokes the BIF identified by `bif` with arguments `a` and `b`, writing
    /// the result to `dst`. On arithmetic error, branches to `fail` unless
    /// `fail == Label::NO_FAIL`, in which case the error propagates as an
    /// exception.
    GcBif2 {
        /// Branch target on BIF failure (0 = no-fail / exception).
        fail: Label,
        /// Number of live X-registers at this point (for GC root scanning).
        live: u32,
        /// The BIF to invoke.
        bif: BifRef,
        /// First argument.
        a: Operand,
        /// Second argument.
        b: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `gc_bif1 {fail, live, bif, a, dst}` -- 1-argument GC-safe BIF call.
    GcBif1 {
        /// Branch target on BIF failure (0 = no-fail / exception).
        fail: Label,
        /// Number of live X-registers at this point (for GC root scanning).
        live: u32,
        /// The BIF to invoke.
        bif: BifRef,
        /// The argument.
        a: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `bif2 {fail, bif, a, b, dst}` -- non-GC 2-argument BIF call.
    ///
    /// Older BIF call form (no live-register count). Semantics identical to
    /// `gc_bif2` minus the GC hint.
    Bif2 {
        /// Branch target on BIF failure.
        fail: Label,
        /// The BIF to invoke.
        bif: BifRef,
        /// First argument.
        a: Operand,
        /// Second argument.
        b: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `bif1 {fail, bif, a, dst}` -- non-GC 1-argument BIF call.
    Bif1 {
        /// Branch target on BIF failure.
        fail: Label,
        /// The BIF to invoke.
        bif: BifRef,
        /// The argument.
        a: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `select_val {src, fail, cases}` -- multi-way branch on `src`.
    ///
    /// Each `(Term, Label)` pair in `cases` provides one branch target.
    /// Falls through to `fail` if no case matches.
    SelectVal {
        /// The value to dispatch on.
        src: Operand,
        /// Default (no-match) branch target.
        fail: Label,
        /// The case table: (value, label) pairs.
        cases: Vec<(Term, Label)>,
    },
}

// ---------------------------------------------------------------------------
// DreamModule
// ---------------------------------------------------------------------------

/// The post-lowering in-memory module.
///
/// Produced by [`lower`]. Contains all instructions in code order plus
/// the metadata the interpreter needs for label resolution and function
/// dispatch.
#[derive(Debug, Clone)]
pub struct DreamModule {
    /// Module name (interned at lowering time).
    pub name: AtomIndex,
    /// Per-function metadata in code order.
    pub functions: Vec<FunctionIr>,
    /// Flat instruction vector: all instructions from all functions,
    /// concatenated in code order.
    pub instructions: Vec<Instruction>,
    /// Maps `Label` values to offsets in `instructions`.
    ///
    /// Built during lowering. The interpreter uses this table for `jump`,
    /// guard failure branches, and `call`/`call_only` dispatch.
    pub label_offsets: HashMap<Label, usize>,
}

// ---------------------------------------------------------------------------
// FunctionIr
// ---------------------------------------------------------------------------

/// Per-function metadata for the lowered IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionIr {
    /// Function name atom.
    pub name: AtomIndex,
    /// Function arity.
    pub arity: u32,
    /// The label that marks this function's entry point.
    pub entry: Label,
}

// ---------------------------------------------------------------------------
// AtomLowerer
// ---------------------------------------------------------------------------

/// Trait for interning atoms encountered during IR lowering.
///
/// Implementors convert an `erly_symbols::Atom` reference into a DREAM
/// `AtomIndex`. The canonical implementor is `dreamvm_atom_table::AtomTable`
/// (via a wrapper); see the `[dev-dependencies]` section of this crate for
/// the test-time adapter.
///
/// The lowering pass calls this for every atom operand it encounters.
/// Implementations must be pure and deterministic: the same `Atom` always
/// produces the same `AtomIndex` within a single VM instance.
pub trait AtomLowerer {
    /// Intern `atom` and return its in-VM `AtomIndex`.
    ///
    /// This function must not fail for valid atom names. Implementations
    /// that can fail (e.g. due to table capacity) should panic or
    /// propagate via an infallible wrapper -- the lowering pass has no
    /// provision for atom-table errors.
    fn lower_atom(&self, atom: &Atom) -> AtomIndex;
}

// Re-export BifResolver from dreamvm-term so callers only need to import
// from dreamvm-ir.
pub use dreamvm_term::BifResolver;

// ---------------------------------------------------------------------------
// IrError
// ---------------------------------------------------------------------------

/// Errors produced during IR lowering.
#[derive(Debug, thiserror::Error)]
pub enum IrError {
    /// An opcode not supported in v0.1 was encountered.
    #[error("unsupported opcode in v0.1: {0:?}")]
    UnsupportedOpcode(erly_beam_disasm::Opcode),

    /// An operand had the wrong shape for its opcode.
    #[error("operand shape mismatch for opcode {opcode:?}: {reason}")]
    OperandMismatch {
        /// The opcode whose operands were malformed.
        opcode: erly_beam_disasm::Opcode,
        /// Human-readable description of what was wrong.
        reason: String,
    },

    /// The disassembler returned an error.
    #[error("disasm error: {0}")]
    Disasm(#[from] erly_beam_disasm::DisasmError),

    /// A BIF MFA was encountered at lowering time that the resolver did not
    /// recognise. The BIF is not in the registered set.
    #[error("unknown BIF {module:?}:{function:?}/{arity}")]
    UnknownBif {
        /// Interned module atom index.
        module: AtomIndex,
        /// Interned function atom index.
        function: AtomIndex,
        /// Function arity.
        arity: u32,
    },

    /// A label reference in an instruction points to a label that was not
    /// seen during the forward pass over the instruction stream.
    #[error("label {label} is out of range (not present in label_offsets)")]
    LabelOutOfRange {
        /// The offending label value.
        label: u32,
    },
}

// ---------------------------------------------------------------------------
// Term construction helpers (used by lower.rs)
// ---------------------------------------------------------------------------

/// Build a `Term::Nil` value.
pub(crate) fn term_nil() -> Term {
    Term(Repr::Nil)
}
