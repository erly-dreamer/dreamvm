//! Lower decoded BEAM bytecode into the typed instruction representation
//! DREAM's interpreter and JIT execute.
//!
//! [`lower`] takes a `dreamvm_loader::ModuleRepr` (already decoded by
//! `erly-beam-disasm`) and produces a [`DreamModule`] whose [`Instruction`]
//! stream carries each operand as a typed Rust field. There is no
//! variable-length operand vector to re-decode on the hot path.
//!
//! # Example
//!
//! ```
//! use dreamvm_ir::{
//!     DreamModule, FunctionIr, Instruction, Label, LabelOffsets,
//!     PortableModuleAtomImage,
//! };
//! use erly_symbols::Atom;
//!
//! let module_name = "m".parse::<Atom>().unwrap();
//! let function_name = "run".parse::<Atom>().unwrap();
//! let atom_image = PortableModuleAtomImage::new(vec![
//!     module_name.clone(),
//!     function_name.clone(),
//! ]).unwrap();
//! let name = atom_image.locus_of(&module_name).unwrap();
//! let func_name = atom_image.locus_of(&function_name).unwrap();
//! let entry = Label(1);
//! let mut label_offsets = LabelOffsets::new();
//! label_offsets.insert(entry, 0);
//! let module = DreamModule::with_defaults(
//!     atom_image,
//!     name,
//!     vec![FunctionIr { name: func_name, arity: 0, entry }],
//!     vec![Instruction::Label { n: 1 }, Instruction::Return],
//!     label_offsets,
//! );
//! assert_eq!(module.instructions.len(), 2);
//! ```
//!
//! Most callers do not build modules by hand: [`lower`] is the production
//! path, driven by `dreamvm-loader` and the code server.
//!
//! # Main types
//!
//! - [`DreamModule`] is the lowered module: a flat instruction vector, a dense
//!   [`LabelOffsets`] table, reflection metadata, and source-line mapping.
//! - [`Instruction`] is the fixed-width instruction enum; one variant per
//!   supported BEAM opcode. Its register visitors, [`Instruction::flow`], and
//!   [`Instruction::visit_label_targets`] expose allocation-free semantic
//!   facts for compiler consumers.
//! - [`Operand`], [`Register`], [`Label`], and [`FReg`] name instruction
//!   sources and targets.
//! - [`DreamModule::function_instruction_ranges`] provides canonical
//!   executable slices in function-definition order.
//! - [`FunctionFacts`] owns source-attributed CFG, access, effect, and
//!   liveness inputs. [`CompilerExecutionIr`] projects those facts into the
//!   preliminary backend-neutral node, action, and statepoint vocabulary used
//!   for shared AOT/JIT planning.
//! - [`lower`] is the `ModuleRepr` to `DreamModule` transformation.
//! - [`RelocatableCodecError`] and the `encode_relocatable_module` /
//!   `decode_relocatable_module` pair form a versioned artifact boundary for
//!   pre-compiled module images.
//!
//! # Related crates
//!
//! `dreamvm-loader` produces the `ModuleRepr` this crate consumes.
//! `dreamvm-interp` and `dreamvm-jit-cranelift` execute the [`Instruction`]
//! stream. Application code normally reaches modules through the
//! `dreamvm-native` facade rather than this crate directly.
//!
//! # Runtime stance
//!
//! Pure data transformation. Lowering is synchronous, performs no I/O, and
//! owns no scheduler, process, socket, or VM atom table. Lowering retains one
//! canonical portable atom image for later activation in an exact VM.

mod analysis;
mod error;
mod execution;
mod image;
mod lower;
mod module;
mod relocatable;
mod semantic;
mod source_map;
mod type_facts;

pub use analysis::{FunctionInstructionRange, InstructionFlow};
pub use error::{IrError, LocalFunDeclarationError};
pub use execution::{
    CompilerExecutionBinding, CompilerExecutionBindingError, CompilerExecutionIr,
    ExecutionInstruction, ExecutionStatepoint, ExecutionStatepointFacts,
};

pub use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
pub use image::{
    ModuleAtomIndex, ModuleTermIndex, ModuleValue, PortableLocalFun, PortableModuleAtomImage,
    PortableModuleTerm, PortableModuleTermImage, PortableModuleTermRef,
};
pub use lower::lower;
pub(crate) use module::{
    CanonicalLocalFunProjection, LocalFunDeclaration, LoweringProvenance, build_select_val_indices,
};
pub use module::{
    DreamModule, FunctionIr, LocalFunDeclarations, LocalFunResolution, ModuleMetadata, RecordDef,
    RecordFieldDef, SyntheticModuleGeneration,
};
pub use relocatable::{
    AtomAdmissionPlan, PreparedRelocatableModule, RELOCATABLE_IR_SCHEMA_VERSION,
    RelocatableCodecError, RelocatableDecodeLimits, decode_relocatable_module,
    encode_relocatable_module, prepare_relocatable_module,
};
pub use semantic::{
    AnalysisError, BsMatchProofGap, BsMatchRemainingProof, CallTarget, ControlFlowEdge,
    ControlFlowEdgeKind, ExecutionAction, FloatRegisterClobber, FrameEffect, FrameRestore,
    FrameState, FrameTransfer, FunctionFacts, FunctionSourceIdentity, HandlerEffect, HandlerKind,
    HandlerState, HeapEffect, HeapValueKind, InstructionFacts, InstructionOffset,
    InstructionReachability, InstructionSite, InstructionSource, InstructionState,
    InstructionSubsite, InstructionSubsiteFacts, InternalSiteProofGap, LivenessInput,
    LogicalRegisterTransfer, MailboxEffect, ModuleSemanticIdentity, RaiseEffect,
    ReceiveMarkerEffect, ResumeKind, RuntimeCallKind, SemanticEffect, SemanticEffectKind,
    StatepointReason, StatepointRoots, UnresolvedOutcomeProof, XRegisterClobber,
};
pub use source_map::{BreakpointLineTable, LineMap, ResolvedLocation};
pub use type_facts::{
    FactBound, OperandFactKey, OperandRole, OperandTypeFact, OperandTypeFacts, TypeFactKind,
    project_fact,
};

use std::fmt;
use std::num::NonZeroU32;

use dreamvm_term::BifRef;
pub(crate) use image::{PortableAtomImageBuilder, PortableTermImageId};

/// Whether live policy permits compiler type facts from this source `Type`
/// chunk version.
///
/// Raw lowering and relocatable artifact admission share this decision so an
/// image cannot silently retain facts that the diagnostic kill switch or an
/// unknown compiler schema would discard from ordinary loading.
pub fn type_chunk_version_trusted(version: Option<u32>) -> bool {
    lower::type_chunk_version_trusted(version)
}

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
// FReg
// ---------------------------------------------------------------------------

/// A floating-point register reference (`{fr,N}` in the BEAM assembly).
///
/// BEAM keeps a small bank of float registers (`FR0..FRn`) entirely separate
/// from the X/Y register files. They hold raw IEEE-754 doubles, not boxed
/// `Term` values, and are live only within the `fconv`/`fmove`/`fadd`-family
/// instruction sequence the compiler emits for a float expression. They are
/// never a GC root: the boxed result is materialised back into an X/Y register
/// by `fmove` before any allocation point (the `test_heap` the compiler emits
/// after the float ops).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FReg(pub u32);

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

/// Source-level operating mode for `bs_start_match3` and `bs_start_match4`.
///
/// OTP gives the atom operands `no_fail` and `resume` different execution
/// contracts. `no_fail` starts a fresh match context under a validator proof
/// that the source is a bitstring. `resume` only reuses or moves an existing
/// context and performs no allocation. Keeping those atoms distinct prevents
/// compiler consumers from manufacturing a garbage-collection statepoint on
/// the binary-parser resume path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BsStartMode {
    /// Start a context and branch when the source is not a bitstring.
    Branch(Label),
    /// Start a context under OTP's no-failure type proof.
    NoFail,
    /// Reuse or move the existing match context without allocation.
    Resume,
}

impl BsStartMode {
    /// Concrete failure label for the branching form.
    pub const fn branch_label(self) -> Option<Label> {
        match self {
            Self::Branch(label) => Some(label),
            Self::NoFail | Self::Resume => None,
        }
    }
}

// ---------------------------------------------------------------------------
// LabelOffsets
// ---------------------------------------------------------------------------

/// Maps `Label` numbers to their offsets in a module's flat `instructions`
/// vector, backed by a dense array indexed directly by label number.
///
/// # Why not a `HashMap`
///
/// BEAM labels are dense small integers assigned sequentially by the
/// compiler (1..N per module). A `HashMap<Label, usize>` over a `u32` key
/// runs SipHash on a 4-byte value for every jump / call / guard-branch /
/// `select_val` (about three lookups per call on a control-flow-bound
/// workload like `fib`). SipHash on a `u32` is pure overhead when the keys
/// are a dense, load-fixed integer range.
///
/// `LabelOffsets` resolves a label with a single bounds-checked array index
/// (`dense[label.0]`): no hashing, cache-friendly, O(1). The mapping is
/// fixed once the module is lowered, so the dense table is built once and
/// read-only thereafter.
///
/// # Layout
///
/// `dense[n]` holds the instruction offset for `Label(n)`, or `usize::MAX`
/// when no such label exists. `usize::MAX` is not a reachable
/// instruction offset (a module that large cannot be loaded), so it is a
/// safe sentinel. The vector grows to `max_label + 1` on insert; sparse gaps
/// cost one `usize` slot each, which is negligible for the dense label
/// numbering BEAM emits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelOffsets {
    /// `dense[label_number]` -> instruction offset, or `usize::MAX`.
    dense: Vec<usize>,
}

impl LabelOffsets {
    /// Sentinel stored in `dense` for label numbers with no offset.
    const NONE: usize = usize::MAX;

    /// Create an empty table.
    pub fn new() -> Self {
        LabelOffsets { dense: Vec::new() }
    }

    /// Record that `label` resolves to instruction `offset`.
    ///
    /// Grows the dense backing array as needed so `label.0` is in range.
    /// Mirrors `HashMap::insert`: a later insert for the same label wins.
    pub fn insert(&mut self, label: Label, offset: usize) {
        let idx = label.0 as usize;
        if idx >= self.dense.len() {
            self.dense.resize(idx + 1, Self::NONE);
        }
        self.dense[idx] = offset;
    }

    /// Resolve `label` to its instruction offset, or `None` if absent.
    ///
    /// Returns `Option<&usize>` to be a drop-in for the prior
    /// `HashMap<Label, usize>::get` at every call site (which variously
    /// `.copied()`s, dereferences via `Some(&x)`, or `match`es the result).
    #[inline]
    pub fn get(&self, label: &Label) -> Option<&usize> {
        match self.dense.get(label.0 as usize) {
            Some(off) if *off != Self::NONE => Some(off),
            _ => None,
        }
    }

    /// Whether `label` has a recorded offset. Mirrors `HashMap::contains_key`.
    #[inline]
    pub fn contains_key(&self, label: &Label) -> bool {
        self.get(label).is_some()
    }

    /// Iterate `(Label, offset)` pairs for every present label.
    ///
    /// Order is by ascending label number (the dense-array order), which
    /// differs from `HashMap`'s arbitrary order; no caller depends on order.
    pub fn iter(&self) -> impl Iterator<Item = (Label, usize)> + '_ {
        self.dense
            .iter()
            .enumerate()
            .filter(|(_, off)| **off != Self::NONE)
            .map(|(n, off)| (Label(n as u32), *off))
    }
}

impl FromIterator<(Label, usize)> for LabelOffsets {
    fn from_iter<I: IntoIterator<Item = (Label, usize)>>(iter: I) -> Self {
        let mut table = LabelOffsets::new();
        for (label, offset) in iter {
            table.insert(label, offset);
        }
        table
    }
}

// ---------------------------------------------------------------------------
// Operand
// ---------------------------------------------------------------------------

/// An IR source operand: a portable module value or a register reference.
///
/// Operands appear as arguments to `Instruction` variants where the source
/// may come from either a register or an immediate value.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// A portable value resolved at lowering time.
    ///
    /// Produced from `Atom`, `Integer`, `Literal`, `Nil`, and `Char`
    /// operands in the raw disassembly.
    Literal(Box<ModuleValue>),
    /// A register reference (X or Y).
    Register(Register),
}

// ---------------------------------------------------------------------------
// ExtFunc
// ---------------------------------------------------------------------------

/// A fully-resolved external call target.
///
/// Produced from `erly_beam_disasm::Operand::ExtFunc` during lowering. The
/// module and function fields are private loci in the containing module's
/// canonical portable atom image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtFunc {
    /// Module atom.
    pub module: ModuleAtomIndex,
    /// Function name atom.
    pub function: ModuleAtomIndex,
    /// Function arity.
    pub arity: u32,
    /// Packed BIF resolution. Static and process BIFs are mutually exclusive
    /// (a given MFA is in at most one table), so a single tagged slot
    /// discriminates the two kinds. Decoded by [`Self::bif_ref`] and
    /// [`Self::process_bif_index`].
    ///
    /// Encoding: `None` = unresolved. `Some(n)` splits on bit 31:
    /// - clear (0): static [`BifRef`] at index `n - 1`.
    /// - set (1): process-BIF slot at index `(n & MASK) - 1`.
    ///
    /// The `+1` offset lets index 0 use `NonZeroU32`'s niche so the whole
    /// slot costs 4 bytes (vs 8 each for `Option<BifRef>` + `Option<u32>`),
    /// keeping `CallExt`/`CallExtOnly` inside the 72-byte Instruction budget.
    ///
    /// External construction sites set this to `None`; the lowerer populates
    /// non-None values via [`Self::set_bif_ref`] / [`Self::set_process_bif`].
    pub bif_slot: Option<NonZeroU32>,
}

impl ExtFunc {
    /// Bit set in [`Self::bif_slot`] to mark a process-BIF resolution.
    const PROCESS_TAG: u32 = 1u32 << 31;
    /// Mask isolating the index portion of [`Self::bif_slot`].
    const INDEX_MASK: u32 = Self::PROCESS_TAG - 1;

    /// Construct an `ExtFunc` with no cached BIF resolution.
    ///
    /// The interpreter will run the full dispatch chain (intercepts, static
    /// BIF table, process-BIF table, HO tables, ETS, runtime BIF) on every
    /// call. Use [`Self::with_bif_ref`] or [`Self::set_process_bif`] to
    /// cache a lower-time resolution that skips the per-call table probes.
    pub fn new(module: ModuleAtomIndex, function: ModuleAtomIndex, arity: u32) -> Self {
        Self {
            module,
            function,
            arity,
            bif_slot: None,
        }
    }

    /// The cached static-BIF resolution, if this MFA resolved to a static
    /// [`BifRef`] at IR-lowering time.
    ///
    /// `Some(bif_ref)` => this MFA is registered in the static BIF table; the
    /// interpreter's `call_ext` path
    /// dispatches directly via this index, skipping the per-call
    /// `BifTable::lookup` (two `String` allocations + a `HashMap` probe).
    /// `None` => the MFA is NOT known to be in the static table. It may still
    /// be a process BIF, ETS BIF, HO table, intercept, or user module; the
    /// interpreter falls back to the full resolution chain.
    pub fn bif_ref(&self) -> Option<BifRef> {
        let raw = self.bif_slot?.get();
        if raw & Self::PROCESS_TAG == 0 {
            Some(BifRef::new(raw - 1))
        } else {
            None
        }
    }

    /// The cached process-BIF table slot, if this MFA resolved to a
    /// process-aware BIF at IR-lowering time.
    ///
    /// `Some(index)` => this MFA is registered in the process-aware BIF table
    /// (for example `erlang:monitor/3`, `erlang:demonitor/2`, `erlang:self/0`).
    /// The interpreter consumes the index only after the ordered intercept
    /// chain, then dispatches through `ProcessBifTable` with the live caller
    /// process and scoped resident-operation context.
    pub fn process_bif_index(&self) -> Option<u32> {
        let raw = self.bif_slot?.get();
        if raw & Self::PROCESS_TAG != 0 {
            Some((raw & Self::INDEX_MASK) - 1)
        } else {
            None
        }
    }

    /// Record a static-BIF resolution. Overwrites any prior resolution.
    pub fn set_bif_ref(&mut self, bif: BifRef) {
        let idx = bif.index();
        debug_assert!(
            idx < Self::PROCESS_TAG,
            "static BIF index {idx} overflows into the process-BIF tag bit"
        );
        self.bif_slot = NonZeroU32::new(idx + 1);
    }

    /// Record a process-BIF resolution. Overwrites any prior resolution.
    pub fn set_process_bif(&mut self, index: u32) {
        debug_assert!(
            index < Self::PROCESS_TAG,
            "process BIF index {index} overflows into the process-BIF tag bit"
        );
        self.bif_slot = NonZeroU32::new((index + 1) | Self::PROCESS_TAG);
    }

    /// Builder: consume `self`, set a static-BIF resolution, return the result.
    pub fn with_bif_ref(mut self, bif: BifRef) -> Self {
        self.set_bif_ref(bif);
        self
    }
}

// ---------------------------------------------------------------------------
// ExportCallCache
// ---------------------------------------------------------------------------

/// A per-callsite export-resolution cache slot.
///
/// Stores the resolved target *entry offset* plus the `(code-epoch,
/// module-table-snapshot)` pair it was resolved under: all three plain
/// integers, no module reference. On a hit the caller re-derives the target
/// `Arc<DreamModule>` from its own module-table snapshot: a snapshot-identity
/// match guarantees the same table, hence the same target generation and a
/// still-valid entry offset. Holding no module reference means the cache can
/// never pin purged code.
///
/// The three payload words are published together under a seqlock so a reader
/// never validates a fresh `(epoch, module_table_id)` against a stale
/// `entry_ip` (a torn triple would dispatch to the wrong offset). Because the
/// payload is POD, the torn-read hazard a seqlock cannot handle for smart
/// pointers does not arise.
///
/// `seq` even == stable, odd == a writer is mid-update. An untouched slot has
/// `module_table_id == 0`, which never matches a live table's pointer, so it
/// reads as a clean miss.
#[derive(Default)]
struct ExportCallCacheSlot {
    seq: std::sync::atomic::AtomicU64,
    code_epoch: std::sync::atomic::AtomicU64,
    module_table_id: std::sync::atomic::AtomicUsize,
    entry_ip: std::sync::atomic::AtomicUsize,
}

impl fmt::Debug for ExportCallCacheSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExportCallCacheSlot")
    }
}

// ---------------------------------------------------------------------------
// MakeFun3Args
// ---------------------------------------------------------------------------

/// The boxed payload of [`Instruction::MakeFun3`].
///
/// Closure construction carries the most metadata of any opcode, including
/// two module-relative atom loci and the captured-environment `Vec`. It is also
/// a cold opcode (a `fun` expression, not a hot-loop instruction), so the
/// payload lives behind a `Box`: every other instruction stays denser at the
/// cost of one indirection on the rare `make_fun3` dispatch.
#[derive(Debug, Clone, PartialEq)]
pub struct MakeFun3Args {
    /// The defining module atom index.
    pub module: ModuleAtomIndex,
    /// The compiler-generated function name atom index.
    pub function: ModuleAtomIndex,
    /// The fun's arity (arguments visible to the caller, not counting env).
    pub arity: u32,
    /// Entry label in the module's `label_offsets` table.
    pub fun_label: u32,
    /// Number of free variables to capture.
    pub num_free: u32,
    /// Destination register for the resulting closure.
    pub dst: Register,
    /// Operands for the captured environment (length == `num_free`).
    pub env: Vec<Operand>,
    /// FunT index (mirrors `ErlFunEntry.index`).
    pub index: u32,
    /// Zero-based FunT table position (mirrors `ErlFunEntry.old_index`).
    pub old_index: i32,
    /// Compiler uniqueness tag (`OldUniq`).
    pub old_uniq: u32,
}

// ---------------------------------------------------------------------------
// Instruction
// ---------------------------------------------------------------------------

/// Largest `receive ... after T` timeout that BEAM accepts, in milliseconds.
///
/// `T` may be any integer from zero through 4_294_967_295. A larger integer
/// raises `error:timeout_value`, as does a negative or non-integer value.
///
/// This bound belongs only to the receive instruction. The
/// `erlang:send_after/{3,4}` and `erlang:start_timer/{3,4}` BIFs accept wider
/// delays and instead enforce the end of the monotonic-clock range.
///
/// OTP 29.0.5 source:
/// `erts/emulator/beam/erl_hl_timer.c::erts_set_proc_timer_term` rejects
/// `(tmo >> 32) != 0`, and `erts/emulator/beam/emu/msg_instrs.tab::wait.src`
/// maps that rejection to `EXC_TIMEOUT_VALUE`.
pub const MAX_RECEIVE_TIMEOUT_MS: u64 = (1_u64 << 32) - 1;

/// DREAM's IR instruction. Fixed-size per variant.
///
/// Each variant carries exactly the operands its semantics require as typed
/// Rust fields. There is no secondary dispatch on an operand list; the
/// interpreter's match arms see the final typed values directly.
///
/// Opcodes without a complete lowering surface as
/// [`IrError::UnsupportedOpcode`] at lowering time. They are never accepted as
/// silent no-ops merely to let a module load.
#[derive(Debug, Clone, PartialEq)]
pub enum Instruction {
    /// `func_info {module, function, arity}` -- function header marker.
    FuncInfo {
        /// The module atom.
        module: ModuleAtomIndex,
        /// The function name atom.
        function: ModuleAtomIndex,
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

    /// `line {index}` -- source location marker.
    ///
    /// The raw marker remains in the stream, while [`DreamModule::line_map`]
    /// holds its resolved file and line for stacktrace attribution.
    Line {
        /// Raw index into the module's line table.
        index: u32,
    },

    /// Instrumented body line with the compiler's live X register extent.
    ///
    /// Entry markers are removed during lowering. Ordinary source and coverage
    /// markers remain [`Instruction::Line`] and are not breakpoint sites.
    DebugLine {
        /// Raw index into the module's line table.
        index: u32,
        /// Live X registers to preserve while the debugger helper runs.
        live: u32,
    },

    /// `nif_start/0` -- marker emitted by the OTP compiler at the head of a
    /// function declared in a `-nifs([...])` attribute. The function's body
    /// is a NIF stub (typically `erlang:nif_error(undef)`); in C BEAM the
    /// runtime patches the function entry to dispatch the loaded NIF.
    ///
    /// Cross-module calls to these functions are intercepted at the BIF
    /// level via `op_call_ext`, so for `call_ext` the marker is a no-op.
    /// But an **intra-module local call** (`call`/`call_only`) bypasses
    /// `op_call_ext` and jumps straight to the function entry: the
    /// marker then has to do the BIF dispatch itself, otherwise the
    /// `nif_error(undef)` stub runs. See
    /// [`Instruction::NifStartBifIntercept`] for the dispatching variant emitted
    /// by the lowerer when a native BIF is registered for the function's MFA.
    ///
    /// `NifStart` (no operands) is retained for functions whose MFA has
    /// no native BIF coverage; the stub then runs and surfaces `undef`,
    /// matching the C BEAM behaviour for a `-nifs([...])` function whose
    /// NIF failed to load.
    ///
    /// Relocatable IR persists this function-head marker, not the producer's
    /// coverage decision. Binding resolves the containing function MFA against
    /// the destination VM and reconstructs either this marker or
    /// [`Instruction::NifStartBifIntercept`].
    ///
    /// OTP opcode 179.
    NifStart,

    /// `nif_start/0` with a resolved native BIF intercept: emitted by the IR
    /// lowerer when a function declared in `-nifs([...])` has a native DREAM
    /// BIF registered for its `(module, function, arity)` triple.
    ///
    /// Runtime: reads `x_regs[0..arity]`, dispatches the BIF, writes the
    /// result into `x_regs[0]`, and tail-returns. Closes the intra-module-call
    /// gap that the plain [`Instruction::NifStart`] marker leaves open: without
    /// the dispatch, a local `call`/`call_only` jumps past the marker into the
    /// stub `erlang:nif_error(undef)` body even when the function's MFA is a
    /// registered DREAM BIF.
    ///
    /// This is live in-memory state, not persistent identity. Relocatable IR
    /// encodes the same canonical marker as [`Instruction::NifStart`], then
    /// derives the destination [`BifRef`] and arity from the containing MFA.
    NifStartBifIntercept {
        /// The native BIF to dispatch for this live module binding.
        bif: BifRef,
        /// The function's arity -- also the number of x-registers to read
        /// as arguments. Carried because [`BifRef`] is just an index into
        /// the BIF table and does not know its own arity.
        arity: u32,
    },

    /// `on_load/0` -- marker emitted by the OTP compiler in a function named by
    /// `-on_load(F/0)`.
    ///
    /// The code server records the containing function and the scheduler runs
    /// it while the module is staged, before making the generation visible.
    /// The marker itself has no execution effect. OTP opcode 149.
    OnLoad,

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

    /// `allocate_heap {stack_need, heap_need, live}` -- reserve heap space and
    /// allocate a stack frame.
    ///
    /// The interpreter checks `heap_need` before the following construction
    /// instructions. Keeping this distinct from [`Instruction::Allocate`]
    /// prevents an ordinary stack-frame allocation from paying a heap check.
    AllocateHeap {
        /// Number of Y-register slots to allocate.
        stack_need: u16,
        /// Additional BEAM heap words required by the following instructions.
        heap_need: u32,
        /// Number of live X-registers at the collection point.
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

    /// `is_lt {fail, a, b}` -- less-than guard.
    ///
    /// Branches to `fail` if `a >= b` (BEAM term order). Used by the compiler
    /// to implement `when N > 0` as `is_lt(fail, 0, N)` (i.e., "fail if 0 is
    /// not less than N", which fails when N <= 0).
    IsLt {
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

    /// `gc_bif3 {fail, live, bif, a, b, c, dst}` -- 3-argument GC-safe BIF call.
    ///
    /// OTP opcode 152. Symmetric with `gc_bif1`/`gc_bif2`; the third operand
    /// extends the BIF surface to the small number of 3-argument arithmetic /
    /// indexing primitives the compiler emits inside a guard, such as
    /// `binary_part/3` and some `element/3` shapes.
    GcBif3 {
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
        /// Third argument.
        c: Operand,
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

    /// `bif3 {fail, bif, a, b, c, dst}` -- non-GC 3-argument BIF call.
    ///
    /// OTP opcode 185. Symmetric with `bif1`/`bif2`; the third operand is the
    /// additional argument. Used by modern OTP modules for 3-argument calls
    /// that don't need the GC-safe variant.
    Bif3 {
        /// Branch target on BIF failure.
        fail: Label,
        /// The BIF to invoke.
        bif: BifRef,
        /// First argument.
        a: Operand,
        /// Second argument.
        b: Operand,
        /// Third argument.
        c: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `bif0 {bif, dst}` -- 0-argument BIF call (no fail label; always succeeds).
    ///
    /// Used for 0-arity BIFs like `erlang:self/0` that never raise. The BEAM
    /// file encodes this with 2 operands: the import-table index (resolved to
    /// an `ExtFunc` MFA) and the destination register. There is no fail label;
    /// the BIF is guaranteed not to fail.
    ///
    /// The interpreter dispatches against both `BifTable` (pure BIFs) and
    /// `ProcessBifTable` (process-aware BIFs like `self/0`) using the same
    /// fallback chain as `CallExt`. arity in `dest` is always 0.
    ///
    /// OTP opcode 9.
    Bif0 {
        /// The BIF MFA (module, function, arity=0).
        dest: ExtFunc,
        /// Destination register for the result.
        dst: Register,
    },

    /// `select_val {src, fail, cases}` -- multi-way branch on `src`.
    ///
    /// Each `(ModuleValue, Label)` pair in `cases` provides one branch target.
    /// Falls through to `fail` if no case matches.
    SelectVal {
        /// The value to dispatch on.
        src: Operand,
        /// Default (no-match) branch target.
        fail: Label,
        /// The case table: (value, label) pairs.
        cases: Vec<(ModuleValue, Label)>,
    },

    /// `put_list {head, tail, dst}` -- build a cons cell.
    ///
    /// Constructs `[head | tail]` and stores the result in `dst`.
    PutList {
        /// The head of the new cons cell.
        head: Operand,
        /// The tail of the new cons cell.
        tail: Operand,
        /// Destination register for the result.
        dst: Register,
    },

    /// `put_tuple2 {dst, {list, [elem, ...]}}` -- build a tuple.
    ///
    /// Constructs a tuple from the given elements and stores the result in
    /// `dst`. The element list is resolved at lowering time.
    PutTuple {
        /// Destination register for the new tuple.
        dst: Register,
        /// Tuple elements in order.
        elements: Vec<Operand>,
    },

    /// `get_tuple_element {src, index, dst}` -- extract a tuple element.
    ///
    /// Copies `src[index]` (0-based) into `dst`. Loaded bytecode is expected to
    /// have passed validation; a malformed source or index still produces a
    /// defined interpreter error rather than an unchecked access.
    GetTupleElement {
        /// Source tuple register.
        src: Operand,
        /// 0-based element index.
        index: u32,
        /// Destination register.
        dst: Register,
    },

    /// `is_tagged_tuple {fail, src, arity, tag}` -- tagged-tuple type test.
    ///
    /// Branches to `fail` if `src` is not a tuple of `arity` elements whose
    /// first element is the atom `tag`. Used as the receive-pattern guard for
    /// `{token, K}` and `{done, Count}` tuples.
    IsTaggedTuple {
        /// Branch target on failure.
        fail: Label,
        /// Value to test.
        src: Operand,
        /// Expected tuple arity.
        arity: u32,
        /// Expected first-element atom tag.
        tag: ModuleAtomIndex,
    },

    /// `is_pid {fail, src}` -- pid type-test guard.
    ///
    /// Branches to `fail` if `src` is not a Pid.
    IsPid {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_list {fail, src}` -- list type-test guard.
    ///
    /// Branches to `fail` if `src` is not a proper list or nil.
    IsList {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_nil {fail, src}` -- nil type-test guard.
    ///
    /// Branches to `fail` if `src` is not nil (the empty list).
    IsNil {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_any_native_record {fail, src}` -- OTP-29 native-record type-test
    /// guard (opcode 186).
    ///
    /// Succeeds only when `src` is a native-record term; otherwise branches to
    /// `fail`.
    IsAnyNativeRecord {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_native_record {fail, rec, module, name}` -- OTP-29 native-record
    /// type-test guard (opcode 187).
    ///
    /// Checks whether `rec` is the specific native record `name` defined in
    /// `module`.
    IsNativeRecord {
        /// Branch target on failure.
        fail: Label,
        /// The term to test.
        rec: Operand,
        /// The module atom the record must be defined in.
        module: Operand,
        /// The record name atom.
        name: Operand,
    },

    /// `get_record_elements {fail, rec, elements}` -- OTP-29 native-record
    /// field extraction (opcode 188).
    ///
    /// Extracts the values of named fields from a native record into registers.
    /// If any field is absent, the operation branches without writing a partial
    /// result.
    GetRecordElements {
        /// Branch target taken when any requested field is absent.
        fail: Label,
        /// The native record term to extract fields from.
        rec: Operand,
        /// The `(field_name_atom, destination_register)` pairs to extract.
        /// Every field name must be present in the record, else `fail` is taken
        /// and no destination is written (OTP `erl_get_record_elements`).
        elements: Vec<(Operand, Register)>,
    },

    /// `is_record_accessible {fail, rec, scope}` -- OTP-29 native-record
    /// visibility guard (opcode 190).
    ///
    /// Checks whether the fields of `rec` are accessible from the current
    /// module under the supplied scope.
    IsRecordAccessible {
        /// Branch target on failure.
        fail: Label,
        /// The native record term.
        rec: Operand,
        /// The scope atom (`external` or the local/wildcard scope).
        scope: Operand,
    },

    /// `get_record_field {fail, rec, id, field, dst}` -- OTP-29 single-field
    /// native-record read (opcode 191).
    ///
    /// Extracts a single named field from a native record by field name and
    /// record identity. Guard contexts branch on a mismatch; a no-fail context
    /// raises the appropriate `badrecord` or `badfield` exception.
    GetRecordField {
        /// Branch target on extraction failure. When `NO_FAIL` (`0`), a
        /// failure raises `error:{badrecord,_}` / `error:{badfield,_}` instead
        /// of branching (OTP: "If Lbl is 0, raise an exception").
        fail: Label,
        /// The native record term to read a field from.
        rec: Operand,
        /// Record identity: a local record-name atom, a `{Module, Name}` tuple
        /// literal (external), or the atom `'_'` (wildcard -- any record).
        id: Operand,
        /// The field-name atom to read.
        field: Operand,
        /// The destination register for the extracted field value.
        dst: Register,
    },

    /// `put_record {lbl, id, src, dst, live, updates}` -- OTP-29 native-record
    /// construction or update (opcode 189).
    ///
    /// Creates (`src` is nil) or updates (`src` is a register holding an
    /// existing native record) a native record.  The `updates` list holds
    /// `[field_atom, value, ...]` pairs that set individual fields; missing
    /// fields take their default values from the record definition.
    ///
    /// Creation consults the defining module's lowered [`RecordDef`] for field
    /// order, defaults, export visibility, and mandatory-field handling.
    /// Updates copy the existing self-describing record before applying the
    /// supplied values.
    PutRecord {
        /// Fail label (must be zero; the operand slot is unused by OTP).
        fail: Label,
        /// Record identity (atom for local records; `{Module, Name}` tuple
        /// literal for external records).
        id: Operand,
        /// Source register (the existing record for an update), or
        /// an `Operand::Literal` containing [`ModuleValue::Nil`] for a fresh
        /// creation.
        src: Operand,
        /// Destination register to write the resulting record into.
        dst: Register,
        /// Number of live X registers at the allocation point.
        live: u32,
        /// Field updates: alternating `(field_atom, value)` pairs, in
        /// definition order (sorted by atom index).
        updates: Vec<(Operand, Operand)>,
    },

    /// `swap {a, b}` -- swap the contents of two registers.
    Swap {
        /// First register.
        a: Register,
        /// Second register.
        b: Register,
    },

    /// `test_heap {heap_need, live}` -- heap allocation and root-liveness hint.
    ///
    /// BEAM uses this to ensure space before tuple or list construction. The
    /// interpreter records `live` for the collection root set and carries
    /// `heap_need` to the scheduler when the current young heap cannot fit it.
    TestHeap {
        /// Words of heap required.
        heap_need: u32,
        /// Number of live X-registers.
        live: u32,
    },

    /// `init_yregs {list, [Y(n), ...]}` -- zero a set of Y-registers.
    ///
    /// Clears the listed Y-register slots to `nil`. Used after allocation to
    /// ensure GC roots are initialised.
    InitYregs {
        /// Y-register indices to zero.
        regs: Vec<u16>,
    },

    /// `send` -- send the message in `X[1]` to the process in `X[0]`.
    ///
    /// BEAM opcode form (not a `call_ext`). `X[0]` is the target Pid; `X[1]` is
    /// the message. Returns the message in `X[0]` per BEAM semantics (same as
    /// `erlang:send/2`). This is the instruction emitted for the `!` operator
    /// in compiled Erlang code.
    ///
    /// Requires call-scoped resident operations via `ProcessBifCtx`; if
    /// `proc_ctx` is `None` at dispatch time, the instruction is treated as an
    /// unresolvable error.
    Send,

    /// `loop_rec {fail, dst}` -- receive-loop entry.
    ///
    /// If the mailbox has a message, copy it into `dst` (`X[0]` by BEAM
    /// convention) and fall through. If no message is available, jump to
    /// `fail` (which leads to a `Wait` instruction).
    ///
    /// OTP reference: `msg_instrs.tab` `loop_rec/2`.
    LoopRec {
        /// Jump target when no message is available.
        fail: Label,
        /// Destination register for the peeked message.
        dst: Register,
    },

    /// `loop_rec_end {start}` -- advance mailbox save-pointer and retry.
    ///
    /// Called when the current message did not match any pattern. Advances the
    /// save-pointer past the current message and jumps back to `start` (the
    /// `LoopRec` instruction) to try the next message.
    ///
    /// OTP reference: `msg_instrs.tab` `loop_rec_end/1`.
    LoopRecEnd {
        /// Jump target (the preceding `LoopRec` instruction).
        start: Label,
    },

    /// `remove_message` -- remove the current message from the mailbox.
    ///
    /// Dequeues the message that was peeked by the preceding `LoopRec`
    /// instruction. The message is already in the destination register; this
    /// just removes the mailbox entry and resets the save-pointer.
    ///
    /// OTP reference: `msg_instrs.tab` `remove_message/0`.
    RemoveMessage,

    /// `wait {start}` -- block the process until a message arrives.
    ///
    /// Suspends the current process. The scheduler parks the process; when a
    /// message is delivered through resident process authority, the process is woken
    /// and jumps to `start` (the top of the receive loop).
    ///
    /// OTP reference: `msg_instrs.tab` `wait/1`.
    Wait {
        /// Jump target when a message arrives (the `LoopRec` instruction).
        start: Label,
    },

    // -----------------------------------------------------------------------
    // Control flow, exceptions, and receive timers
    // -----------------------------------------------------------------------
    /// `jump {label}` -- unconditional branch.
    ///
    /// Sets the instruction pointer to the resolved offset of `label`.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `jump/1`
    /// Semantics: `goto $Fail;`  (i.e. branch to the label).
    Jump {
        /// Branch target.
        label: Label,
    },

    /// `case_end {src}` -- raise `{case_clause, Src}`.
    ///
    /// Emitted when no clause of a `case` matches the subject.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `case_end/1`
    /// Semantics: `c_p->fvalue = Src; c_p->freason = EXC_CASE_CLAUSE; goto find_func_info;`
    CaseEnd {
        /// The unmatched subject term.
        src: Operand,
    },

    /// `get_hd {src, dst}` -- extract the head of a cons cell.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `get_hd/2`
    /// Semantics: `$Hd = CAR(list_val($Src));`
    GetHd {
        /// Source cons cell.
        src: Operand,
        /// Destination register for the head.
        dst: Register,
    },

    /// `get_tl {src, dst}` -- extract the tail of a cons cell.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `get_tl/2`
    /// Semantics: `$Tl = CDR(list_val($Src));`
    GetTl {
        /// Source cons cell.
        src: Operand,
        /// Destination register for the tail.
        dst: Register,
    },

    /// `get_list {src, hd, tl}` -- split a cons cell into head and tail.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `get_list/3`
    /// Semantics: `$Hd = CAR(list_val($Src)); $Tl = CDR(list_val($Src));`
    GetList {
        /// Source cons cell.
        src: Operand,
        /// Destination register for the head.
        hd: Register,
        /// Destination register for the tail.
        tl: Register,
    },

    /// `get_map_elements {fail, src, {list, [key, dst, ...]}}` -- destructure a map.
    ///
    /// For each `(key, dst)` pair in `pairs`, looks up `key` in the source
    /// map and stores the value in `dst`. If any key is absent, branches to
    /// `fail`. If `fail == Label::NO_FAIL`, raises `badmatch`.
    ///
    /// OTP source: `erts/emulator/beam/jit/x86/instr_map.cpp`
    /// `emit_i_get_map_elements` (line 422).
    GetMapElements {
        /// Branch target when a key is absent.
        fail: Label,
        /// Source map operand.
        src: Operand,
        /// `(key_operand, dst_register)` pairs. Key may be a literal or a register.
        pairs: Vec<(Operand, Register)>,
    },

    /// `has_map_fields {fail, src, {list, [key1, key2, ...]}}` -- check map has all keys.
    ///
    /// If any key is absent from the map `src`, branches to `fail`.
    /// If `fail == NO_FAIL`, raises `badmatch`.
    ///
    /// OTP source: opcode 157.
    HasMapFields {
        /// Branch label when any key is absent.
        fail: Label,
        /// Source map operand.
        src: Operand,
        /// Keys to check for presence (literals or register operands).
        keys: Vec<Operand>,
    },

    /// `put_map_assoc {fail, src, dst, live, {list, [key, val, ...]}}` -- insert/update map keys.
    ///
    /// Builds a new map from `src` with the given `(key, value)` pairs
    /// merged in (inserted or updated). `fail` is the label to branch to
    /// if `src` is not a map; the compiler usually guards with `is_map`
    /// first, so `fail == Label::NO_FAIL` in practice.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab` `put_map_assoc` -> `i_put_map_assoc`
    PutMapAssoc {
        /// Branch label when src is not a map (typically NO_FAIL after is_map guard).
        fail: Label,
        /// Source map operand.
        src: Operand,
        /// Destination register for the new map.
        dst: Register,
        /// Number of live X registers at the allocation point.
        live: u32,
        /// `(key_operand, value_operand)` pairs to insert/update.
        pairs: Vec<(Operand, Operand)>,
    },

    /// `put_map_exact {fail, src, dst, live, {list, [key, val, ...]}}` -- update existing keys.
    ///
    /// Like `put_map_assoc` but each key *must* exist in `src`; if any key
    /// is absent, branches to `fail` when it is nonzero. With
    /// `fail == Label::NO_FAIL`, the ordinary body-context form emitted for
    /// map updates, a missing key raises `error:{badkey, Key}`.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab` `put_map_exact` -> `sorted_put_map_exact`
    PutMapExact {
        /// Branch label when a key is absent in src.
        fail: Label,
        /// Source map operand.
        src: Operand,
        /// Destination register for the new map.
        dst: Register,
        /// Number of live X registers at the allocation point.
        live: u32,
        /// `(key_operand, value_operand)` pairs -- all keys must exist in src.
        pairs: Vec<(Operand, Operand)>,
    },

    /// `is_map {fail, src}` -- type-test guard.
    ///
    /// Branches to `fail` if `src` is not a map (`Repr::Map`).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `is_map/2`
    IsMap {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_tuple {fail, src}` -- type-test guard.
    ///
    /// Branches to `fail` if `src` is not a tuple (`Repr::Tuple`).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `is_tuple/2`
    IsTuple {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `select_tuple_arity {src, fail, {list, [arity, label, ...]}}` -- branch on tuple arity.
    ///
    /// Reads the arity of the tuple in `src` and jumps to the label matching
    /// that arity in the dispatch table. Falls through to `fail` if no arity
    /// matches.
    ///
    /// OTP source: `erts/emulator/beam/emu/select_instrs.tab`
    /// `i_select_tuple_arity` / `i_select_tuple_arity2`.
    SelectTupleArity {
        /// Source tuple operand.
        src: Operand,
        /// Default (no-match) branch target.
        fail: Label,
        /// `(arity, label)` dispatch table.
        cases: Vec<(u32, Label)>,
    },

    /// `trim {words, remaining}` -- shrink the Y-register frame by `words` slots.
    ///
    /// Advances the stack pointer by `words` Y-register slots, discarding
    /// the `words` topmost slots. `remaining` is the number of slots still
    /// live (carried for documentation / future GC integration; not used at
    /// runtime by DREAM).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_trim/1`
    /// Semantics: `E += Words; E[0] = NIL;` (clears the continuation-pointer slot).
    Trim {
        /// Number of Y-register slots to discard.
        words: u16,
        /// Remaining live Y-register count. The current interpreter carries
        /// this field but does not consult it when trimming.
        remaining: u16,
    },

    /// `update_record {hint, size, src, dst, {list, [offset, val, ...]}}` -- copy-update tuple.
    ///
    /// Copies the tuple `src` (of `size` elements) to a new heap allocation,
    /// then overwrites the fields at the given 1-based `offsets` with the
    /// corresponding values. The result is stored in `dst`.
    ///
    /// `hint` is the compiler's copy-vs-reuse hint (`copy` or `reuse`); the
    /// current lowering discards it and the interpreter always copies.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab`
    /// `i_update_record_copy/5` and `i_update_record_in_place/5`.
    UpdateRecord {
        /// Number of elements in the source (and result) tuple.
        size: u32,
        /// Source tuple operand.
        src: Operand,
        /// Destination register for the new tuple.
        dst: Register,
        /// `(1-based offset, value_operand)` pairs to overwrite.
        updates: Vec<(u32, Operand)>,
    },

    /// `wait_timeout {start, timeout}` -- block until message or timeout.
    ///
    /// If a message is available, falls through to `start` (the LoopRec
    /// instruction). If no message arrives within `timeout` milliseconds,
    /// the `timeout` opcode that follows fires and execution continues past
    /// the receive block.
    ///
    /// Zero falls through immediately, `infinity` parks without a timer, and a
    /// positive value through [`MAX_RECEIVE_TIMEOUT_MS`] asks the scheduler to
    /// arm a receive-after deadline. The scheduler resumes at `start` for a
    /// message or at the following [`Instruction::Timeout`] when the deadline
    /// expires. Negative, non-integer, and larger values raise
    /// `error:timeout_value`.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab`
    /// `wait_timeout_unlocked_int/2`, `wait_timeout_locked_src/2`.
    WaitTimeout {
        /// Jump target when a message arrives (the `LoopRec` instruction).
        start: Label,
        /// Timeout value operand (integer milliseconds or atom `infinity`).
        timeout: Operand,
    },

    /// `timeout` -- fired when wait_timeout expires; fall through.
    ///
    /// The BEAM `timeout` opcode (opcode 22, arity 0) marks the point
    /// immediately after a `wait_timeout` block where execution resumes if
    /// the timeout fires. DREAM treats it as a no-op (increment IP); the
    /// scheduler's timer delivery is responsible for resuming at this point
    /// after a real timeout.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab` `timeout/0`.
    Timeout,

    // -----------------------------------------------------------------------
    // Additional guards and data operations
    // -----------------------------------------------------------------------
    /// `is_nonempty_list {fail, src}` -- type-test guard for non-empty lists.
    ///
    /// Branches to `fail` if `src` is not a cons cell (`Repr::Cons`). Unlike
    /// `is_list`, this rejects nil; it tests only for a proper cons (non-empty
    /// list head).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `is_nonempty_list/2`.
    /// Semantics: `if (is_not_list($Src)) { $FAIL($Fail); }`
    /// (`is_not_list` in OTP checks for a cons tag, not nil.)
    IsNonemptyList {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `badrecord {src}` -- raise `error:{badrecord, Src}`.
    ///
    /// Emitted after `is_tagged_tuple` fails with a non-matching tag,
    /// indicating the value was a tuple but not the expected record shape.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `badrecord/1`.
    /// Semantics: `c_p->fvalue = $Src; c_p->freason = EXC_BADRECORD;`
    BadRecord {
        /// The value that failed the record check.
        src: Operand,
    },

    /// `catch {y, fail}` -- push a catch frame; store handler label in Y register.
    ///
    /// Increments `c_p->catches` and stores the handler label address in the
    /// Y register slot. On an uncaught exception, the dispatcher unwinds to
    /// this frame and jumps to `fail`.
    ///
    /// DREAM stores a `CatchFrame` on `process.catch_stack` and stores the
    /// label number in `Y[y]` (as a sentinel; the label is also in the frame).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `catch/2`.
    /// Semantics: `c_p->catches++; $Y = $Fail;`
    Catch {
        /// Y-register slot that stores the catch-frame label value.
        y: u16,
        /// The handler label to jump to on exception.
        fail: Label,
    },

    /// `catch_end {y}` -- pop the catch frame; transform exception if present.
    ///
    /// If `X[0]` is NON_VALUE on entry (exception path), transforms the
    /// registers based on exception class:
    /// - `throw`: `X[0]` = `X[1]` (the thrown value)
    /// - `error`/`exit`: `X[0]` = `{'EXIT', X[1]}`
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `catch_end/1`.
    CatchEnd {
        /// Y-register slot holding the catch-frame label (to identify the frame).
        y: u16,
    },

    /// `try {y, fail}` -- push a try frame; store handler label in Y register.
    ///
    /// Like `catch` but uses `try` semantics: on exception, registers are set
    /// up as `X[0]`=class, `X[1]`=reason, `X[2]`=stacktrace before jumping to fail.
    /// No automatic `{'EXIT', Reason}` wrapping; the handler code inspects the
    /// class explicitly.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` -- `try` is a `catch`
    /// alias at the instruction level (same opcode, same semantics); the
    /// difference is in how `try_case` vs `catch_end` post-processes the result.
    Try {
        /// Y-register slot for the try-frame label.
        y: u16,
        /// The handler label to jump to on exception.
        fail: Label,
    },

    /// `try_case {y}` -- enter the try exception handler.
    ///
    /// Pops the try frame and moves the exception class from `X[3]` to `X[0]`,
    /// leaving `X[0]`=class, `X[1]`=reason, `X[2]`=stacktrace for the handler body.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `try_case/1`.
    /// Semantics: `$try_end($Y); x(0) = x(3);`
    TryCase {
        /// Y-register slot for the try-frame label.
        y: u16,
    },

    /// `try_end {y}` -- pop the try frame (normal path; no exception).
    ///
    /// Called when execution exits a `try` block without raising an exception.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `try_end/1`.
    /// Semantics: `c_p->catches--; make_blank($Y);`
    TryEnd {
        /// Y-register slot for the try-frame label.
        y: u16,
    },

    /// `raise/2` -- re-raise an exception using class/reason/trace from registers.
    ///
    /// Emitted as opcode 108 (`raise/2`) with operands `[trace_src, reason_src]`.
    /// The exception class is taken from `X[0]` (set by a preceding `try_case`).
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_raise`.
    /// Semantics: `raise_trace = x(2); raise_value = x(1); goto find_func_info;`
    ///
    /// DREAM: re-raise via `raise_exception` using class from `X[0]`, reason from
    /// `reason`, trace from `trace`. Routes through `catch_stack` if a frame is
    /// present; otherwise propagates as `InterpError::Exception`.
    Raise {
        /// Source for the stacktrace (typically `X[2]` or a literal nil).
        trace: Operand,
        /// Source for the exception value/reason (typically `X[1]`).
        reason: Operand,
    },

    // -----------------------------------------------------------------------
    // Funs and dynamic calls
    // -----------------------------------------------------------------------
    /// `make_fun3 {lambda, dst, {list, env_operands}}` -- construct a closure.
    ///
    /// Allocates a new `FunClosure` capturing the current values of the listed
    /// environment registers (`env_operands`) and stores it in `dst`.
    ///
    /// The lambda metadata (module, function, arity, entry label, FunT index,
    /// old_uniq, num_free) comes from the `FunT` table resolved at load time.
    ///
    /// BOXED payload ([`MakeFun3Args`]): closure construction is rare, but its
    /// atom loci and environment `Vec` make it one of the widest payloads.
    /// Boxing the cold payload shrinks every instruction toward the common
    /// case (denser instruction arrays and better dispatch I-cache).
    MakeFun3(Box<MakeFun3Args>),

    /// `call_fun {arity}` -- call the fun in `X[arity]` with `X[0..arity-1]` as args.
    ///
    /// The fun term is in `X[arity]`. Arguments are in `X[0..arity-1]`.
    /// Raises `error:badfun` if `X[arity]` is not a fun, `error:badarity` if the
    /// fun's arity does not match.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_call_fun`.
    /// Semantics: `reg(arity)` holds the fun; calls with `arity` args.
    CallFun {
        /// Arity of the call (also the X-register index holding the fun).
        arity: u32,
    },

    /// `call_fun2 {tag, arity, fun_reg}` -- call a fun with static type annotation.
    ///
    /// Like `call_fun` but with an explicit source register for the fun term
    /// (the `tag` operand carries a type annotation or Lambda from FunT).
    /// Used by the JIT compiler for better type-specialised dispatch; DREAM
    /// treats it identically to `call_fun` at the interpreted level.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_call_fun2`.
    CallFun2 {
        /// Arity of the call.
        arity: u32,
        /// Register holding the fun term.
        fun_reg: Register,
    },

    /// `call_fun {arity} | deallocate D | return` -- tail-call the fun in
    /// `X[arity]` with `X[0..arity-1]` as args, releasing `dealloc` Y-slots first.
    ///
    /// The fused last-call form of [`Instruction::CallFun`]. The C BEAM loader
    /// collapses a `call_fun Arity | deallocate D | return` triple into a
    /// single `i_call_fun_last Arity D`; DREAM mirrors that fusion so a fun
    /// call in tail position grows no stack frame (O(1) tail loops) and leaves
    /// no caller frame in the callee's stacktrace, matching C BEAM.
    CallFunLast {
        /// Arity of the call (also the X-register index holding the fun).
        arity: u32,
        /// Number of Y-register slots to release before the tail call.
        dealloc: u16,
    },

    /// `call_fun2 {tag, arity, fun_reg} | deallocate D | return` -- the fused
    /// last-call form of [`Instruction::CallFun2`].
    CallFun2Last {
        /// Arity of the call.
        arity: u32,
        /// Register holding the fun term.
        fun_reg: Register,
        /// Number of Y-register slots to release before the tail call.
        dealloc: u16,
    },

    /// `apply {arity}` -- apply M:F(args) where M=`X[arity]`, F=`X[arity+1]`.
    ///
    /// `X[0..arity-1]` are the arguments; `X[arity]` is the module atom; `X[arity+1]`
    /// is the function name atom. Dispatches via the interpreter's function
    /// resolution path. Raises `error:badarg` if M or F are not atoms.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_apply`.
    /// Semantics: M = reg(arity), F = reg(arity+1), call M:F(`X[0..arity-1]`).
    Apply {
        /// Number of arguments (also the X-register offset for M and F).
        arity: u32,
    },

    /// `apply_last {arity, dealloc}` -- tail-call M:F(args).
    ///
    /// Like `apply` but performs a tail call: deallocates `dealloc` Y-slots
    /// before dispatching.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `i_apply_last`.
    ApplyLast {
        /// Number of arguments.
        arity: u32,
        /// Number of Y-register slots to release (deallocate) before the call.
        dealloc: u16,
    },

    // -----------------------------------------------------------------------
    // Tuple guards and receive markers
    // -----------------------------------------------------------------------
    /// `test_arity {fail, src, arity}` -- tuple arity test guard.
    ///
    /// Branches to `fail` if the tuple in `src` does not have exactly `arity`
    /// elements.  Always preceded by an `is_tuple` test; undefined if `src` is
    /// not a tuple.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `test_arity/3`.
    /// Semantics: `if (*tuple_val($Src) != MakeArityVal($Arity)) { $FAIL($Fail); }`
    TestArity {
        /// Branch target on failure.
        fail: Label,
        /// Source tuple operand.
        src: Operand,
        /// Expected tuple arity.
        arity: u32,
    },

    /// `recv_marker_reserve {dst}` -- reserve a receive marker slot.
    ///
    /// Allocates a receive marker in the process message-queue and stores an
    /// opaque handle in `dst`. The marker is used by the selective-receive
    /// optimisation to avoid re-scanning already-seen messages.
    ///
    /// DREAM does not yet implement the marker optimization. Its interpreter
    /// writes OTP's `undefined` no-marker sentinel to `dst`; ordinary
    /// `loop_rec`/`wait` scanning remains correct.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab`
    /// `recv_marker_reserve(Dst)`.
    RecvMarkerReserve {
        /// Destination register for the (opaque) marker handle.
        dst: Register,
    },

    /// `recv_marker_bind {marker, ref}` -- bind a marker to a reference.
    ///
    /// Associates the marker handle in `marker` with the reference term in
    /// `ref` so that future `recv_marker_use` calls can position the
    /// message-queue save-pointer at the slot that was reserved before the
    /// reference was created.
    ///
    /// This is currently a no-op because DREAM has no receive-marker cursor.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab`
    /// `recv_marker_bind(Marker, Reference)`.
    RecvMarkerBind {
        /// Register holding the marker handle (from `recv_marker_reserve`).
        marker: Register,
        /// Register holding the reference term.
        reference: Register,
    },

    /// `recv_marker_clear {ref}` -- release a receive marker.
    ///
    /// Clears the receive marker associated with the reference in `ref`,
    /// allowing the slot to be reclaimed.
    ///
    /// This is currently a no-op because DREAM has no receive-marker cursor.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab`
    /// `recv_marker_clear(Reference)`.
    RecvMarkerClear {
        /// Register holding the reference term whose marker to release.
        reference: Register,
    },

    /// `recv_marker_use {ref}` -- activate a reserved marker.
    ///
    /// Sets the message-queue save-pointer to the position recorded when
    /// `recv_marker_reserve` was called before `ref` was created.  This
    /// makes the next `loop_rec` start scanning from that position, skipping
    /// messages that arrived before the reference and cannot match `{ref, _}`.
    ///
    /// This is currently a no-op, so the next `loop_rec` scans from the
    /// ordinary save position.
    ///
    /// OTP source: `erts/emulator/beam/emu/msg_instrs.tab`
    /// `recv_marker_use(Reference)`.
    RecvMarkerUse {
        /// Register holding the reference term.
        reference: Register,
    },

    /// `bs_start_match4 {fail, live, src, dst}` -- begin a binary match.
    ///
    /// Initialises a binary match context from `src` and stores it in `dst`.
    /// Branches to `fail` if `src` is not a binary.  `live` is the number of
    /// live X-registers at this point (GC hint).
    ///
    /// `mode` retains the special atoms `no_fail` and `resume`:
    /// - `no_fail`: the compiler guarantees `src` is a binary; no branch.
    /// - `resume`: reuse the existing match context (nop if context == dst).
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab` `bs_start_match4`.
    BsStartMatch4 {
        /// Branch, validator-proved start, or allocation-free resume mode.
        mode: BsStartMode,
        /// Number of live X-registers for collection at this point.
        live: u32,
        /// Source operand (the binary or existing match context).
        src: Operand,
        /// Destination register for the match context.
        dst: Register,
    },

    /// `bs_get_tail {src, dst, live}` -- extract the remaining binary tail.
    ///
    /// Constructs a binary from the unconsumed bytes of the match context
    /// in `src` and stores it in `dst`.  `live` is a GC live-register hint.
    ///
    /// OTP source: `erts/emulator/beam/emu/bs_instrs.tab`
    /// `i_bs_get_tail.execute(Dst)`.
    BsGetTail {
        /// Source match-context register.
        src: Operand,
        /// Destination register for the tail binary.
        dst: Register,
        /// Live X-register count for collection at this point.
        live: u32,
    },

    /// `bs_match {fail, ctx, commands}` -- multi-command binary pattern match.
    ///
    /// Executes a list of [`BsMatchCommand`]s against the binary match context
    /// in `ctx`. Each command is a sub-operation (e.g. `ensure_at_least`,
    /// `=:=`, integer extraction). Branches to `fail` on any mismatch.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1102` -- `bs_match` is the
    /// OTP 25+ combined binary-match opcode. The command list is decoded per
    /// `lib/compiler/src/beam_disasm.erl:1462` (`resolve_bs_match_commands`).
    BsMatch {
        /// Failure label.
        fail: Label,
        /// The match context register.
        ctx: Operand,
        /// The decoded command list, executed left-to-right.
        commands: Vec<BsMatchCommand>,
    },

    /// `bs_skip_bits2 {fail, ms, size, unit}` -- advance a match context by
    /// `size * unit` bits without producing a result.
    ///
    /// The legacy skip-bits opcode (OTP genop 120, arity 5). `bs_match`
    /// (OTP 25+) folds this into a `Skip` command in a command list, but
    /// the OTP 28 compiler still emits standalone `bs_skip_bits2` in some
    /// binary-decoding paths (`beam_lib.beam` is the iter-20 surface). On
    /// a length shortfall control branches to `fail`. The flags operand
    /// is dropped because skip semantics carry no bit layout: nothing is
    /// extracted, only the read position advances. `size` resolves to a
    /// non-negative integer at runtime; a negative value branches to fail
    /// (mirrors OTP's `BS_GET_FIELD_SIZE` macro, which surfaces the
    /// negative-size error via the same FAIL path).
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1208` (`bs_skip_bits2`
    /// rewriting into `i_bs_skip_bits2`); body at
    /// `erts/emulator/beam/emu/bs_instrs.tab:260-283`
    /// (`i_bs_skip_bits2.execute`).
    BsSkipBits2 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Bit-count source (register or literal); the multiplied value is
        /// `size * unit`.
        size: Operand,
        /// Bits-per-unit multiplier.
        unit: u32,
    },

    /// `bs_test_tail2 {fail, ms, bits}` -- assert the match context has
    /// exactly `bits` bits remaining; branch to `fail` if not.
    ///
    /// The standalone pre-OTP-25 form of the tail-size assertion. OTP 25+
    /// compilers fold this into the `ensure_exactly` command inside a
    /// `bs_match` command list. The standalone opcode still appears in
    /// `.beam` files compiled with OTP <= 24, and DREAM must handle it for
    /// full backward compatibility.
    ///
    /// Semantics (from OTP JIT `emit_bs_test_tail2`,
    /// `erts/emulator/beam/jit/x86/instr_bs.cpp:379`):
    ///   if bits_remaining(ms) != bits { jump fail } else { fall through }
    ///
    /// OTP source: `lib/compiler/src/genop.tab:451` (opcode 121, arity 3);
    /// `lib/compiler/src/beam_disasm.erl:1141`
    /// (`resolve_inst({bs_test_tail2, ...})`); JIT implementation at
    /// `erts/emulator/beam/jit/x86/instr_bs.cpp:379` and
    /// `erts/emulator/beam/jit/arm/instr_bs.cpp:360`.
    BsTestTail2 {
        /// Failure label: branched to when the remaining bit count does not
        /// equal `bits`.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Exact number of bits that must remain (compile-time constant `u`).
        bits: u64,
    },

    /// `bs_match_string {fail, ms, bits, string}` -- match a literal byte
    /// string against the head of the match context.
    ///
    /// Reads exactly `bits` bits from `ms`'s current position and compares
    /// against the prefix of `string` (truncated to the right number of
    /// bits). On match, advances the context position; on mismatch, branches
    /// to `fail` without advancing.
    ///
    /// The string operand comes from the BEAM `StrT` chunk via the disasm
    /// `Operand::String` upgrade. It is a flat byte buffer; OTP packs the
    /// `bits` value into whole bytes from MSB. Only byte-aligned `bits` are
    /// implemented: a sub-byte length raises `UnsupportedInstruction`.
    ///
    /// OTP opcode 132.
    BsMatchString {
        /// Failure label (or `Label::NO_FAIL`).
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// The total number of bits the `string` operand represents
        /// (compile-time constant). Must equal `string.len() * 8` for
        /// byte-aligned strings; smaller for sub-byte payloads.
        bits: u32,
        /// The literal byte string to match against.
        string: Vec<u8>,
    },

    /// `bs_get_integer2 {fail, ms, live, size, unit, flags, dst}` -- extract
    /// `size * unit` bits from a match context as an integer.
    ///
    /// The legacy fixed-size integer-fetch opcode (OTP genop 117). `bs_match`
    /// (OTP 25+) folds most integer extractions into an `Integer` command in
    /// a command list, but the OTP 28 compiler still emits standalone
    /// `bs_get_integer2` for cases the bs_match fold cannot consume.
    /// Endianness and signedness live in `flags`; the size operand can be a
    /// register or integer literal. On a length shortfall control branches to
    /// `fail`. `live` is the GC-live-register hint (unused).
    BsGetInteger2 {
        /// Failure label (or `Label::NO_FAIL`).
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field size in units (register or literal).
        size: Operand,
        /// Bits-per-unit multiplier.
        unit: u32,
        /// Endianness / signedness flags.
        flags: BsFieldFlags,
        /// Destination register for the extracted integer.
        dst: Register,
    },

    /// `bs_get_float2 {fail, ms, live, size, unit, flags, dst}` -- extract
    /// `size * unit` bits from a match context as an IEEE-754 float.
    ///
    /// Sibling of [`Instruction::BsGetInteger2`]; the `bs_match` command list
    /// folds integer / binary extracts but not floats, so OTP 28 still emits
    /// the standalone opcode for any float pattern. `size * unit` must be 0,
    /// 16, 32, or 64 (the IEEE half/single/double widths); other sizes
    /// branch to `fail`. `live` is the GC-live-register hint (unused);
    /// `flags` carries endianness (and `signed`, which is ignored here since
    /// floats carry their own sign).
    BsGetFloat2 {
        /// Failure label (or `Label::NO_FAIL`).
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field size in units (register or literal).
        size: Operand,
        /// Bits-per-unit multiplier.
        unit: u32,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// Destination register for the extracted float.
        dst: Register,
    },

    /// `bs_get_binary2 {fail, ms, live, size, unit, flags, dst}` -- extract
    /// `size * unit` bits from a match context as a sub-binary.
    ///
    /// The legacy fixed-size binary-fetch opcode. `bs_match` (OTP 25+) folds
    /// most binary extractions into a `Binary` command in a command list, but
    /// the OTP 28 compiler still emits standalone `bs_get_binary2` for the
    /// dynamic-size case where `size` is a register and for whole-binary
    /// extracts (`size = all`).
    ///
    /// When `size_all` is `true`, all remaining bits are extracted (the
    /// `i_bs_get_binary_all2` lowering); the tail length must be a multiple
    /// of `unit` or control branches to `fail`. Otherwise `size` resolves
    /// to a non-negative integer at runtime (a register read or an integer
    /// literal) and `size * unit` bits are extracted; on a length shortfall
    /// control branches to `fail`. `flags` carries the layout bits (only
    /// endianness/signedness; for a binary extract these affect nothing
    /// observable but are carried through for completeness). `live` is the
    /// GC-live-register hint (unused).
    BsGetBinary2 {
        /// Failure label (or `Label::NO_FAIL`).
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Live X-register count (GC hint; unused).
        live: u32,
        /// Field size in units; ignored when `size_all` is `true`.
        size: Operand,
        /// True when the original `Sz` operand was the atom `all`.
        size_all: bool,
        /// Bits-per-unit multiplier.
        unit: u32,
        /// Endianness / signedness flags (passed through; only layout
        /// matters for binary extracts).
        flags: BsFieldFlags,
        /// Destination register for the extracted sub-binary.
        dst: Register,
    },

    /// `bs_start_match3 {fail, src, live, dst}` -- begin a binary match.
    ///
    /// The pre-OTP-26 start-match opcode. `bs_start_match4` lowers to this in
    /// the loader (`ops.tab:1240-1246`), but some `.beam` files emit it
    /// directly. Semantics match `bs_start_match4`: build a match context from
    /// `src`, store in `dst`, branch to `fail` if `src` is not a bitstring.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1267` `i_bs_start_match3`.
    BsStartMatch3 {
        /// Branch, validator-proved start, or allocation-free resume mode.
        mode: BsStartMode,
        /// Source binary operand.
        src: Operand,
        /// Live X-register count (GC hint).
        live: u32,
        /// Destination register for the new match context.
        dst: Register,
    },

    /// `bs_get_position {ctx, dst, live}` -- save the match position.
    ///
    /// Stores the current bit offset of the match context in `ctx` into `dst`
    /// as an opaque term (DREAM uses a small integer). Paired with
    /// `bs_set_position` to backtrack or resume matching, including across
    /// function boundaries.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1275` `i_bs_get_position`.
    BsGetPosition {
        /// The match-context register.
        ctx: Operand,
        /// Destination register for the saved position term.
        dst: Register,
        /// Live X-register count (GC hint; unused).
        live: u32,
    },

    /// `bs_set_position {ctx, pos}` -- restore a saved match position.
    ///
    /// Sets the bit offset of the match context in `ctx` to the position term
    /// previously saved by `bs_get_position`.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1277` `bs_set_position`.
    BsSetPosition {
        /// The match-context register.
        ctx: Operand,
        /// The saved-position operand.
        pos: Operand,
    },

    /// `bs_create_bin {fail, alloc, live, unit, dst, segments}` -- the OTP 25+
    /// combined binary-construction opcode.
    ///
    /// Builds a binary by appending each segment in [`BsConstructSegment`]
    /// order into a fresh buffer, storing the result in `dst`. This replaced
    /// the legacy `bs_init*` / `bs_put_*` family; OTP 28 emits *only*
    /// `bs_create_bin` for binary construction (verified against the OTP 28.3
    /// compiler -- no `bs_init`/`bs_put` appears in OTP 28 `.beam` output).
    ///
    /// `alloc` and `live` are heap/GC hints (unused by DREAM's interpreter);
    /// `unit` is the overall bit-unit. `fail` is the failure label (a bad
    /// segment value raises `badarg`/`system_limit`, branching there or, when
    /// `Label::NO_FAIL`, raising directly).
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab` `bs_create_bin`; segment
    /// encoding per `lib/compiler/src/beam_ssa_codegen.erl:1908` (`bs_args`)
    /// and `lib/compiler/src/beam_disasm.erl:1444`
    /// (`resolve_bs_create_bin_list`).
    BsCreateBin {
        /// Failure label (or `Label::NO_FAIL`).
        fail: Label,
        /// Heap-allocation hint (unused).
        alloc: u32,
        /// Live X-register count (GC hint; unused).
        live: u32,
        /// Overall bit-unit for the constructed binary.
        unit: u32,
        /// Destination register for the constructed binary.
        dst: Register,
        /// The construction segments, appended left-to-right.
        segments: Vec<BsConstructSegment>,
    },

    /// `bs_get_utf8 {fail, ms, dst}` -- read one UTF-8-encoded code point.
    ///
    /// The OTP UTF segment matcher (`<<C/utf8, _/binary>>`). `bs_match`
    /// (OTP 25+) folds most binary matches into a command list, but the UTF
    /// segments are still emitted as standalone `bs_get_utf{8,16,32}`
    /// opcodes.
    ///
    /// The genop is `bs_get_utf8 {Fail, Ms, Live, Flags, Dst}` (arity 5);
    /// the loader rewrites it to `i_bs_get_utf8 Ms Fail Dst` per
    /// `ops.tab:1286`, dropping `Live` (a GC hint, unused by DREAM) and
    /// `Flags` (UTF-8 has no endianness). The IR carries the rewritten
    /// triple to match the runtime shape.
    ///
    /// Reads 1-4 source bytes (always a whole-byte sequence per RFC 3629).
    /// On a malformed sequence -- bad lead byte, bad continuation byte,
    /// overlong encoding, surrogate, or code point > 0x10FFFF -- control
    /// branches to `fail`. On a truncated sequence (fewer than
    /// `8 * sequence_len` bits remaining) control also branches to `fail`,
    /// mirroring OTP's unified `THE_NON_VALUE` return.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1286` and the body at
    /// `erts/emulator/beam/emu/bs_instrs.tab:948-981` (`i_bs_get_utf8`),
    /// dispatching into `erts_bs_get_utf8` at `erl_bits.c:2115`.
    BsGetUtf8 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Destination register for the decoded code point (a small integer).
        dst: Register,
    },

    /// `bs_get_utf16 {fail, ms, flags, dst}` -- read one UTF-16-encoded code
    /// point (one 16-bit code unit, or a surrogate pair forming a
    /// supplementary character).
    ///
    /// Sibling of `bs_get_utf8`; the OTP genop is `bs_get_utf16 {Fail, Ms,
    /// Live, Flags, Dst}` (arity 5) and the loader rewrites it via the
    /// `get_utf16(...)` macro at `ops.tab:1291`. DREAM drops `Live` (GC
    /// hint) and keeps `Flags` because UTF-16 has an endianness choice
    /// (`BSF_LITTLE`).
    ///
    /// Reads 16 bits and, if those bits land in `0xD800..=0xDBFF`
    /// (high-surrogate range), an additional 16 bits expected to be a low
    /// surrogate (`0xDC00..=0xDFFF`). A lone low surrogate as the first
    /// word, a high surrogate not followed by a valid low surrogate, or a
    /// truncated buffer branches to `fail`.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1291`,
    /// `erts/emulator/beam/erl_bits.c:2210` (`erts_bs_get_utf16`).
    BsGetUtf16 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Endianness flags (only `little`/`native` carry meaning; UTF-16 has
        /// no signed form).
        flags: BsFieldFlags,
        /// Destination register for the decoded code point.
        dst: Register,
    },

    /// `bs_get_utf32 {fail, ms, flags, dst}` -- read one UTF-32-encoded code
    /// point (one 32-bit code unit, validated against the Unicode code-point
    /// range).
    ///
    /// OTP composes this opcode from `bs_get_integer2 size=32 unit=1` plus
    /// `i_bs_validate_unicode_retract` (`ops.tab:1296`): the integer read
    /// speculatively advances 32 bits, then the validate step retracts the
    /// position on a non-codepoint value. DREAM folds the read + validate
    /// into one variant whose interp handler uses commit-on-success -- no
    /// separate retract step needed because the position is never advanced
    /// unless the value validates.
    ///
    /// Endianness comes from `flags.little`/`native` (the same axis as
    /// UTF-16); `signed` is meaningless here (any negative interpretation
    /// would fail the codepoint validity check anyway) but is carried for
    /// `BsFieldFlags` uniformity. Validity is `0 <= cp <= 0x10FFFF` and not
    /// in the UTF-16 surrogate range `0xD800..=0xDFFF`.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1296-1303`,
    /// `erts/emulator/beam/erl_bits.c` (`validate_unicode_retract`).
    BsGetUtf32 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// Destination register for the decoded code point.
        dst: Register,
    },

    /// `bs_skip_utf8 {fail, ms}` -- decode one UTF-8 code point from the
    /// match context in `ms` and discard the value; advance the context on
    /// success, branch to `fail` on truncation or a malformed sequence.
    ///
    /// OTP's `ops.tab:1287` rewrites `bs_skip_utf8 Fail Ms Live Flags` into
    /// `i_bs_get_utf8 Ms Fail x` -- i.e. it routes through the same
    /// `erts_bs_get_utf8` body as `bs_get_utf8` but binds the result into
    /// the scratch X register. DREAM models the skip explicitly so the IR
    /// does not need a scratch-register convention: the dispatch helper
    /// performs the decode and only commits the context advance on success.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1287` and the
    /// `erts_bs_get_utf8` body at `erts/emulator/beam/erl_bits.c:2115`.
    BsSkipUtf8 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
    },

    /// `bs_skip_utf16 {fail, ms, flags}` -- decode one UTF-16 code point from
    /// the match context in `ms` and discard the value; advance the context on
    /// success, branch to `fail` on truncation or an invalid sequence.
    ///
    /// OTP's `emu/ops.tab:1292` rewrites `bs_skip_utf16 Fail Ms Unit Flags`
    /// into `bs_get_utf16 Fail Ms Unit Flags x` -- i.e. it routes through the
    /// same `erts_bs_get_utf16` body as `bs_get_utf16` but binds the result
    /// into the scratch X register. DREAM models the skip explicitly (same
    /// pattern as `BsSkipUtf8`) so the IR does not need a scratch-register
    /// convention.
    ///
    /// Endianness comes from `flags.little`/`native` (the same axis as
    /// `BsGetUtf16`). The Unit operand is dropped (always 8 for UTF-16).
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1292` and the
    /// `erts_bs_get_utf16` body at `erts/emulator/beam/erl_bits.c:2210`.
    BsSkipUtf16 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Endianness flags (only `little`/`native` carry meaning).
        flags: BsFieldFlags,
    },

    /// `bs_skip_utf32 {fail, ms, flags}` -- decode one UTF-32 code point from
    /// the match context in `ms` and discard the value; advance the context on
    /// success, branch to `fail` on truncation or an invalid codepoint.
    ///
    /// OTP's `emu/ops.tab:1305` rewrites `bs_skip_utf32 Fail Ms Live Flags`
    /// into `bs_get_integer2 Fail Ms Live i=32 u=1 Flags x |
    /// i_bs_validate_unicode_retract Fail x Ms` -- a speculative 32-bit read
    /// followed by a codepoint validation that retracts on failure. DREAM folds
    /// the read + validate into one variant with commit-on-success semantics
    /// (same strategy as `BsGetUtf32`).
    ///
    /// Endianness comes from `flags.little`/`native`. Validity is
    /// `0 <= cp <= 0x10FFFF` and not in the surrogate range `0xD800..=0xDFFF`.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1305` and the
    /// `erts_bs_get_utf32`/`validate_unicode_retract` bodies at
    /// `erts/emulator/beam/erl_bits.c`.
    BsSkipUtf32 {
        /// Failure label.
        fail: Label,
        /// Match-context register operand.
        ms: Operand,
        /// Endianness flags (only `little`/`native` carry meaning).
        flags: BsFieldFlags,
    },

    /// `bs_init_writable` -- initialise a writable binary in X(0).
    ///
    /// Zero-operand opcode. On entry X(0) holds the desired initial capacity
    /// (a small integer hint); on return X(0) holds a fresh, empty binary.
    /// The surrounding code is shaped as `move Size, X(0); bs_init_writable;
    /// move X(0), Dst` -- the size hint is consumed and the result lands in
    /// X(0) so the next `move` can place it in the real destination register
    /// (`beam_ssa_codegen.erl:2368` `cg_instr(bs_init_writable, Args, Dst)`).
    ///
    /// In C BEAM this allocates a refc binary with `apparent_size=0` and
    /// `orig_size` rounded up from `Size`, marked `BIN_FLAG_WRITABLE` so
    /// subsequent `bs_create_bin` segments with `private_append` can mutate
    /// the same buffer in-place (`bs_instrs.tab:285` `erts_bs_init_writable`).
    ///
    /// DREAM retains the accepted size hint as writable-binary capacity.
    /// The selected runtime installs one owner-qualified active descriptor;
    /// the default runtime retains the same current-writer and pin lifecycle
    /// in its binary cohort. A following `private_append` can continue that
    /// allocation while X(0) still exposes an empty value
    /// (`apparent_size=0`) on return.
    ///
    /// OTP source: `erts/emulator/beam/emu/ops.tab:1321` (`bs_init_writable`)
    /// and `erts/emulator/beam/emu/bs_instrs.tab:285` (the emulator body).
    BsInitWritable,

    // -----------------------------------------------------------------------
    // Float-arithmetic opcode family
    //
    // BEAM evaluates float expressions in a separate float-register bank. The
    // compiler emits `fconv`/`fmove` to load operands into float registers,
    // runs `fadd`/`fsub`/`fmul`/`fdiv`/`fnegate` between them, then `fmove`s the
    // boxed result back into an X/Y register. The FP-exception model is
    // per-operation: each arithmetic op checks `erts_isfinite` on its result
    // and raises `error:badarith` (NOT an IEEE infinity/NaN) on overflow,
    // division-by-zero, or any non-finite result.
    //
    // OTP source: `erts/emulator/beam/emu/float_instrs.tab` (`fconv`, `fadd`,
    // `i_fadd` `FLOAT_OP` + `BADARITH0`); `ops.tab:1329-1338` maps the genop
    // forms to the internal ops. The deprecated `fclearerror`/`fcheckerror`
    // bracket (genop 94/95) is NOT emitted by the OTP 24+ compiler -- the
    // finite-check is inline per op -- so DREAM implements neither.
    // -----------------------------------------------------------------------
    /// `fconv {src, dst}` -- convert a term (`src`) into float register `dst`.
    ///
    /// `src` may be an integer (small or big), a float, or any other term.
    /// A small/big integer is converted to a double; a float is loaded as-is;
    /// any non-number raises `error:badarith`.
    ///
    /// OTP source: `float_instrs.tab` `fconv` (the `is_small`/`is_big`/
    /// `is_float` cases, else `BADARITH0`).
    Fconv {
        /// Source term operand (register or literal).
        src: Operand,
        /// Destination float register.
        dst: FReg,
    },

    /// `fmove {src, dst}` -- load a term/float-literal into a float register.
    ///
    /// This is the `fload` direction of BEAM's `fmove` (`ops.tab:1338`:
    /// `fmove Arg=dq Dst=l => fload`). Unlike `fconv`, `fmove`-into-FR does no
    /// type coercion or error checking: it is only emitted for operands the
    /// compiler already knows are floats (float literals, or values already
    /// guaranteed float). A non-float term here is a miscompile, not a runtime
    /// `badarith`.
    ///
    /// OTP source: `float_instrs.tab` `fload` (`LOAD_DOUBLE`).
    FmoveToFReg {
        /// Source operand (a float literal, or a register holding a float).
        src: Operand,
        /// Destination float register.
        dst: FReg,
    },

    /// `fmove {src, dst}` -- box a float register back into an X/Y register.
    ///
    /// This is the `fstore` direction of BEAM's `fmove` (`ops.tab:1337`:
    /// `fmove Arg=l Dst=d => fstore`). It allocates a boxed float on the heap
    /// (a `Repr::Float` term) and stores it into the destination register. The
    /// compiler emits a `test_heap {floats, N}` before the `fmove`-out to
    /// reserve heap, so this never fails for lack of space in DREAM's model.
    ///
    /// OTP source: `float_instrs.tab` `fstore` (`PUT_DOUBLE` + `make_float`).
    FmoveFromFReg {
        /// Source float register.
        src: FReg,
        /// Destination term register.
        dst: Register,
    },

    /// `fadd {fail, a, b, dst}` -- `dst = a + b` between float registers.
    ///
    /// Raises `error:badarith` if the result is not finite (overflow ->
    /// +/-inf). The `fail` operand is `Label::NO_FAIL` in practice (float ops
    /// trap rather than branch); it is carried for shape fidelity.
    ///
    /// OTP source: `float_instrs.tab` `i_fadd` -> `FLOAT_OP(+)` -> `BADARITH0`
    /// on `!erts_isfinite`.
    Fadd {
        /// Failure label (always `Label::NO_FAIL` from the OTP 24+ compiler).
        fail: Label,
        /// Left float-register operand.
        a: FReg,
        /// Right float-register operand.
        b: FReg,
        /// Destination float register.
        dst: FReg,
    },

    /// `fsub {fail, a, b, dst}` -- `dst = a - b`. See [`Instruction::Fadd`].
    ///
    /// OTP source: `float_instrs.tab` `i_fsub`.
    Fsub {
        /// Failure label (always `Label::NO_FAIL` from the OTP 24+ compiler).
        fail: Label,
        /// Left float-register operand.
        a: FReg,
        /// Right float-register operand.
        b: FReg,
        /// Destination float register.
        dst: FReg,
    },

    /// `fmul {fail, a, b, dst}` -- `dst = a * b`. See [`Instruction::Fadd`].
    ///
    /// OTP source: `float_instrs.tab` `i_fmul`.
    Fmul {
        /// Failure label (always `Label::NO_FAIL` from the OTP 24+ compiler).
        fail: Label,
        /// Left float-register operand.
        a: FReg,
        /// Right float-register operand.
        b: FReg,
        /// Destination float register.
        dst: FReg,
    },

    /// `fdiv {fail, a, b, dst}` -- `dst = a / b`. See [`Instruction::Fadd`].
    ///
    /// Division by zero produces a non-finite result, which the finite-check
    /// turns into `error:badarith` -- DREAM does NOT produce an IEEE infinity,
    /// matching OTP (`1.0 / 0.0` -> `** exception error: badarith`).
    ///
    /// OTP source: `float_instrs.tab` `i_fdiv`.
    Fdiv {
        /// Failure label (always `Label::NO_FAIL` from the OTP 24+ compiler).
        fail: Label,
        /// Numerator float-register operand.
        a: FReg,
        /// Denominator float-register operand.
        b: FReg,
        /// Destination float register.
        dst: FReg,
    },

    /// `fnegate {fail, src, dst}` -- `dst = -src`.
    ///
    /// OTP does no finite-check here (flipping the sign of a finite float is
    /// always finite); DREAM matches.
    ///
    /// OTP source: `float_instrs.tab` `i_fnegate`.
    Fnegate {
        /// Failure label (always `Label::NO_FAIL` from the OTP 24+ compiler).
        fail: Label,
        /// Source float register.
        src: FReg,
        /// Destination float register.
        dst: FReg,
    },

    // -----------------------------------------------------------------------
    // Additional type tests and exception operations
    // -----------------------------------------------------------------------
    /// `is_ne_exact {fail, a, b}` -- not-equal-exact guard (BEAM `=/=`).
    ///
    /// Branches to `fail` if `a =:= b` (i.e. they are exactly equal).
    /// The inverse of `is_eq_exact`.
    ///
    /// OTP source: `erts/emulator/beam/emu/bif_instrs.tab` opcode 44.
    IsNeExact {
        /// Branch target when `a =:= b`.
        fail: Label,
        /// Left operand.
        a: Operand,
        /// Right operand.
        b: Operand,
    },

    /// `is_eq {fail, a, b}` -- structural equality guard (BEAM `==`).
    ///
    /// Branches to `fail` if `a /= b` under BEAM's `==` semantics (numeric
    /// coercion: `1 == 1.0`).  Distinct from `is_eq_exact` (`=:=`).
    ///
    /// OTP source: opcode 41.
    IsEq {
        /// Branch target on failure.
        fail: Label,
        /// Left operand.
        a: Operand,
        /// Right operand.
        b: Operand,
    },

    /// `is_ne {fail, a, b}` -- structural inequality guard (BEAM `/=`).
    ///
    /// Branches to `fail` if `a == b` under BEAM `==` semantics.
    ///
    /// OTP source: opcode 42.
    IsNe {
        /// Branch target on failure.
        fail: Label,
        /// Left operand.
        a: Operand,
        /// Right operand.
        b: Operand,
    },

    /// `is_float {fail, src}` -- float type-test guard.
    ///
    /// Branches to `fail` if `src` is not a float.
    ///
    /// OTP source: opcode 46.
    IsFloat {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_number {fail, src}` -- number type-test guard (integer or float).
    ///
    /// Branches to `fail` if `src` is neither an integer nor a float.
    ///
    /// OTP source: opcode 47.
    IsNumber {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_reference {fail, src}` -- reference type-test guard.
    ///
    /// Branches to `fail` if `src` is not a reference.
    ///
    /// OTP source: opcode 50.
    IsReference {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_port {fail, src}` -- port type-test guard.
    ///
    /// Branches to `fail` if `src` is not a port.
    ///
    /// OTP source: opcode 51.
    IsPort {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_binary {fail, src}` -- binary type-test guard.
    ///
    /// Branches to `fail` if `src` is not a binary.
    ///
    /// OTP source: opcode 53.
    IsBinary {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_function {fail, src}` -- function type-test guard (any arity).
    ///
    /// Branches to `fail` if `src` is not a fun.
    ///
    /// OTP source: opcode 77.
    IsFunction {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `is_function2 {fail, src, arity}` -- function type-test guard with arity check.
    ///
    /// Branches to `fail` if `src` is not a fun of exactly `arity` arguments.
    ///
    /// OTP source: opcode 115.
    IsFunction2 {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
        /// Required arity.
        arity: Operand,
    },

    /// `is_boolean {fail, src}` -- boolean atom type-test guard.
    ///
    /// Branches to `fail` if `src` is not the atom `true` or `false`.
    ///
    /// OTP source: opcode 114.
    IsBoolean {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `badmatch {src}` -- raise `error:{badmatch, Src}`.
    ///
    /// Emitted when a pattern match fails in a function body (not a guard).
    /// The exception is an ordinary `error` class exception, so `catch` and
    /// `try ... catch error:E` both see it.
    ///
    /// OTP source: `erts/emulator/beam/emu/instrs.tab` `badmatch/1`.
    /// Semantics: `c_p->fvalue = $Src; c_p->freason = BADMATCH;`
    Badmatch {
        /// The value that failed the match.
        src: Operand,
    },

    /// `raw_raise` -- re-raise the current exception from `X[0]`/`X[1]`/`X[2]`.
    ///
    /// Used in `gen_statem` and other OTP modules to re-raise exceptions
    /// from within `try...catch` handlers.
    ///
    /// `X[0]` = class atom (error/exit/throw), `X[1]` = reason, `X[2]` = stacktrace.
    ///
    /// OTP source: opcode 161.
    RawRaise,

    /// `build_stacktrace` -- replace `X[0]` with a proper stacktrace list.
    ///
    /// Takes the saved raw stacktrace from `X[0]` and builds a proper
    /// `[{Mod,Fun,Arity,Loc}]` list from it.
    ///
    /// The interpreter materializes caught stacktraces at the exception
    /// boundary, so this marker preserves the value already in `X[0]`.
    ///
    /// OTP source: opcode 160.
    BuildStacktrace,

    /// `get_hd {src, dst}` -- extract the head of a cons cell (already present
    /// as `GetHd` but this records the alias for `is_bitstring`).
    ///
    /// `is_bitstring {fail, src}` -- bitstring (binary or sub-binary) test.
    ///
    /// Branches to `fail` if `src` is neither a binary nor a sub-binary.
    ///
    /// OTP source: opcode 129 (`is_bitstr/2`).
    IsBitstring {
        /// Branch target on failure.
        fail: Label,
        /// The value to test.
        src: Operand,
    },

    /// `try_case_end {src}` -- raise `error:{try_clause, Src}`.
    ///
    /// Emitted when a `try` expression's `of` clauses all fail to match.
    /// Equivalent to `erlang:error({try_clause, Src})`.
    ///
    /// OTP source: opcode 107 (`try_case_end/1`).
    TryCaseEnd {
        /// The value that failed to match any try-of clause.
        src: Operand,
    },

    /// `if_end` -- raise `error:if_clause`.
    ///
    /// Emitted when no `if` clause matches. Equivalent to
    /// `erlang:error(if_clause)`.
    ///
    /// OTP source: opcode 73 (`if_end/0`).
    IfEnd,
}

impl Instruction {
    /// Visit every concrete label this instruction can transfer to.
    ///
    /// [`Label::NO_FAIL`] is not a concrete target. Depending on the opcode it
    /// denotes an exception outcome or a statically absent failure, so it is
    /// not visited.
    ///
    /// The match is exhaustive on purpose. A new variant carrying a `Label`
    /// does not compile until it is classified here. Lowering uses the same
    /// visitor to reject branch targets that do not exist.
    pub fn visit_label_targets(&self, visit: &mut impl FnMut(Label)) {
        let mut visit_target = |label| {
            if label != Label::NO_FAIL {
                visit(label);
            }
        };
        match self {
            Instruction::SelectVal { fail, cases, .. } => {
                visit_target(*fail);
                for (_, label) in cases {
                    visit_target(*label);
                }
            }
            Instruction::SelectTupleArity { fail, cases, .. } => {
                visit_target(*fail);
                for (_, label) in cases {
                    visit_target(*label);
                }
            }
            Instruction::BsStartMatch4 { mode, .. } | Instruction::BsStartMatch3 { mode, .. } => {
                if let Some(label) = mode.branch_label() {
                    visit_target(label);
                }
            }
            Instruction::IsEqExact { fail, .. }
            | Instruction::IsGe { fail, .. }
            | Instruction::IsLt { fail, .. }
            | Instruction::IsInteger { fail, .. }
            | Instruction::IsAtom { fail, .. }
            | Instruction::GcBif2 { fail, .. }
            | Instruction::GcBif1 { fail, .. }
            | Instruction::GcBif3 { fail, .. }
            | Instruction::Bif2 { fail, .. }
            | Instruction::Bif1 { fail, .. }
            | Instruction::Bif3 { fail, .. }
            | Instruction::IsTaggedTuple { fail, .. }
            | Instruction::IsPid { fail, .. }
            | Instruction::IsList { fail, .. }
            | Instruction::IsNil { fail, .. }
            | Instruction::IsAnyNativeRecord { fail, .. }
            | Instruction::IsNativeRecord { fail, .. }
            | Instruction::GetRecordElements { fail, .. }
            | Instruction::IsRecordAccessible { fail, .. }
            | Instruction::GetRecordField { fail, .. }
            | Instruction::PutRecord { fail, .. }
            | Instruction::LoopRec { fail, .. }
            | Instruction::GetMapElements { fail, .. }
            | Instruction::HasMapFields { fail, .. }
            | Instruction::PutMapAssoc { fail, .. }
            | Instruction::PutMapExact { fail, .. }
            | Instruction::IsMap { fail, .. }
            | Instruction::IsTuple { fail, .. }
            | Instruction::IsNonemptyList { fail, .. }
            | Instruction::Catch { fail, .. }
            | Instruction::Try { fail, .. }
            | Instruction::TestArity { fail, .. }
            | Instruction::BsMatch { fail, .. }
            | Instruction::BsSkipBits2 { fail, .. }
            | Instruction::BsTestTail2 { fail, .. }
            | Instruction::BsMatchString { fail, .. }
            | Instruction::BsGetInteger2 { fail, .. }
            | Instruction::BsGetFloat2 { fail, .. }
            | Instruction::BsGetBinary2 { fail, .. }
            | Instruction::BsCreateBin { fail, .. }
            | Instruction::BsGetUtf8 { fail, .. }
            | Instruction::BsGetUtf16 { fail, .. }
            | Instruction::BsGetUtf32 { fail, .. }
            | Instruction::BsSkipUtf8 { fail, .. }
            | Instruction::BsSkipUtf16 { fail, .. }
            | Instruction::BsSkipUtf32 { fail, .. }
            | Instruction::Fadd { fail, .. }
            | Instruction::Fsub { fail, .. }
            | Instruction::Fmul { fail, .. }
            | Instruction::Fdiv { fail, .. }
            | Instruction::Fnegate { fail, .. }
            | Instruction::IsNeExact { fail, .. }
            | Instruction::IsEq { fail, .. }
            | Instruction::IsNe { fail, .. }
            | Instruction::IsFloat { fail, .. }
            | Instruction::IsNumber { fail, .. }
            | Instruction::IsReference { fail, .. }
            | Instruction::IsPort { fail, .. }
            | Instruction::IsBinary { fail, .. }
            | Instruction::IsFunction { fail, .. }
            | Instruction::IsFunction2 { fail, .. }
            | Instruction::IsBoolean { fail, .. }
            | Instruction::IsBitstring { fail, .. } => visit_target(*fail),
            Instruction::Call { label, .. }
            | Instruction::CallOnly { label, .. }
            | Instruction::Jump { label, .. } => visit_target(*label),
            Instruction::LoopRecEnd { start, .. }
            | Instruction::Wait { start, .. }
            | Instruction::WaitTimeout { start, .. } => visit_target(*start),
            // No branch target.
            Instruction::MakeFun3(_)
            | Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::NifStartBifIntercept { .. }
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Allocate { .. }
            | Instruction::AllocateHeap { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::Bif0 { .. }
            | Instruction::PutList { .. }
            | Instruction::PutTuple { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::Swap { .. }
            | Instruction::TestHeap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Send
            | Instruction::RemoveMessage
            | Instruction::CaseEnd { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::Timeout
            | Instruction::BadRecord { .. }
            | Instruction::CatchEnd { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::Raise { .. }
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsGetTail { .. }
            | Instruction::BsGetPosition { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsInitWritable
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::FmoveFromFReg { .. }
            | Instruction::Badmatch { .. }
            | Instruction::RawRaise
            | Instruction::BuildStacktrace
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {}
        }
    }
}

// ---------------------------------------------------------------------------
// BsMatchCommand
// ---------------------------------------------------------------------------

/// One command in a `bs_match` command list.
///
/// The `bs_match` opcode (OTP 25+) folds a whole pattern-match sequence into
/// a single instruction whose third operand is a list of these commands,
/// executed left-to-right against the match context.
///
/// Commands `utf8`/`utf16`/`utf32` do not appear in OTP 29 `bs_match` command
/// lists: UTF segments are emitted as standalone `bs_get_utf*` opcodes by the
/// OTP 29 compiler. The variants are modelled here for completeness, so a
/// future compiler that folds them into a command list lowers without a schema
/// change.
#[derive(Debug, Clone, PartialEq)]
pub enum BsMatchCommand {
    /// The command list cannot match because an encoded bit count, or a fixed
    /// field's `size * unit`, exceeds the largest count this VM can represent.
    ///
    /// OTP's loader retags an out-of-word compact-term operand as `TAG_o`, and
    /// its `bs_test_tail2` transform rewrites that command to the failure jump.
    /// A fixed command product past the match-context position domain is
    /// equally unsatisfiable. This operand-free variant preserves both
    /// outcomes without retaining or truncating the impossible count. Commands
    /// after it are unreachable.
    NeverMatches,
    /// `{ensure_at_least, Size, Unit}` -- fail unless at least `size` bits
    /// remain and the residue after that prefix is a multiple of `unit`. OTP
    /// `i_bs_ensure_bits_unit`.
    EnsureAtLeast {
        /// Minimum bits required.
        size: u64,
        /// Unit constraining the remaining residue after `size` bits.
        unit: u32,
    },
    /// `{ensure_exactly, Stride}` -- fail unless exactly `stride` bits remain.
    /// OTP `i_bs_ensure_bits`.
    EnsureExactly {
        /// Exact number of bits that must remain.
        stride: u64,
    },
    /// `{integer, Live, Flags, Size, Unit, Dst}` -- extract `size * unit` bits
    /// as an integer into `dst`. OTP `i_bs_get_fixed_integer` /
    /// `i_bs_extract_integer`.
    Integer {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field flags (signed / endianness).
        flags: BsFieldFlags,
        /// Field size in units. Loader-produced commands have a `size * unit`
        /// product representable by the runtime match-context index.
        size: u64,
        /// Bits per unit.
        unit: u32,
        /// Destination register.
        dst: Register,
    },
    /// `{binary, Live, Flags, Size, Unit, Dst}` -- extract `size * unit` bits
    /// as a sub-binary into `dst`. A `size` of `all` (`None`) extracts the
    /// remaining bits. OTP `i_bs_get_fixed_binary` / `i_bs_get_binary_all2`.
    Binary {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field flags (endianness; not meaningful for binaries but carried).
        flags: BsFieldFlags,
        /// Field size in units; `None` means "all remaining" (`all`). A fixed
        /// loader-produced size has a `size * unit` product representable by
        /// the runtime match-context index.
        size: Option<u64>,
        /// Bits per unit.
        unit: u32,
        /// Destination register.
        dst: Register,
    },
    /// `{'=:=', nil, Bits, Value}` -- read `bits` bits and require they equal
    /// the literal `value`. OTP `i_bs_eq`.
    Eq {
        /// Number of bits to compare.
        bits: u64,
        /// Expected literal value.
        value: i64,
    },
    /// `{skip, Stride}` -- advance the position by `stride` bits without
    /// extracting. OTP `i_bs_skip`.
    Skip {
        /// Bits to skip.
        stride: u64,
    },
    /// `{get_tail, Live, Unit, Dst}` -- bind the remaining bits as a sub-binary
    /// into `dst`.
    ///
    /// The middle field is the bits-per-`Unit`, not a register: OTP codegen
    /// emits it via `bs_translate_instr({bs_ensured_get_tail,Live,Ctx,Unit,
    /// Dst}) -> {get_tail,Live,Unit,Dst}` (`beam_ssa_codegen.erl`).
    /// `beam_disasm.erl`'s `resolve_bs_match_commands` happens to name the
    /// same positional field `Src` in its clause head, but it is the unit
    /// count; the emulator and JIT generators both discard it (they read
    /// only `Ctx`/`current[0]` and `Dst`/`current[2]`).
    GetTail {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Encoded unit field. OTP validation and generated code obtain the
        /// result unit from the current match-context type and ignore this
        /// command operand.
        unit: u32,
        /// Destination register for the tail binary.
        dst: Register,
    },
    /// `{utf8, Live, Flags, Dst}` -- decode one UTF-8 code point from the
    /// match context and store the codepoint integer in `dst`.
    ///
    /// Mirrors `BsGetUtf8` but folded into a `bs_match` command list.
    /// The OTP 29 compiler emits standalone `bs_get_utf8` opcodes instead;
    /// this variant is here for forward-compat.
    Utf8 {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field flags (endianness hints; not meaningful for UTF-8 but
        /// carried through for symmetry with utf16/utf32).
        flags: BsFieldFlags,
        /// Destination register for the decoded codepoint.
        dst: Register,
    },
    /// `{utf16, Live, Flags, Dst}` -- decode one UTF-16 code point.
    ///
    /// Big-endian by default; `flags.little = true` selects little-endian.
    Utf16 {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field flags (endianness).
        flags: BsFieldFlags,
        /// Destination register for the decoded codepoint.
        dst: Register,
    },
    /// `{utf32, Live, Flags, Dst}` -- read 32 bits and validate as a Unicode
    /// scalar value.
    ///
    /// Big-endian by default; `flags.little = true` selects little-endian.
    Utf32 {
        /// Live X-register prefix required by OTP validation and GC.
        live: u32,
        /// Field flags (endianness).
        flags: BsFieldFlags,
        /// Destination register for the decoded codepoint.
        dst: Register,
    },
}

/// Field flags for a `bs_match` integer/binary command.
///
/// Decoded from the raw `BSF_*` bitfield. Carried into the interpreter, which
/// maps it onto `dreamvm_term::FieldFlags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BsFieldFlags {
    /// Little-endian (`BSF_LITTLE`).
    pub little: bool,
    /// Signed two's-complement (`BSF_SIGNED`).
    pub signed: bool,
    /// Native endianness (`BSF_NATIVE`).
    pub native: bool,
}

impl BsFieldFlags {
    /// Decode from the raw `BSF_*` bitfield.
    pub fn from_bits(bits: u64) -> Self {
        BsFieldFlags {
            little: bits & 0x02 != 0,
            signed: bits & 0x04 != 0,
            native: bits & 0x10 != 0,
        }
    }
}

// ---------------------------------------------------------------------------
// BsConstructSegment
// ---------------------------------------------------------------------------

/// One segment in a `bs_create_bin` construction list.
///
/// Each segment contributes a field of bits to the binary under
/// construction. The op-list is a flat sequence of 6-operand groups
/// `[Type, Seg, Unit, Flags, Val, Size]`, where `Type` is an atom selecting
/// the variant below. `Unit`-vs-`Size` bookkeeping is folded into the typed
/// fields here.
///
/// `Seg` is the source-level segment number the compiler bakes into the
/// instruction. It is preserved in [`Self::seg`] (rather than discarded)
/// because OTP reports it verbatim as the `Segment` field of the EEP-54
/// `cause` tuple (`{Segment, Type, Error, Value}`). The compiler merges
/// adjacent literal segments (`<<"ab", 1, 2, X::binary>>` becomes one
/// `string` then one `binary`), so a position computed from the post-merge
/// segment list would under-count; the baked `Seg` carries the original
/// source position.
///
/// The `signed` flag is intentionally absent: it is meaningless for
/// construction (two's-complement bit layout is identical) and the compiler
/// drops it from `bs_create_bin` segments.
#[derive(Debug, Clone, PartialEq)]
pub enum BsConstructSegment {
    /// `{integer, ...}` -- put `size * unit` bits of an integer value.
    Integer {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// Field size operand (a literal count or a register holding one).
        size: Operand,
        /// Bits per unit.
        unit: u32,
        /// The integer value to encode.
        value: Operand,
    },
    /// `{binary, ...}` -- put a whole binary, or a fixed `size * unit`-bit
    /// prefix. `size` is `None` for the `all` case.
    Binary {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// Field size in units; `None` means "all of the source binary".
        size: Option<Operand>,
        /// Bits per unit.
        unit: u32,
        /// The source binary value.
        value: Operand,
    },
    /// `{utf8, ...}` -- put a UTF-8 encoded codepoint.
    Utf8 {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// The codepoint value.
        value: Operand,
    },
    /// `{utf16, ...}` -- put a UTF-16 encoded codepoint.
    Utf16 {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// The codepoint value.
        value: Operand,
    },
    /// `{utf32, ...}` -- put a UTF-32 encoded codepoint.
    Utf32 {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// The codepoint value.
        value: Operand,
    },
    /// `{float, ...}` -- put `size * unit` bits of an IEEE-754 float.
    Float {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// Endianness flags.
        flags: BsFieldFlags,
        /// Field size operand (typically the literal 16/32/64).
        size: Operand,
        /// Bits per unit.
        unit: u32,
        /// The float (or integer) value to encode.
        value: Operand,
    },
    /// `{string, ...}` -- put a literal string's raw bytes.
    String {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// The literal bytes.
        bytes: Vec<u8>,
    },
    /// `{append, ...}` / `{private_append, ...}` -- seed the buffer from an
    /// existing binary (`<<Acc/binary, ...>>`).
    ///
    /// `private` is `true` for `private_append`: the OTP compiler has proven
    /// that no other binding holds a reference to this binary at the append
    /// site (SSA uniqueness). The dispatch layer uses this to TAKE the value
    /// from the source register rather than cloning it, eliminating the
    /// O(current_size) copy and enabling the buffer-coalescing fast path for
    /// hot `<<Acc/binary, X>>` loops.
    ///
    /// For `append` (non-private) the value is cloned as usual: another
    /// binding may alias the same binary, so destructive reuse is unsafe.
    ///
    /// OTP source: `beam_ssa_codegen.erl` `cg_bs_put`: the `private_append`
    /// case is emitted when the SSA variable is used exactly once after the
    /// `bs_create_bin` that owns it.
    Append {
        /// Source-level segment number (the baked `Seg` operand).
        seg: u32,
        /// The source binary to prepend.
        value: Operand,
        /// Bits per unit. 8 for `<<Acc/binary, ...>>` (the source must be
        /// byte-aligned -- a sub-byte source raises `badarg`); 1 for
        /// `<<Acc/bitstring, ...>>` (any bit length is accepted).
        unit: u32,
        /// `true` when the OTP compiler proved single-owner (`private_append`).
        private: bool,
    },
}

impl BsConstructSegment {
    /// The source-level segment number the compiler baked into this segment
    /// (the `Seg` operand). Reported verbatim as the `Segment` field of OTP's
    /// `format_bs_fail` `cause` tuple.
    pub fn seg(&self) -> u32 {
        match self {
            BsConstructSegment::Integer { seg, .. }
            | BsConstructSegment::Binary { seg, .. }
            | BsConstructSegment::Utf8 { seg, .. }
            | BsConstructSegment::Utf16 { seg, .. }
            | BsConstructSegment::Utf32 { seg, .. }
            | BsConstructSegment::Float { seg, .. }
            | BsConstructSegment::String { seg, .. }
            | BsConstructSegment::Append { seg, .. } => *seg,
        }
    }
}

// Re-export BifResolver from dreamvm-term so callers only need to import
// from dreamvm-ir.
pub use dreamvm_term::BifResolver;

#[cfg(test)]
mod tests;
