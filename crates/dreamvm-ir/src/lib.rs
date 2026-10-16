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
mod execution;
mod lower;
mod relocatable;
mod semantic;
mod type_facts;

pub use analysis::{FunctionInstructionRange, InstructionFlow};
pub use execution::{
    CompilerExecutionBinding, CompilerExecutionBindingError, CompilerExecutionIr,
    ExecutionInstruction, ExecutionStatepoint, ExecutionStatepointFacts,
};

pub use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
pub use lower::lower;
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
pub use type_facts::{
    FactBound, OperandFactKey, OperandRole, OperandTypeFact, OperandTypeFacts, TypeFactKind,
    project_fact,
};

use std::cell::RefCell;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Arc, OnceLock};

use dreamvm_term::BifRef;
use erly_symbols::{Atom, Mfa};
use rustc_hash::{FxBuildHasher, FxHashSet};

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

/// Process-local identity of one portable module image.
///
/// Numeric atom loci have meaning only inside the image that minted them.
/// Carrying this private brand in every locus makes a same-ordinal crossover
/// reject before lookup instead of selecting another module's atom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PortableAtomImageId(NonZeroU64);

impl PortableAtomImageId {
    fn mint() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("portable module atom image identity exhausted");
        Self(NonZeroU64::new(value).expect("portable image identities start at one"))
    }
}

/// Process-local identity of one portable module term image.
///
/// Term loci use the same private-brand rule as atom loci: an ordinal alone
/// never identifies an entry, because another module image may carry a
/// different value at that ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PortableTermImageId(NonZeroU32);

impl PortableTermImageId {
    fn mint() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};

        static NEXT: AtomicU32 = AtomicU32::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("portable module term image identity exhausted");
        Self(NonZeroU32::new(value).expect("portable image identities start at one"))
    }
}

/// Opaque atom locus in one [`PortableModuleAtomImage`].
///
/// Executable IR stores this module-relative value instead of a VM-packed
/// [`dreamvm_term::AtomIndex`]. The canonical atom identity lives once in the
/// module image and activation resolves it independently in each destination
/// VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleAtomIndex {
    image: PortableAtomImageId,
    ordinal: u32,
}

impl ModuleAtomIndex {
    pub(crate) const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

/// Complete immutable canonical atom image for one [`DreamModule`].
///
/// Entries are unique canonical identities in first-occurrence order. Equal
/// names reuse one locus, unlike term-image roots whose distinct source LitT
/// positions remain distinct even when their values compare equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableModuleAtomImage {
    id: PortableAtomImageId,
    atoms: Arc<[Atom]>,
}

impl PortableModuleAtomImage {
    /// Retain one exact ordered image, rejecting duplicate identities.
    ///
    /// # Errors
    ///
    /// Returns an error when the image is too large, its bookkeeping storage
    /// cannot be reserved, or one canonical identity occurs more than once.
    pub fn new(atoms: Vec<Atom>) -> Result<Self, IrError> {
        u32::try_from(atoms.len()).map_err(|_| IrError::ModuleAtomImageIndexOverflow)?;
        let mut seen = FxHashSet::default();
        seen.try_reserve(atoms.len())
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        for atom in &atoms {
            if !seen.insert(atom.clone()) {
                return Err(IrError::DuplicateModuleAtom(atom.as_str().to_owned()));
            }
        }
        Ok(Self {
            id: PortableAtomImageId::mint(),
            atoms: atoms.into(),
        })
    }

    /// Build an image while retaining the first occurrence of each identity.
    ///
    /// # Errors
    ///
    /// Returns an error when the image is too large or its bookkeeping
    /// storage cannot be reserved.
    pub fn deduplicated(atoms: impl IntoIterator<Item = Atom>) -> Result<Self, IrError> {
        let builder = PortableAtomImageBuilder::new();
        for atom in atoms {
            builder.intern(&atom)?;
        }
        Ok(builder.finish())
    }

    /// Number of canonical atoms retained by this module.
    #[must_use]
    pub fn len(&self) -> usize {
        self.atoms.len()
    }

    /// Whether the module carries no canonical atoms.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    /// Resolve a locus minted by this exact image.
    #[must_use]
    pub fn get(&self, index: ModuleAtomIndex) -> Option<&Atom> {
        if index.image != self.id {
            return None;
        }
        self.atoms.get(index.ordinal as usize)
    }

    /// Project one exact-image locus through an equally dense activated image.
    ///
    /// This is the only runtime projection of the private ordinal. It rejects
    /// a foreign locus or a value image whose extent differs from this atom
    /// image before indexing, so callers cannot accidentally pair coordinates
    /// and values from different module generations.
    #[doc(hidden)]
    #[must_use]
    pub fn project_dense<'values, T>(
        &self,
        index: ModuleAtomIndex,
        values: &'values [T],
    ) -> Option<&'values T> {
        if values.len() != self.atoms.len() || index.image != self.id {
            return None;
        }
        values.get(index.ordinal as usize)
    }

    /// Find the locus for one canonical identity in this image.
    #[must_use]
    pub fn locus_of(&self, atom: &Atom) -> Option<ModuleAtomIndex> {
        let ordinal = self.atoms.iter().position(|candidate| candidate == atom)?;
        Some(ModuleAtomIndex {
            image: self.id,
            ordinal: u32::try_from(ordinal).ok()?,
        })
    }

    /// Iterate canonical identities in image order.
    pub fn iter(&self) -> std::slice::Iter<'_, Atom> {
        self.atoms.iter()
    }

    pub(crate) fn shared_atoms(&self) -> Arc<[Atom]> {
        Arc::clone(&self.atoms)
    }

    /// Iterate every qualified locus in image order.
    pub fn indices(&self) -> impl ExactSizeIterator<Item = ModuleAtomIndex> + '_ {
        (0..self.atoms.len()).map(|ordinal| ModuleAtomIndex {
            image: self.id,
            ordinal: ordinal as u32,
        })
    }

    pub(crate) fn locus_at(&self, ordinal: u32) -> Option<ModuleAtomIndex> {
        ((ordinal as usize) < self.atoms.len()).then_some(ModuleAtomIndex {
            image: self.id,
            ordinal,
        })
    }
}

pub(crate) struct PortableAtomImageBuilder {
    id: PortableAtomImageId,
    atoms: RefCell<Vec<Atom>>,
    loci: RefCell<rustc_hash::FxHashMap<Atom, ModuleAtomIndex>>,
}

impl PortableAtomImageBuilder {
    pub(crate) fn new() -> Self {
        Self {
            id: PortableAtomImageId::mint(),
            atoms: RefCell::new(Vec::new()),
            loci: RefCell::new(rustc_hash::FxHashMap::default()),
        }
    }

    pub(crate) fn intern(&self, atom: &Atom) -> Result<ModuleAtomIndex, IrError> {
        if let Some(index) = self.loci.borrow().get(atom) {
            return Ok(*index);
        }
        let mut atoms = self.atoms.borrow_mut();
        let mut loci = self.loci.borrow_mut();
        let ordinal =
            u32::try_from(atoms.len()).map_err(|_| IrError::ModuleAtomImageIndexOverflow)?;
        let index = ModuleAtomIndex {
            image: self.id,
            ordinal,
        };
        atoms
            .try_reserve(1)
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        loci.try_reserve(1)
            .map_err(|_| IrError::ModuleAtomImageStorage)?;
        atoms.push(atom.clone());
        loci.insert(atom.clone(), index);
        Ok(index)
    }

    pub(crate) fn resolve(&self, index: ModuleAtomIndex) -> Atom {
        assert_eq!(index.image, self.id, "foreign lowering atom locus");
        self.atoms.borrow()[index.ordinal as usize].clone()
    }

    pub(crate) fn finish(self) -> PortableModuleAtomImage {
        PortableModuleAtomImage {
            id: self.id,
            atoms: self.atoms.into_inner().into(),
        }
    }
}

/// One portable module value selected by executable IR.
///
/// Process-independent scalar values remain inline. Every boxed value names
/// one entry in [`PortableModuleTermImage`] by the private complete-image
/// [`ModuleTermIndex`] namespace. The image begins with the source `LitT` table
/// and appends boxed inline operands and module metadata in deterministic
/// lowering order, so an instruction never owns a `Term` or detached heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleValue {
    /// A signed immediate that activation proves fits the resident small
    /// integer representation.
    Small(i64),
    /// Exact atom entry in this module generation's portable atom image.
    Atom(ModuleAtomIndex),
    /// The empty list.
    Nil,
    /// Exact entry in this module generation's portable term image.
    Image(ModuleTermIndex),
}

/// Opaque locus in one [`PortableModuleTermImage`].
///
/// This is deliberately distinct from erly's source [`dreamvm_loader::LiteralIndex`]:
/// LitT occurrences retain that provenance only while lowering validates the
/// source image. The complete DREAM image also contains non-LitT roots, so its
/// runtime-facing loci belong to this private module-relative namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleTermIndex {
    image: PortableTermImageId,
    ordinal: u32,
}

impl ModuleTermIndex {
    fn from_ordinal(image: PortableTermImageId, ordinal: usize) -> Result<Self, IrError> {
        u32::try_from(ordinal)
            .map(|ordinal| Self { image, ordinal })
            .map_err(|_| IrError::ModuleTermImageIndexOverflow)
    }

    pub(crate) const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

impl ModuleValue {
    /// Return the inline small integer, when this value is one.
    #[must_use]
    pub const fn as_small(&self) -> Option<i64> {
        match self {
            Self::Small(value) => Some(*value),
            Self::Atom(_) | Self::Nil | Self::Image(_) => None,
        }
    }
}

/// One zero-environment local fun retained before VM activation.
///
/// This is the only image family that is not an ETF value. Its canonical
/// atoms and module-relative declaration scalars are portable; activation
/// joins them to the exact installed module generation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PortableLocalFun {
    /// Canonical module identity.
    pub module: erly_symbols::Atom,
    /// Canonical function identity selected by the validated FunT projection.
    pub function: erly_symbols::Atom,
    /// Callable arity after excluding captured variables.
    pub arity: u32,
    /// Validated function entry label.
    pub fun_label: u32,
    /// Modern FunT identity index.
    pub index: u32,
    /// Signed legacy table index.
    pub old_index: i32,
    /// Legacy uniqueness word.
    pub old_uniq: u32,
    /// Exact module digest for a raw module generation.
    pub new_uniq: Option<[u8; 16]>,
}

/// One appended portable value retained by a module generation before VM
/// activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortableModuleTerm {
    /// Canonical ETF graph from LitT, Attr, CInf, a record default, or a boxed
    /// inline operand.
    Etf(erly_etf::Term),
    /// Validated zero-environment local fun literal.
    LocalFun(PortableLocalFun),
}

/// Borrowed portable image entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortableModuleTermRef<'a> {
    /// Canonical ETF graph.
    Etf(&'a erly_etf::Term),
    /// Validated zero-environment local fun literal.
    LocalFun(&'a PortableLocalFun),
}

/// Complete immutable portable term image for one [`DreamModule`].
///
/// The first entries preserve source LitT order exactly. Later entries are
/// boxed non-LitT constants appended by the single lowering pass. Occurrences
/// retain only [`ModuleTermIndex`], so equal values at distinct source
/// indices remain distinct roots and no runtime owner exists before
/// activation.
#[derive(Debug, PartialEq, Eq)]
pub struct PortableModuleTermImage {
    id: PortableTermImageId,
    source_literals: dreamvm_loader::PortableModuleLiteralImage,
    appended: Vec<PortableModuleTerm>,
}

impl PortableModuleTermImage {
    fn empty() -> Self {
        Self::from_parts(
            dreamvm_loader::PortableModuleLiteralImage::new(Vec::new()),
            Vec::new(),
        )
    }

    fn from_parts(
        source_literals: dreamvm_loader::PortableModuleLiteralImage,
        appended: Vec<PortableModuleTerm>,
    ) -> Self {
        Self::from_parts_with_id(PortableTermImageId::mint(), source_literals, appended)
    }

    fn from_parts_with_id(
        id: PortableTermImageId,
        source_literals: dreamvm_loader::PortableModuleLiteralImage,
        appended: Vec<PortableModuleTerm>,
    ) -> Self {
        Self {
            id,
            source_literals,
            appended,
        }
    }

    /// Number of stable portable entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.source_literals.len() + self.appended.len()
    }

    /// Whether the image has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.source_literals.is_empty() && self.appended.is_empty()
    }

    /// Borrow one exact portable entry.
    #[must_use]
    pub fn get(&self, index: ModuleTermIndex) -> Option<PortableModuleTermRef<'_>> {
        if index.image != self.id {
            return None;
        }
        let ordinal = index.ordinal as usize;
        if ordinal < self.source_literals.len() {
            return self
                .source_literals
                .get(dreamvm_loader::LiteralIndex::new(index.ordinal))
                .map(PortableModuleTermRef::Etf);
        }
        match self
            .appended
            .get(ordinal.checked_sub(self.source_literals.len())?)?
        {
            PortableModuleTerm::Etf(value) => Some(PortableModuleTermRef::Etf(value)),
            PortableModuleTerm::LocalFun(value) => Some(PortableModuleTermRef::LocalFun(value)),
        }
    }

    /// Project one exact-image locus through an equally dense activated image.
    ///
    /// The private ordinal never leaves this image authority. A foreign locus
    /// or mismatched value extent fails before indexing.
    #[doc(hidden)]
    #[must_use]
    pub fn project_dense<'values, T>(
        &self,
        index: ModuleTermIndex,
        values: &'values [T],
    ) -> Option<&'values T> {
        if values.len() != self.len() || index.image != self.id {
            return None;
        }
        values.get(index.ordinal as usize)
    }

    /// Iterate entries in their stable image order.
    pub fn iter(&self) -> impl Iterator<Item = PortableModuleTermRef<'_>> {
        self.source_literals
            .iter()
            .map(PortableModuleTermRef::Etf)
            .chain(self.appended.iter().map(|entry| match entry {
                PortableModuleTerm::Etf(value) => PortableModuleTermRef::Etf(value),
                PortableModuleTerm::LocalFun(value) => PortableModuleTermRef::LocalFun(value),
            }))
    }

    /// Iterate the exact typed loci in stable image order.
    ///
    /// The returned values remain qualified only by the image that produced
    /// them. Runtime activation pairs this iterator with the complete
    /// VM-qualified literal cohort instead of projecting a raw ordinal.
    ///
    /// # Panics
    ///
    /// Panics only if a constructed image exceeds the locus domain. Image
    /// construction rejects that state before publication.
    pub fn indices(&self) -> impl ExactSizeIterator<Item = ModuleTermIndex> + '_ {
        (0..self.len()).map(|ordinal| {
            ModuleTermIndex::from_ordinal(self.id, ordinal)
                .expect("a constructed portable image has only representable loci")
        })
    }
}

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
    /// call. Use [`Self::with_bif_ref`] or [`Self::with_process_bif`] to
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

    /// Builder: consume `self`, set a process-BIF resolution, return the result.
    pub fn with_process_bif(mut self, index: u32) -> Self {
        self.set_process_bif(index);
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

// ---------------------------------------------------------------------------
// DreamModule
// ---------------------------------------------------------------------------

/// Process-local identity for a hand-built module generation.
///
/// Synthetic modules have no canonical byte stream, so they cannot use a
/// [`dreamvm_loader::RawBeamSha256`] or enter a persistent artifact key. This
/// token distinguishes independently-built synthetic generations in runtime
/// caches. Cloning a [`DreamModule`] preserves the token because the clone is
/// another owner of the same logical code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyntheticModuleGeneration(std::num::NonZeroU64);

impl SyntheticModuleGeneration {
    fn fresh() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let value = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
            .expect("synthetic module generation identity exhausted");
        Self(std::num::NonZeroU64::new(value).expect("generation starts at one"))
    }

    /// Choose the runtime discriminator appropriate for the module's source.
    ///
    /// Raw modules use their complete-input digest as generation identity, so
    /// this field is deliberately a stable placeholder for them. Synthetic
    /// modules have no digest and therefore need a fresh process-local value.
    fn for_source_identity(source_identity: BeamSourceIdentity) -> Self {
        match source_identity {
            BeamSourceIdentity::RawBeam(_) => {
                Self(std::num::NonZeroU64::new(1).expect("raw placeholder is non-zero"))
            }
            BeamSourceIdentity::Synthetic => Self::fresh(),
        }
    }
}

impl Default for SyntheticModuleGeneration {
    fn default() -> Self {
        Self::fresh()
    }
}

/// Per-module cold provenance and reflection metadata.
///
/// Carries the data that `erlang:get_module_info(M, Key)` returns and that
/// nothing on the hot dispatch path touches. It travels with the module
/// wherever the loader places it, providing one source of truth for
/// reflection. Lowering preserves every source value exactly, including a
/// valid empty `FunT` table and an all-zero MD5. Synthetic modules use the
/// defaults for reflection fields they do not supply.
#[derive(Debug, Clone)]
pub struct ModuleMetadata {
    /// Identity of the exact raw `.beam` input, or `Synthetic` for modules
    /// constructed without a loader pass. This is cold artifact provenance;
    /// it is not part of OTP module reflection and remains distinct from MD5.
    pub source_identity: BeamSourceIdentity,
    /// Process-local discriminator used only when `source_identity` is
    /// [`BeamSourceIdentity::Synthetic`].
    ///
    /// Raw modules are identified by their exact complete-input SHA-256 and
    /// ignore this field. This value is runtime cache identity only: it must
    /// never be serialized or substituted for persistent artifact provenance.
    pub synthetic_generation: SyntheticModuleGeneration,
    /// Exported functions (the subset of [`DreamModule::functions`] that
    /// the `.beam` `ExpT` chunk lists). Preserves chunk order, which is
    /// what OTP's `module_info(exports)` returns.
    pub exports: Vec<(ModuleAtomIndex, u32)>,
    /// Module attributes from the `Attr` chunk, named by their exact portable
    /// image root. `None` when the source `.beam` had no `Attr` chunk.
    pub attributes: Option<ModuleTermIndex>,
    /// Compile info from the `CInf` chunk -- the OTP compile-time
    /// proplist returned by `module_info(compile)`. It uses the same portable
    /// image indexing as `attributes`. `None` when the source `.beam` had no `CInf`
    /// chunk (rare; OTP-compiled modules always carry one).
    pub compile: Option<ModuleTermIndex>,
    /// Module identity digest per `beam_lib:md5/1`.
    ///
    /// These bytes are exact, including an all-zero digest. Use
    /// [`Self::source_identity`], never a digest sentinel, to distinguish raw
    /// and synthetic modules.
    pub md5: [u8; 16],
    /// Complete validated local-fun declaration table in source `FunT` order.
    ///
    /// This is cold declaration and wire-resolution metadata. It does not own
    /// callable generations or participate in local-fun value identity.
    pub local_funs: LocalFunDeclarations,
}

impl Default for ModuleMetadata {
    fn default() -> Self {
        Self {
            source_identity: BeamSourceIdentity::Synthetic,
            synthetic_generation: SyntheticModuleGeneration::fresh(),
            exports: Vec::new(),
            attributes: None,
            compile: None,
            md5: [0; 16],
            local_funs: LocalFunDeclarations::default(),
        }
    }
}

/// One validated row from a module's complete ordered `FunT` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalFunDeclaration {
    /// Compiler-generated function atom carried by this source row.
    pub(crate) declared_function: ModuleAtomIndex,
    /// Actual decoded function that owns this row's entry label.
    pub(crate) function: ModuleAtomIndex,
    /// Total target arity, including captured environment values.
    pub(crate) total_arity: u32,
    /// Callable arity, excluding captured environment values.
    pub(crate) callable_arity: u32,
    /// Entry label named by this source row.
    pub(crate) fun_label: u32,
    /// Compiler-assigned canonical entry index.
    pub(crate) index: u32,
    /// Source table ordinal retained in the signed legacy field.
    pub(crate) old_index: i32,
    /// Number of captured environment values for this source row.
    pub(crate) num_free: u32,
    /// Compiler-assigned legacy uniqueness word.
    pub(crate) old_uniq: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CanonicalLocalFunProjection {
    key: (u32, u32),
    first_ordinal: usize,
    last_ordinal: usize,
}

/// Complete local-fun declarations plus their eager canonical projection.
///
/// Rows remain in exact source order, including unused and duplicate rows.
/// Duplicate `(index, callable_arity)` rows share the first row's legacy
/// metadata and the last row's function and label, matching OTP's fun-entry
/// upsert followed by ordered code-address installation.
#[derive(Debug, Clone, Default)]
pub struct LocalFunDeclarations {
    rows: Vec<LocalFunDeclaration>,
    canonical: Vec<CanonicalLocalFunProjection>,
}

/// One complete canonical resolution for a loaded local-fun entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFunResolution {
    /// Function that owns the final installed target label.
    pub function: ModuleAtomIndex,
    /// Final target label installed by source-order duplicate folding.
    pub fun_label: u32,
    /// First declaration's signed legacy table ordinal.
    pub old_index: i32,
    /// First declaration's legacy uniqueness word.
    pub old_uniq: u32,
}

impl LocalFunDeclarations {
    /// Return every declaration in exact source `FunT` order.
    pub(crate) fn rows(&self) -> &[LocalFunDeclaration] {
        &self.rows
    }

    pub(crate) fn canonical_projection(
        &self,
        index: u32,
        callable_arity: u32,
    ) -> Option<(&LocalFunDeclaration, &LocalFunDeclaration)> {
        let key = (index, callable_arity);
        let projection = self
            .canonical
            .binary_search_by_key(&key, |projection| projection.key)
            .ok()
            .map(|position| &self.canonical[position])?;
        Some((
            &self.rows[projection.first_ordinal],
            &self.rows[projection.last_ordinal],
        ))
    }

    pub(crate) fn from_validated_rows_with_storage(
        rows: Vec<LocalFunDeclaration>,
        mut canonical: Vec<CanonicalLocalFunProjection>,
    ) -> Self {
        canonical.clear();
        assert!(
            canonical.capacity() >= rows.len(),
            "validated local-fun canonical storage must be pre-reserved"
        );
        for (ordinal, row) in rows.iter().enumerate() {
            canonical.push(CanonicalLocalFunProjection {
                key: (row.index, row.callable_arity),
                first_ordinal: ordinal,
                last_ordinal: ordinal,
            });
        }
        canonical.sort_unstable_by_key(|projection| (projection.key, projection.first_ordinal));
        let mut write = 0usize;
        for read in 0..canonical.len() {
            let projection = canonical[read];
            if write > 0 && canonical[write - 1].key == projection.key {
                canonical[write - 1].last_ordinal = projection.last_ordinal;
            } else {
                canonical[write] = projection;
                write += 1;
            }
        }
        canonical.truncate(write);
        Self { rows, canonical }
    }

    pub(crate) fn into_storage(
        self,
    ) -> (Vec<LocalFunDeclaration>, Vec<CanonicalLocalFunProjection>) {
        (self.rows, self.canonical)
    }
}

/// Stored function-resolution index.
///
/// `hashbrown` accepts an [`Equivalent`](hashbrown::Equivalent) borrowed query,
/// allowing the hot resolver to hash `&Atom` and `u32` directly while the map
/// continues to own its canonical atom keys.
type FunctionIndex = hashbrown::HashMap<(Atom, u32), usize, FxBuildHasher>;

/// Lowering provenance for one atomic BEAM tail-call opcode that DREAM
/// currently represents as two instructions.
///
/// `call_last` and `call_ext_last` carry their deallocation operand on the
/// call itself. DREAM executes the same operation as an adjacent
/// `Deallocate` plus `CallOnly` or `CallExtOnly`. Keeping the source pairing
/// separate from the executable instructions lets semantic analysis
/// distinguish that intentional split from an arbitrary hand-written pair.
/// Consumers also revalidate the recorded adjacent instruction shapes before
/// treating the deallocation as source-atomic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtomicTailCallLowering {
    pub(crate) deallocate: usize,
    pub(crate) tail_call: usize,
}

/// Source relationships that are lost when one BEAM opcode expands into
/// multiple executable IR instructions.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoweringProvenance {
    atomic_tail_calls: Vec<AtomicTailCallLowering>,
}

impl LoweringProvenance {
    pub(crate) fn record_atomic_tail_call(&mut self, deallocate: usize, tail_call: usize) {
        debug_assert_eq!(tail_call, deallocate + 1);
        debug_assert!(
            self.atomic_tail_calls
                .last()
                .is_none_or(|prior| prior.deallocate < deallocate)
        );
        self.atomic_tail_calls.push(AtomicTailCallLowering {
            deallocate,
            tail_call,
        });
    }

    #[inline]
    pub(crate) fn atomic_tail_call_at(&self, deallocate: usize) -> Option<AtomicTailCallLowering> {
        self.atomic_tail_calls
            .binary_search_by_key(&deallocate, |site| site.deallocate)
            .ok()
            .map(|index| self.atomic_tail_calls[index])
    }

    pub(crate) fn atomic_tail_calls(&self) -> &[AtomicTailCallLowering] {
        &self.atomic_tail_calls
    }
}

/// Borrowed `(name, arity)` probe for [`FunctionIndex`].
///
/// Its hash stream deliberately matches Rust's tuple hash stream: canonical
/// `Atom` identity followed by arity. Packed VM fields never become identity.
struct FunctionLookup<'a> {
    name: &'a Atom,
    arity: u32,
}

impl std::hash::Hash for FunctionLookup<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.name, state);
        std::hash::Hash::hash(&self.arity, state);
    }
}

impl hashbrown::Equivalent<(Atom, u32)> for FunctionLookup<'_> {
    fn equivalent(&self, key: &(Atom, u32)) -> bool {
        self.arity == key.1 && self.name == &key.0
    }
}

/// The post-lowering in-memory module.
///
/// Produced by [`lower`]. Contains all instructions in code order plus
/// the metadata the interpreter needs for label resolution and function
/// dispatch, and the reflection metadata that `erlang:get_module_info`
/// surfaces.
#[derive(Debug)]
pub struct DreamModule {
    /// Complete portable canonical atom image for this module.
    pub atom_image: PortableModuleAtomImage,
    /// Module name locus in [`Self::atom_image`].
    pub name: ModuleAtomIndex,
    /// Complete declared import table from the `.beam` `ImpT` chunk.
    ///
    /// This cold loader-lifecycle data is separate from reflection metadata.
    /// It includes entries no lowered instruction references because OTP
    /// creates an inactive export entry for every declared import.
    pub imports: Vec<(ModuleAtomIndex, ModuleAtomIndex, u32)>,
    /// Per-function metadata in code order.
    pub functions: Vec<FunctionIr>,
    /// Flat instruction vector: all instructions from all functions,
    /// concatenated in code order.
    pub instructions: Vec<Instruction>,
    /// Complete cache-free portable value image for this module generation.
    ///
    /// Runtime code ownership activates this image once for one exact VM and
    /// retains the resulting cohort beside the current or old executable
    /// generation. This image owns no heap or VM-local term index. Other
    /// existing [`DreamModule`] fields still carry VM-local atom indices until
    /// the separate executable-atom activation cut replaces them.
    pub literal_image: PortableModuleTermImage,
    /// Maps `Label` values to offsets in `instructions`.
    ///
    /// Built during lowering. The interpreter uses this table for `jump`,
    /// guard failure branches, and `call`/`call_only` dispatch. Backed by a
    /// dense array indexed by label number (no per-lookup hashing); see
    /// [`LabelOffsets`].
    pub label_offsets: LabelOffsets,
    /// Reflection metadata returned by `erlang:get_module_info`. Travels
    /// with the module through every store. Default values for hand-
    /// synthesised modules (tests); real values for `.beam`-loaded ones.
    pub metadata: ModuleMetadata,
    /// Sparse instruction-offset -> `{file, line}` index, built from the
    /// `.beam`'s `Line` chunk during lowering. Empty when the module was
    /// compiled without line info (`+slim`) or hand-synthesised. The
    /// interpreter reads this at exception-raise time to populate each
    /// stack frame's source location, producing OTP-faithful
    /// `{M, F, A, [{file, F}, {line, L}]}` stacktraces.
    pub line_map: LineMap,
    /// Source lines at which the line debugger can install a breakpoint, built
    /// from the `.beam`'s `debug_line` markers (`erlc +beam_debug_info`) during
    /// lowering. Empty for every module compiled without that option. This is a
    /// side table: populating it does not change the lowered instruction
    /// stream. `erl_debugger:breakpoints/1,3` enumerate it and
    /// `erl_debugger:breakpoint/3` validates against it. See
    /// [`BreakpointLineTable`].
    pub breakpoint_lines: BreakpointLineTable,
    /// Sparse `(instruction offset, operand role) -> proven type fact`, built
    /// from the `.beam`'s `Type` chunk during lowering. Empty when the module
    /// carries no JIT-actionable typed operands (`+no_type_opt`, hand-synthesised
    /// modules, or operands the compiler could not narrow). This is a side
    /// table: populating it does not change the lowered instruction stream.
    /// The JIT may use trusted facts to omit checks that the compiler already
    /// proved. See [`OperandTypeFacts`].
    pub operand_type_facts: OperandTypeFacts,
    /// Relationships between source BEAM opcodes and their expanded IR.
    ///
    /// This source/lowering provenance is separate from executable instruction
    /// payloads. It is retained across relocatable encoding so semantic
    /// analysis and interpreter physical-slot retirement never have to guess
    /// whether adjacent instructions originated as one atomic opcode.
    lowering_provenance: LoweringProvenance,
    // Runtime-generated process entry coordinates have no BEAM caller frame.
    // Only native_entry_module sets this; catalog images regenerate per VM.
    native_process_entry: bool,
    /// Lazily-built `(name, arity) -> entry_ip` resolution map.
    ///
    /// Cross-module call dispatch (`call_ext`, `call_ext_only`, `apply`,
    /// `apply_last`, the `find_function_entry_ip` / `call_named_function`
    /// helpers) needs to resolve a target MFA to the instruction offset of
    /// its entry. The naive resolution -- `functions.iter().find(name &&
    /// arity)` then `label_offsets.get(entry)` -- is O(n) over the module's
    /// function list on *every* call into the module. A module-load /
    /// cross-module-call storm (rebar3, Elixir/iex boot) pays that scan
    /// once per call; a module with ~200 functions makes it the dominant
    /// per-call cost.
    ///
    /// This cache flattens that to O(1). It is built lazily on the first
    /// resolution (the build itself is O(n), paid once per module) and
    /// derived purely from `functions` + `label_offsets`, both immutable
    /// after lowering -- so it can never go stale and needs no maintenance
    /// at the struct-literal sites. See [`DreamModule::resolve_function`].
    ///
    /// OTP gets this for free: the C BEAM resolves cross-module calls via
    /// the export-table pointer baked into the call site at load time, so
    /// there is no per-call lookup at all. DREAM keeps module-local IPs, so
    /// the first call into a module pays the build, every subsequent call
    /// is a single hash probe.
    function_index: OnceLock<FunctionIndex>,
    /// Per-instruction slots for large `select_val` indexes.
    ///
    /// Small `select_val` tables stay linear because the branch and indexed
    /// lookup overhead can dominate a handful of comparisons. For larger dense
    /// small-integer tables, this maps instruction offset to an entry in
    /// `select_val_indices`. Empty means the module has no indexed select.
    select_val_index_slots: Vec<u32>,
    /// Compact storage for large `select_val` indexes. Each index stores the
    /// first label for a value, preserving the linear scan's first-match
    /// behavior if malformed bytecode repeats a case value.
    select_val_indices: Vec<SelectValIndex>,
    /// Lazily-built export-gated `(name, arity) -> entry_ip` resolution map.
    ///
    /// The cross-module dispatch family (`call_ext`, `call_ext_only`,
    /// `apply`, `apply_last`, `call_fun` on an external fun) must reach only
    /// EXPORTED functions, exactly as the C BEAM resolves a remote call
    /// through the module's export table: a private (non-exported) function
    /// is reachable only via an intra-module `call`/`call_only` (label-based,
    /// never an MFA lookup). [`function_index`](Self::function_index) keys on
    /// every loaded function (it backs `function_at_ip` reflection and the
    /// local helpers), so resolving remote calls against it lets an external
    /// caller reach a private function, which diverges from BEAM semantics.
    /// This map is the export-gated sibling: it holds only the
    /// `metadata.exports` subset. See
    /// [`DreamModule::resolve_exported_function`].
    exported_function_index: OnceLock<FunctionIndex>,
    /// Lazily-built ascending `(entry instruction offset, function index)`
    /// index backing [`DreamModule::function_at_ip`].
    ///
    /// `function_at_ip` answers "which function contains this instruction
    /// offset". Its documented consumer was the exception path, where an O(n)
    /// scan over `functions` (one `label_offsets` probe each) is immaterial.
    /// It is not the only consumer: the JIT's local-call hook resolves the
    /// callee through it on *every* `call` / `call_only` into a non-skipped
    /// target, so the scan runs per local call and a module with ~200
    /// functions pays ~200 probes to answer a question with one right answer.
    ///
    /// This flattens the scan to a binary search. It is built lazily on first
    /// use (O(n log n) once per module) and derived purely from `functions` +
    /// `label_offsets`, both immutable after lowering, so it cannot go stale.
    /// Two functions sharing one entry offset resolve to the earlier of them,
    /// matching the scan's strictly-greater (`entry_off > prev`) update rule.
    entry_ip_index: OnceLock<Vec<(usize, usize)>>,
    /// Per-instruction export-entry cache for static external user calls.
    ///
    /// OTP's external-call path reaches an export entry instead of resolving an
    /// MFA against the module table on every call. DREAM still needs module-
    /// local instruction offsets, so the interpreter records the resolved target
    /// module generation and entry offset on the caller instruction after the
    /// ordered intercept / BIF chain has fallen through to user code.
    ///
    /// Cache hits validate both the VM's code-load epoch and the caller's
    /// module-table snapshot identity. A code load / delete swaps module-table
    /// snapshots and bumps the epoch; either change rejects the old hit. The
    /// target module is held weakly so a stale callsite does not keep purged old
    /// code alive.
    export_call_cache: OnceLock<Arc<[ExportCallCacheSlot]>>,
    /// Per-instruction "the leaf JIT declared this callee-entry / call_ext callsite
    /// `InterpreterOnly`" flags, indexed by offset into `instructions`. Lazily
    /// allocated on the first skip mark (empty/untouched in non-`unsafe-jit` builds).
    /// The interpreter's per-call skip check reads this as an O(1) atomic load
    /// instead of a thread-local + `RefCell` + hashed-`(module_ptr, ip)` set lookup
    /// -- the message-passing dispatch-loop cost the JIT hook adds. A plain data
    /// field (no dependency on the JIT crate); a stale flag after code reload just
    /// denies the JIT to a function (behaviourally safe -- the interpreter runs it).
    jit_skip: OnceLock<Arc<[std::sync::atomic::AtomicBool]>>,
    /// Native-record definitions this module declares (OTP 29 typed records,
    /// the `"Recs"` chunk). Empty for the overwhelming majority of modules.
    /// Consulted by `put_record` *creation* (the only op that needs the full
    /// field set + defaults + export flag); field reads / updates / matches are
    /// answered from the self-describing record instance. See [`RecordDef`].
    pub records: Vec<RecordDef>,
}

/// A native-record definition (OTP 29 typed records), lowered from the
/// `"Recs"` chunk. Owned by the defining [`DreamModule`]; the module name is
/// implicit ([`DreamModule::name`]).
#[derive(Debug, Clone)]
pub struct RecordDef {
    /// The record name.
    pub name: ModuleAtomIndex,
    /// Whether the record is exported (`-export_record`) -- accessible from
    /// other modules and via the external `#Module:Name{}` form.
    pub is_exported: bool,
    /// Fields in the compiler-emitted (definition) order. Field reads are by
    /// atom name (order-independent); creation fills unset fields from the
    /// defaults here.
    pub fields: Vec<RecordFieldDef>,
}

/// One field of a [`RecordDef`].
#[derive(Debug, Clone)]
pub struct RecordFieldDef {
    /// The field name.
    pub name: ModuleAtomIndex,
    /// The portable field default, or `None` for a mandatory field (creating
    /// the record without setting it raises `error:{novalue, _}`).
    pub default: Option<ModuleValue>,
}

#[derive(Debug, Clone)]
enum SelectValIndex {
    DenseInt {
        min: i64,
        labels: Vec<Option<Label>>,
    },
}

const SELECT_VAL_INDEX_NONE: u32 = u32::MAX;

impl SelectValIndex {
    #[inline]
    fn lookup(&self, value: i64) -> Option<Label> {
        match self {
            SelectValIndex::DenseInt { min, labels } => {
                let offset = value.checked_sub(*min)? as usize;
                labels.get(offset).copied().flatten()
            }
        }
    }
}

fn build_select_val_indices(instructions: &[Instruction]) -> (Vec<u32>, Vec<SelectValIndex>) {
    let mut slots = Vec::new();
    let mut indices = Vec::new();
    for (ip, instr) in instructions.iter().enumerate() {
        let Instruction::SelectVal { cases, .. } = instr else {
            continue;
        };
        if cases.len() < DreamModule::SELECT_VAL_INDEX_MIN_CASES {
            continue;
        }

        if let Some(index) = build_dense_int_select_val_index(cases) {
            if slots.is_empty() {
                slots = vec![SELECT_VAL_INDEX_NONE; instructions.len()];
            }
            slots[ip] = indices.len() as u32;
            indices.push(index);
        }
    }
    (slots, indices)
}

fn build_dense_int_select_val_index(cases: &[(ModuleValue, Label)]) -> Option<SelectValIndex> {
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    for (case, _) in cases {
        let n = case.as_small()?;
        min = min.min(n);
        max = max.max(n);
    }

    let span = (i128::from(max) - i128::from(min) + 1) as usize;
    let max_span = cases.len().saturating_mul(4).min(4096);
    if span > max_span {
        return None;
    }

    let mut labels = vec![None; span];
    for (case, label) in cases {
        let n = case.as_small().expect("checked above");
        let offset = n.checked_sub(min)? as usize;
        let slot = &mut labels[offset];
        if slot.is_none() {
            *slot = Some(*label);
        }
    }

    Some(SelectValIndex::DenseInt { min, labels })
}

impl DreamModule {
    /// Minimum case-table length where `select_val` considers an index.
    pub const SELECT_VAL_INDEX_MIN_CASES: usize = 16;

    /// Resolve one atom locus against this module's exact portable image.
    #[must_use]
    pub fn atom(&self, index: ModuleAtomIndex) -> Option<&Atom> {
        self.atom_image.get(index)
    }

    pub(crate) fn own_atom(&self, index: ModuleAtomIndex) -> &Atom {
        self.atom(index)
            .expect("an executable atom locus belongs to its module image")
    }

    /// Borrow the canonical module name.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for the module-name locus.
    #[must_use]
    pub fn module_name(&self) -> &Atom {
        self.atom(self.name)
            .expect("a constructed module name belongs to its atom image")
    }

    /// Whether `ip` is the deallocation half of one source BEAM tail call.
    ///
    /// `call_last` and `call_ext_last` each lower to two DREAM instructions,
    /// but their frame deallocation is part of the source call rather than an
    /// independently resumable `deallocate` opcode. This query exposes only
    /// that source provenance; consumers never infer the relationship from an
    /// adjacent `CallOnly` or `CallExtOnly` instruction.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn is_source_atomic_tail_call_deallocation(&self, ip: usize) -> bool {
        let Some(site) = self.lowering_provenance.atomic_tail_call_at(ip) else {
            return false;
        };
        ip.checked_add(1) == Some(site.tail_call)
            && matches!(
                self.instructions.get(ip),
                Some(Instruction::Deallocate { .. })
            )
            && matches!(
                self.instructions.get(site.tail_call),
                Some(Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. })
            )
    }

    /// Project the code-server metadata retained for this lowered generation.
    ///
    /// Lowering preserves the source digest and compiler-emitted `on_load`
    /// marker, so module producers do not need to retain the transient
    /// [`dreamvm_loader::ModuleRepr`] merely to join dispatch publication with
    /// callable-generation admission.
    #[doc(hidden)]
    pub fn loaded_info(&self) -> dreamvm_loader::LoadedModuleInfo {
        let on_load = self
            .functions
            .iter()
            .enumerate()
            .find_map(|(index, function)| {
                let start = self.label_offsets.get(&function.entry).copied()?;
                let end = self
                    .functions
                    .get(index + 1)
                    .and_then(|next| self.label_offsets.get(&next.entry).copied())
                    .unwrap_or(self.instructions.len());
                self.instructions[start..end]
                    .iter()
                    .any(|instruction| matches!(instruction, Instruction::OnLoad))
                    .then(|| {
                        Mfa::new(
                            self.module_name().clone(),
                            self.atom(function.name)
                                .expect("a function name belongs to its module atom image")
                                .clone(),
                            0,
                        )
                    })
            });
        dreamvm_loader::LoadedModuleInfo {
            name: self.module_name().clone(),
            md5: self.metadata.md5,
            on_load,
        }
    }

    /// Build a [`DreamModule`] with default (empty) reflection metadata.
    ///
    /// Convenience constructor for hand-synthesised test modules that do not
    /// need real `.beam`-sourced metadata (source identity, attributes,
    /// compile info, md5, exports). The production loader path goes through
    /// [`lower`], which populates [`ModuleMetadata`] from
    /// `dreamvm_loader::ModuleRepr`.
    ///
    /// # Panics
    ///
    /// Panics when the module, a function, or an executable instruction carries
    /// an atom locus minted by another image.
    pub fn with_defaults(
        atom_image: PortableModuleAtomImage,
        name: ModuleAtomIndex,
        functions: Vec<FunctionIr>,
        instructions: Vec<Instruction>,
        label_offsets: LabelOffsets,
    ) -> Self {
        assert!(
            atom_image.get(name).is_some(),
            "module name locus must come from the module's own atom image"
        );
        assert!(
            functions
                .iter()
                .all(|function| atom_image.get(function.name).is_some()),
            "function name loci must come from the module's own atom image"
        );
        assert!(
            instructions.iter().all(|instruction| match instruction {
                Instruction::FuncInfo {
                    module, function, ..
                } => atom_image.get(*module).is_some() && atom_image.get(*function).is_some(),
                Instruction::IsTaggedTuple { tag, .. } => atom_image.get(*tag).is_some(),
                Instruction::MakeFun3(args) => {
                    atom_image.get(args.module).is_some() && atom_image.get(args.function).is_some()
                }
                Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                    atom_image.get(dest.module).is_some() && atom_image.get(dest.function).is_some()
                }
                _ => true,
            }),
            "instruction atom loci must come from the module's own atom image"
        );
        let (select_val_index_slots, select_val_indices) = build_select_val_indices(&instructions);
        DreamModule {
            atom_image,
            name,
            imports: Vec::new(),
            functions,
            instructions,
            literal_image: PortableModuleTermImage::empty(),
            select_val_index_slots,
            select_val_indices,
            label_offsets,
            metadata: ModuleMetadata::default(),
            line_map: LineMap::default(),
            breakpoint_lines: BreakpointLineTable::default(),
            operand_type_facts: OperandTypeFacts::default(),
            lowering_provenance: LoweringProvenance::default(),
            native_process_entry: false,
            function_index: OnceLock::new(),
            exported_function_index: OnceLock::new(),
            entry_ip_index: OnceLock::new(),
            export_call_cache: OnceLock::new(),
            jit_skip: OnceLock::new(),
            records: Vec::new(),
        }
    }

    /// Build one hidden portable entry module for a canonical native MFA set.
    ///
    /// Process entry points normally resolve to an exported label in a loaded
    /// module. A native target has no such label: its loaded BEAM file usually
    /// carries only a `nif_error` stub. Each entry here executes an ordinary
    /// tail `CallExtOnly`, preserving the actual incoming continuation rather
    /// than publishing an internal entry frame as the caller. Native dispatch,
    /// traps, exceptions, and higher-order continuations retain their ordinary
    /// tail-call behavior without creating a public helper module.
    ///
    /// Input order does not affect the image. Exact duplicate MFAs collapse to
    /// one entry after canonical function-and-arity ordering. Every member must
    /// name `module`; mixing modules is rejected instead of silently assigning
    /// an executable body to the wrong identity.
    ///
    /// # Errors
    ///
    /// Returns [`IrError::EmptyNativeEntryModule`] for an empty set,
    /// [`IrError::NativeEntryModuleMismatch`] for a foreign module member, or a
    /// portable-image/index error when the complete grouped module cannot be
    /// represented.
    pub fn native_entry_module(module: &Atom, mut entries: Vec<Mfa>) -> Result<Self, IrError> {
        if entries.is_empty() {
            return Err(IrError::EmptyNativeEntryModule {
                module: module.clone(),
            });
        }
        if let Some(entry) = entries.iter().find(|entry| &entry.module != module) {
            return Err(IrError::NativeEntryModuleMismatch {
                expected: module.clone(),
                actual: entry.module.clone(),
            });
        }
        entries.sort_unstable_by(|left, right| {
            left.function
                .cmp(&right.function)
                .then_with(|| left.arity.cmp(&right.arity))
        });
        entries.dedup();

        let atoms = PortableAtomImageBuilder::new();
        let module_locus = atoms.intern(module)?;
        let instruction_capacity = entries
            .len()
            .checked_mul(2)
            .ok_or(IrError::NativeEntryModuleIndexOverflow)?;
        let mut functions = Vec::new();
        functions
            .try_reserve_exact(entries.len())
            .map_err(|_| IrError::NativeEntryModuleStorage)?;
        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(instruction_capacity)
            .map_err(|_| IrError::NativeEntryModuleStorage)?;
        let mut label_offsets = LabelOffsets::new();

        for (index, mfa) in entries.into_iter().enumerate() {
            let label_number = u32::try_from(index)
                .ok()
                .and_then(|index| index.checked_add(1))
                .ok_or(IrError::NativeEntryModuleIndexOverflow)?;
            let entry = Label(label_number);
            let function_locus = atoms.intern(&mfa.function)?;
            label_offsets.insert(entry, instructions.len());
            functions.push(FunctionIr {
                name: function_locus,
                arity: mfa.arity,
                entry,
            });
            instructions.extend([
                Instruction::Label { n: label_number },
                Instruction::CallExtOnly {
                    arity: mfa.arity,
                    dest: ExtFunc {
                        module: module_locus,
                        function: function_locus,
                        arity: mfa.arity,
                        bif_slot: None,
                    },
                },
            ]);
        }

        let mut module = Self::with_defaults(
            atoms.finish(),
            module_locus,
            functions,
            instructions,
            label_offsets,
        );
        module.native_process_entry = true;
        Ok(module)
    }

    /// Whether this exact runtime-generated image only supplies process entry.
    ///
    /// Its instruction coordinates support native dispatch and continuation
    /// replay, but do not represent a BEAM caller in an exception trace.
    /// Such per-VM catalog images are regenerated rather than serialized.
    #[doc(hidden)]
    #[must_use]
    pub const fn is_native_process_entry(&self) -> bool {
        self.native_process_entry
    }

    /// Lookup a large `select_val` case table through the lazy per-module index.
    ///
    /// Returns:
    ///
    /// - `Some(Some(label))` when `value` matched a case.
    /// - `Some(None)` when the instruction has an index and `value` missed.
    /// - `None` when `ip` has no index, so the caller should keep the linear
    ///   fallback.
    #[inline]
    pub fn select_val_index_lookup(&self, ip: usize, value: i64) -> Option<Option<Label>> {
        let slot = *self.select_val_index_slots.get(ip)?;
        if slot == SELECT_VAL_INDEX_NONE {
            return None;
        }
        self.select_val_indices
            .get(slot as usize)
            .map(|index| index.lookup(value))
    }

    fn export_call_cache_slots(&self) -> &Arc<[ExportCallCacheSlot]> {
        self.export_call_cache.get_or_init(|| {
            (0..self.instructions.len())
                .map(|_| ExportCallCacheSlot::default())
                .collect()
        })
    }

    /// Resolve a static external user-code call through this module's callsite
    /// cache, returning the cached target entry offset on a hit.
    ///
    /// `ip` is the caller instruction offset. `code_epoch` is the VM-global
    /// code-load epoch observed by the interpreter, and `module_table_id` is the
    /// identity of the module-table snapshot it is dispatching against. Both must
    /// match the cached slot for the offset to be trusted. The caller then
    /// re-derives the target module from the same snapshot.
    #[inline]
    pub fn export_call_cache_get(
        &self,
        ip: usize,
        code_epoch: u64,
        module_table_id: usize,
    ) -> Option<usize> {
        use std::sync::atomic::Ordering;
        let slot = self.export_call_cache.get()?.get(ip)?;
        // Seqlock read: bracket the payload loads with two `seq` observations.
        let s1 = slot.seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            return None; // a writer is mid-update -- treat as a miss.
        }
        let cached_epoch = slot.code_epoch.load(Ordering::Relaxed);
        let cached_table_id = slot.module_table_id.load(Ordering::Relaxed);
        let cached_entry_ip = slot.entry_ip.load(Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Acquire);
        if slot.seq.load(Ordering::Relaxed) != s1 {
            return None; // a write raced the payload reads -- discard the triple.
        }
        if cached_epoch != code_epoch || cached_table_id != module_table_id {
            return None;
        }
        Some(cached_entry_ip)
    }

    /// Store a resolved static external user-code call for this caller
    /// instruction.
    ///
    /// Only the resolved entry offset and its `(epoch, module-table)` validation
    /// keys are recorded -- no module reference, so a stale slot can never pin
    /// purged code. Writers are serialised by the seqlock's odd/even guard;
    /// a writer that finds another mid-update simply skips, since racing writers
    /// can only install an equivalent resolution for the same callsite and keys.
    pub fn export_call_cache_put(
        &self,
        ip: usize,
        code_epoch: u64,
        module_table_id: usize,
        entry_ip: usize,
    ) {
        use std::sync::atomic::Ordering;
        let Some(slot) = self.export_call_cache_slots().get(ip) else {
            return;
        };
        let s = slot.seq.load(Ordering::Relaxed);
        if s & 1 != 0 {
            return; // another writer holds the slot; it installs an entry.
        }
        // Claim the slot: even -> odd. A lost race means a peer is installing an
        // equivalent entry, so bail rather than contend.
        if slot
            .seq
            .compare_exchange(s, s.wrapping_add(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // The odd claim must become visible BEFORE any payload store: without
        // this fence the relaxed payload stores may be reordered above the
        // relaxed CAS, letting a reader observe a half-new triple under a
        // stable even `seq` (both seq reads == old even) and dispatch a stale
        // offset validated by fresh keys. Pairs with the reader's Acquire
        // fence: release-fence -> payload store, read by payload load ->
        // acquire-fence establishes the odd claim happens-before the reader's
        // second seq load, so the torn read is discarded. Free on x86-64
        // (compiler barrier only).
        std::sync::atomic::fence(Ordering::Release);
        slot.code_epoch.store(code_epoch, Ordering::Relaxed);
        slot.module_table_id
            .store(module_table_id, Ordering::Relaxed);
        slot.entry_ip.store(entry_ip, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        slot.seq.store(s.wrapping_add(2), Ordering::Relaxed); // release: even again.
    }

    /// Has the leaf-JIT permanently marked the call site at instruction
    /// offset `ip` as skip (target is `InterpreterOnly`, never worth a
    /// compile attempt)? O(1): a single relaxed atomic load into the
    /// per-module skip bitmap, or `false` before the bitmap is first
    /// allocated.
    ///
    /// Replaces the thread-local `RefCell<FxHashMap>` skip cache the hot
    /// call opcodes used to consult per call: the bitmap is one bit per
    /// instruction, allocated lazily on the first `jit_skip_mark`, and
    /// shared across every scheduler that runs this module. The skip
    /// decision is monotone (a target only becomes `InterpreterOnly`, never
    /// un-becomes it within a module's lifetime), so `Relaxed` ordering is
    /// sufficient -- a racing reader that misses a just-set bit merely pays
    /// one more no-op compile probe, which sets it again.
    pub fn jit_skip_get(&self, ip: usize) -> bool {
        self.jit_skip.get().is_some_and(|b| {
            b.get(ip)
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        })
    }

    /// Mark the call site at instruction offset `ip` as skip (see
    /// [`jit_skip_get`](Self::jit_skip_get)). Lazily allocates the bitmap
    /// (one `AtomicBool` per instruction) on first use.
    pub fn jit_skip_mark(&self, ip: usize) {
        let bitmap = self.jit_skip.get_or_init(|| {
            (0..self.instructions.len())
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect()
        });
        if let Some(flag) = bitmap.get(ip) {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Resolve the `{file, line}` source location active at instruction
    /// offset `ip`, from the module's [`LineMap`].
    ///
    /// `None` when the module carries no line info (compiled `+slim` or
    /// hand-synthesised) or `ip` precedes the first `line` marker. The
    /// stacktrace builder then falls back to the no-location slot.
    pub fn location_at_ip(&self, ip: usize) -> Option<ResolvedLocation> {
        self.line_map.location_at_ip(ip)
    }

    /// Resolve a target `(name, arity)` to its entry instruction offset.
    ///
    /// O(1) after the first call into this module: the first invocation
    /// builds the private `function_index` cache (O(n) over `functions`,
    /// paid once); every later call is a single borrowed hash probe that does
    /// not clone the Arc-backed atom. Returns `None` when no function with that
    /// name/arity exists or its entry label is absent from `label_offsets`.
    ///
    /// This is the single resolution point for all call dispatch in the
    /// interpreter (`call`, `call_only`, `call_ext`, `call_ext_only`,
    /// `apply`, `apply_last`, and the by-name lookup helpers). When more
    /// than one function shares a `(name, arity)`, the first in code order
    /// wins, matching `Iterator::find`.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for a function-name locus.
    pub fn resolve_function(&self, name: &Atom, arity: u32) -> Option<usize> {
        let index = self.function_index.get_or_init(|| {
            let mut map =
                FunctionIndex::with_capacity_and_hasher(self.functions.len(), FxBuildHasher);
            for func in &self.functions {
                if let Some(&entry_ip) = self.label_offsets.get(&func.entry) {
                    // `entry_or_insert`-style: keep the FIRST function with a
                    // given (name, arity), matching `Iterator::find`'s
                    // first-wins semantics that the prior scan-based callers
                    // relied on.
                    let name = self
                        .atom(func.name)
                        .expect("a function name belongs to its module atom image");
                    map.entry((name.clone(), func.arity)).or_insert(entry_ip);
                }
            }
            map
        });
        index.get(&FunctionLookup { name, arity }).copied()
    }

    /// Resolve a target `(name, arity)` to its entry offset, gated on the
    /// module's export table: the resolver for cross-module dispatch.
    ///
    /// In the C BEAM a remote call (`Mod:Fun(...)` / `apply/3` / the
    /// `call_ext` family) resolves through the module's export table, so it
    /// can reach only EXPORTED functions; a private function is reachable
    /// only via an intra-module `call`/`call_only` (label-based, no MFA
    /// lookup). DREAM mirrors that: the cross-module sites call this method,
    /// not [`resolve_function`](Self::resolve_function) (which keys on every
    /// loaded function and backs reflection / local helpers). Without the
    /// gate an external caller could reach a private function, diverging
    /// from BEAM semantics.
    ///
    /// O(1) after the first cross-module call into the module: the first
    /// invocation builds the export-gated index (O(exports), paid once), and
    /// later calls use the same clone-free borrowed probe as
    /// [`resolve_function`](Self::resolve_function).
    ///
    /// Fallback: a module with an EMPTY `metadata.exports` is treated as
    /// "export metadata not preserved" and resolves against the full table.
    /// Real `.beam` loads always populate exports (every module exports
    /// `module_info/0,1`); only hand-synthesised test modules
    /// ([`DreamModule::with_defaults`]) have empty exports, and those rely on
    /// the unguarded resolution to dispatch across synthesised modules.
    ///
    /// # Panics
    ///
    /// Panics only if an internal constructor violated the atom-image
    /// membership invariant for a function or export-name locus.
    pub fn resolve_exported_function(&self, name: &Atom, arity: u32) -> Option<usize> {
        // Export metadata absent (hand-synthesised module): no gate.
        if self.metadata.exports.is_empty() {
            return self.resolve_function(name, arity);
        }
        let index = self.exported_function_index.get_or_init(|| {
            let exported: FxHashSet<(ModuleAtomIndex, u32)> =
                self.metadata.exports.iter().copied().collect();
            let mut map =
                FunctionIndex::with_capacity_and_hasher(self.metadata.exports.len(), FxBuildHasher);
            for func in &self.functions {
                let locus_key = (func.name, func.arity);
                if exported.contains(&locus_key)
                    && let Some(&entry_ip) = self.label_offsets.get(&func.entry)
                {
                    let function_name = self
                        .atom(func.name)
                        .expect("a function name belongs to its module atom image");
                    // First-wins, matching `resolve_function`.
                    map.entry((function_name.clone(), func.arity))
                        .or_insert(entry_ip);
                }
            }
            map
        });
        index.get(&FunctionLookup { name, arity }).copied()
    }

    /// Does this callable generation own the local fun carrying `fun_digest`?
    ///
    /// OTP interns one logical `ErlFunEntry` per
    /// `(module, index, arity, uniq)`, where `uniq` is the defining module's
    /// `beam_lib:md5/1` digest (`erts/emulator/beam/erl_fun.c` `fun_cmp`). A
    /// reload compiled from different source has a different digest and does
    /// not own that entry. An identical-byte reload shares the entry. The code
    /// server applies lifecycle policy at invocation: current is checked first
    /// and old is consulted only when a distinct current does not own it.
    ///
    /// `fun_digest` is the closure's `new_uniq`. `None` means a synthetic
    /// module's `make_fun3`, a hand-built `FunClosure`, or
    /// `erlang:make_fun/3` carries no digest discriminator, so any resolved
    /// generation owns it.
    /// `#[inline]` because this runs on every local-fun call and the workspace
    /// builds without LTO, so a plain cross-crate `pub fn` would be an
    /// out-of-line call for two field reads and a 16-byte compare.
    #[inline]
    pub fn owns_local_fun(&self, fun_digest: Option<&[u8; 16]>) -> bool {
        let Some(digest) = fun_digest else {
            return true;
        };
        matches!(
            self.metadata.source_identity,
            BeamSourceIdentity::RawBeam(_)
        ) && self.metadata.md5 == *digest
    }

    /// Resolve a wire-decoded local closure to its loaded `(function, fun_label)`.
    ///
    /// A `NEW_FUN_EXT` closure decoded off the wire (or via
    /// `binary_to_term`) carries the defining module, `FunT` `index`, callable
    /// `arity`, and module digest, but its function atom is a placeholder and
    /// its label is the `u32::MAX` "resolve at call time" sentinel. The
    /// complete ordered `FunT` table retained by this module supplies the
    /// first declaration's legacy metadata and the final duplicate row's
    /// target. The exact digest gates the lookup before that projection is
    /// returned.
    ///
    /// Resolution is available only for raw `.beam` provenance and requires
    /// the exact 16-byte module digest carried by `NEW_FUN_EXT`. Synthetic
    /// modules never acquire wire authority, including when their digest bytes
    /// happen to be all zero.
    pub fn resolve_wire_lambda(
        &self,
        index: u32,
        arity: u32,
        new_uniq: [u8; 16],
    ) -> Option<LocalFunResolution> {
        if !matches!(
            self.metadata.source_identity,
            BeamSourceIdentity::RawBeam(_)
        ) || new_uniq != self.metadata.md5
        {
            return None;
        }
        let (first, last) = self
            .metadata
            .local_funs
            .canonical_projection(index, arity)?;
        Some(LocalFunResolution {
            function: last.function,
            fun_label: last.fun_label,
            old_index: first.old_index,
            old_uniq: first.old_uniq,
        })
    }

    /// Return the `FunctionIr` whose body contains instruction offset `ip`.
    ///
    /// Finds the function whose entry label maps to the largest instruction
    /// offset that is still `<= ip`. Returns `None` when:
    /// - `functions` is empty, or
    /// - `ip` is before all function entry points (should not occur in correct
    ///   bytecode; signals a lowering bug).
    ///
    /// Used by the stacktrace capture path in `dreamvm-interp` at exception
    /// raise time, and by the JIT's local-call hook on every `call` /
    /// `call_only` whose target is not in the per-module JIT skip cache. The
    /// second consumer is per-call hot, so the entry search is a binary search
    /// over a lazily-built entry-ip index rather than a scan over `functions`.
    ///
    /// OTP equivalent: `erts_lookup_function_info`, which walks the code index
    /// to map a program counter back to `{Module, Function, Arity}`.
    pub fn function_at_ip(&self, ip: usize) -> Option<&FunctionIr> {
        // FuncInfo fast path: when `ip` lands ON a `FuncInfo` opcode, that
        // opcode IS the function boundary marker -- name it directly via the
        // M:F:A in the operand. Without this, the largest-entry-label-<= ip
        // heuristic below names the *previous* function (whose entry label
        // sits just below the FuncInfo of THIS function), which is a real
        // off-by-one at every function boundary. Surfaces hot when an
        // exception's `process.ip` sits on a FuncInfo (the function-clause
        // sentinel does exactly that), and quietly when a `Return` frame's
        // `return_ip` falls one past the prior function's body just as the
        // next function's FuncInfo begins.
        if let Some(Instruction::FuncInfo {
            function, arity, ..
        }) = self.instructions.get(ip)
            && let Some(func) = self
                .functions
                .iter()
                .find(|f| f.name == *function && f.arity == *arity)
        {
            return Some(func);
        }

        // Pick the function with the highest entry offset that is still <= ip,
        // via one binary search over the ascending entry index.
        let index = self.entry_ip_index.get_or_init(|| {
            let mut entries: Vec<(usize, usize)> = self
                .functions
                .iter()
                .enumerate()
                .filter_map(|(idx, func)| {
                    self.label_offsets.get(&func.entry).map(|&off| (off, idx))
                })
                .collect();
            // Stable sort keeps code order within one entry offset, and the
            // dedup then keeps the earliest such function -- the same choice
            // the strictly-greater scan made.
            entries.sort_by_key(|&(off, _)| off);
            entries.dedup_by_key(|&mut (off, _)| off);
            entries
        });
        let upper = index.partition_point(|&(off, _)| off <= ip);
        index
            .get(upper.checked_sub(1)?)
            .map(|&(_, idx)| &self.functions[idx])
    }
}

// ---------------------------------------------------------------------------
// FunctionIr
// ---------------------------------------------------------------------------

/// Per-function metadata for the lowered IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionIr {
    /// Function name atom.
    pub name: ModuleAtomIndex,
    /// Function arity.
    pub arity: u32,
    /// The label that marks this function's entry point.
    pub entry: Label,
}

// ---------------------------------------------------------------------------
// LineMap -- per-instruction source-location resolution
// ---------------------------------------------------------------------------

/// A resolved `{file, line}` source location for a lowered instruction.
///
/// The interpreter populates a stack frame's `Location` slot from this at
/// exception-raise time, producing the `{M, F, A, [{file, File}, {line, Line}]}`
/// stacktrace shape OTP emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLocation {
    /// Source file name (e.g. `"lists.erl"`). Carried as the literal string
    /// the `.beam`'s `Line` chunk resolved against the `CInf` `source` key /
    /// the chunk's own file table. The interpreter renders this as a charlist
    /// in the stacktrace term, matching OTP's `{file, "mod.erl"}` (the file
    /// term OTP stores in the line table's fname literals).
    pub file: String,
    /// 1-based source line number.
    pub line: u32,
}

/// Sparse source-location index: maps a lowered instruction offset to the
/// `{file, line}` in effect at that offset.
///
/// BEAM emits a `line` opcode *before* the instructions it covers; that
/// location stays in effect until the next `line` opcode. We record one
/// entry per `line` instruction (its lowered IP plus the resolved location),
/// sorted ascending by IP. [`Self::location_at_ip`] binary-searches for the
/// largest entry whose IP is `<= ip`; that is the active location for any
/// instruction between two `line` markers.
///
/// File names are interned into the map's private `files` table so frames
/// sharing a module's source path do not each heap-allocate a copy; entries
/// reference a file by index.
///
/// Empty when the module was compiled without a `Line` chunk (e.g. `+slim`),
/// or hand-synthesised in a test. The interpreter then falls back to the
/// DREAM-internal `[{ip, N}]` diagnostic (uncaught path) or `[]` (caught path
/// matching OTP's no-line-info shape).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineMap {
    /// Interned file names; entries index into this vector.
    files: Vec<String>,
    /// `(instruction_offset, file_index, line)` triples, sorted ascending by
    /// the first element. One per `line` instruction with a resolved location.
    entries: Vec<(usize, u32, u32)>,
}

impl LineMap {
    /// Returns `true` when no line information was recorded (module compiled
    /// without a `Line` chunk, or hand-synthesised).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Push one resolved location for the `line` instruction at `ip`.
    ///
    /// Callers must push in ascending `ip` order (the lowering pass walks
    /// instructions in code order, which guarantees this). The file name is
    /// interned: a repeat of the same path reuses the existing index.
    pub fn push(&mut self, ip: usize, file: &str, line: u32) {
        let file_idx = match self.files.iter().position(|f| f == file) {
            Some(i) => i as u32,
            None => {
                self.files.push(file.to_string());
                (self.files.len() - 1) as u32
            }
        };
        self.entries.push((ip, file_idx, line));
    }

    /// Resolve the `{file, line}` in effect at instruction offset `ip`.
    ///
    /// Returns the location of the most-recent `line` marker at or before
    /// `ip`. `None` when no `line` marker precedes `ip` (or the map is empty),
    /// in which case the caller falls back to the no-location behaviour.
    pub fn location_at_ip(&self, ip: usize) -> Option<ResolvedLocation> {
        let (file, line) = self.location_at_ip_borrowed(ip)?;
        Some(ResolvedLocation {
            file: file.to_owned(),
            line,
        })
    }

    /// Borrow the source file and line active at an instruction offset.
    ///
    /// This uses the same preceding-marker rule as [`Self::location_at_ip`]
    /// without allocating. The borrow remains tied to this immutable map.
    pub fn location_at_ip_borrowed(&self, ip: usize) -> Option<(&str, u32)> {
        // partition_point gives the count of entries with offset <= ip; the
        // last such entry is the active location. (entries is sorted by ip.)
        let idx = self.entries.partition_point(|&(off, _, _)| off <= ip);
        if idx == 0 {
            return None;
        }
        let (_, file_idx, line) = self.entries[idx - 1];
        Some((&self.files[file_idx as usize], line))
    }

    /// Whether any recorded location names source line `line`.
    ///
    /// This is the membership test OTP's line debugger makes before deciding
    /// between its two "cannot set a breakpoint here" verdicts: a line the
    /// module's location table never names is `{badkey, Line}`, while a line it
    /// names but that carries no breakpoint site is `{unsupported, Line}`
    /// (`erl_debugger.c::erl_debugger_breakpoint_3`, whose `found_at_least_once`
    /// flag is set by `erts_find_next_code_for_line` walking exactly this
    /// table).
    pub fn contains_line(&self, line: u32) -> bool {
        self.entries.iter().any(|&(_, _, l)| l == line)
    }
}

/// Per-module line-breakpoint sites: the source lines at which
/// `erl_debugger:breakpoint/3` can install a line breakpoint.
///
/// A module compiled with `erlc +beam_debug_info` carries a `debug_line Kind
/// Location Index Live` marker at every point the line debugger may stop at.
/// Only the `line` kind is a breakpoint site; the `entry` kind marks a function
/// head and OTP deletes it at load (`erts/emulator/beam/emu/ops.tab`:
/// `debug_line a==am_entry u u u => _`), which is why setting a breakpoint on a
/// function-head line answers `{unsupported, Line}`. `cover:compile_beam/1`'s
/// `executable_line` markers are coverage points, not breakpoint sites: they
/// contribute a location-table entry but never appear here.
///
/// Empty for a module compiled without `+beam_debug_info`, for a
/// hand-synthesised module, and for cover-instrumented code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BreakpointLineTable {
    /// `(index into [`DreamModule::functions`], source line)` in code order.
    ///
    /// A line may repeat: OTP keeps one instrumentation point per `debug_line`
    /// marker and several markers can name the same line (its
    /// `build_breakpoints_info_for_fun` folds them into one map key).
    entries: Vec<(u32, u32)>,
}

impl BreakpointLineTable {
    /// Whether the module carries no breakpoint sites at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Record a breakpoint site on source `line` inside function `function`.
    ///
    /// `function` indexes [`DreamModule::functions`]. Callers push in code
    /// order.
    pub fn push(&mut self, function: u32, line: u32) {
        self.entries.push((function, line));
    }

    /// Every `(function index, line)` pair, in code order.
    pub fn entries(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.entries.iter().copied()
    }

    /// Whether source `line` is a breakpoint site anywhere in the module.
    pub fn contains_line(&self, line: u32) -> bool {
        self.entries.iter().any(|&(_, l)| l == line)
    }

    /// Breakpoint-site lines inside the function at `function`, in code order.
    ///
    /// Lines may repeat; callers that build OTP's `#{Line => boolean()}` map
    /// collapse them.
    pub fn lines_for_function(&self, function: u32) -> impl Iterator<Item = u32> + '_ {
        self.entries
            .iter()
            .filter(move |&&(f, _)| f == function)
            .map(|&(_, l)| l)
    }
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
    /// An opcode with no complete DREAM lowering was encountered.
    #[error("unsupported opcode: {0:?}")]
    UnsupportedOpcode(erly_beam_disasm::Opcode),

    /// A complete `FunT` declaration row violates the loader contract.
    #[error("invalid FunT declaration at row {row}: {reason}")]
    InvalidLocalFunDeclaration {
        /// Zero-based source `FunT` row.
        row: usize,
        /// Exact violated declaration law.
        reason: LocalFunDeclarationError,
    },

    /// Exact-capacity storage for the validated declaration projection failed.
    #[error("could not allocate local-fun declaration storage")]
    LocalFunDeclarationStorage,

    /// Storage for the portable module term image could not be allocated.
    #[error("could not allocate portable module term image storage")]
    ModuleTermImageStorage,

    /// The complete portable module term image cannot be named by
    /// [`ModuleTermIndex`].
    #[error("portable module term image exceeds the literal-index domain")]
    ModuleTermImageIndexOverflow,

    /// A resolved literal occurrence does not match its exact LitT source.
    #[error("literal occurrence at index {index} disagrees with the module LitT image")]
    LiteralProvenanceMismatch {
        /// Exact decoded LitT index.
        index: u32,
    },

    /// The decoded module defines one label in more than one function range.
    #[error("decoded label {label} has more than one function owner")]
    AmbiguousLabelOwner {
        /// Duplicate decoded label.
        label: u32,
    },

    /// A decoded label operand cannot fit DREAM's label representation.
    #[error("decoded label {label} exceeds u32")]
    LabelNumberOutOfRange {
        /// Raw decoded label operand.
        label: u64,
    },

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
        /// Canonical module identity.
        module: Atom,
        /// Canonical function identity.
        function: Atom,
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

    /// Storage for the complete portable atom image was unavailable.
    #[error("could not reserve portable module atom image storage")]
    ModuleAtomImageStorage,

    /// The complete portable atom image cannot be indexed by `u32` loci.
    #[error("portable module atom image has too many entries")]
    ModuleAtomImageIndexOverflow,

    /// A serialized exact atom image repeats one canonical identity.
    #[error("portable module atom image repeats atom {0:?}")]
    DuplicateModuleAtom(String),

    /// A grouped native-entry image must contain at least one callable entry.
    #[error("native entry module {module:?} has no functions")]
    EmptyNativeEntryModule {
        /// Canonical module identity requested by the caller.
        module: Atom,
    },

    /// One member of a grouped native-entry image names another module.
    #[error("native entry module expected {expected:?}, found {actual:?}")]
    NativeEntryModuleMismatch {
        /// Canonical module identity assigned to the grouped image.
        expected: Atom,
        /// Canonical module identity carried by the conflicting member.
        actual: Atom,
    },

    /// A grouped native-entry image exceeds its label or instruction domain.
    #[error("native entry module exceeds its executable index domain")]
    NativeEntryModuleIndexOverflow,

    /// Storage for a grouped native-entry module was unavailable.
    #[error("could not reserve native entry module storage")]
    NativeEntryModuleStorage,

    /// Failure decoding a whole-chunk ETF blob (Attr or CInf). Distinct
    /// from [`IrError::OperandMismatch`] because chunk data has no
    /// owning opcode -- it lives at the module level, not at any
    /// individual instruction.
    #[error("chunk {chunk}: {reason}")]
    ChunkDecode {
        /// Chunk identifier (`"attributes"` / `"compile_info"`).
        chunk: &'static str,
        /// Human-readable description of what was wrong.
        reason: String,
    },
}

/// Exact structural failures admitted by complete `FunT` validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LocalFunDeclarationError {
    /// A row names a module other than its containing module.
    #[error("row module does not match the containing module")]
    ModuleMismatch,
    /// The decoded table ordinal disagrees with the row's retained ordinal.
    #[error("old_index does not equal the source table position")]
    TablePositionMismatch,
    /// The table position cannot enter NEW_FUN_EXT's signed legacy field.
    #[error("old_index exceeds the signed legacy field")]
    LegacyIndexOverflow,
    /// Free variables outnumber the total function arity.
    #[error("num_free exceeds total arity")]
    FreeArityExceedsTotal,
    /// Callable arity cannot fit the runtime fun representation.
    #[error("callable arity exceeds 255")]
    CallableArityOverflow,
    /// No decoded function owns the row's entry label.
    #[error("entry label does not name a decoded target")]
    MissingTarget,
    /// Another source row already names this exact target label.
    #[error("entry label is already named by an earlier FunT row")]
    DuplicateTarget,
}

// ---------------------------------------------------------------------------
// Opcode name lookup
// ---------------------------------------------------------------------------

/// Return the canonical name for a BEAM genop number.
///
/// Names cover the opcodes DREAM's interpreter raises
/// `UnsupportedInstruction` for (genops 1-191); unrecognised numbers return
/// `"<unknown>"`.
///
/// Opcode 0 is not a valid BEAM instruction (the table is 1-based). DREAM
/// uses 0 as a sentinel for interpreter-internal errors that are not tied to
/// a specific BEAM opcode (dispatch edge-cases, runtime invariant violations).
/// Those return `"<internal>"`.
pub fn opcode_name(opcode: u32) -> &'static str {
    // genop.tab 1-191: OTP lib/compiler/src/genop.tab
    match opcode {
        0 => "<internal>",
        1 => "label",
        2 => "func_info",
        3 => "int_code_end",
        4 => "call",
        5 => "call_last",
        6 => "call_only",
        7 => "call_ext",
        8 => "call_ext_last",
        9 => "bif0",
        10 => "bif1",
        11 => "bif2",
        12 => "allocate",
        13 => "allocate_heap",
        14 => "allocate_zero",
        15 => "allocate_heap_zero",
        16 => "test_heap",
        17 => "init",
        18 => "deallocate",
        19 => "return",
        20 => "send",
        21 => "remove_message",
        22 => "timeout",
        23 => "loop_rec",
        24 => "loop_rec_end",
        25 => "wait",
        26 => "wait_timeout",
        39 => "is_lt",
        40 => "is_ge",
        41 => "is_eq",
        42 => "is_ne",
        43 => "is_eq_exact",
        44 => "is_ne_exact",
        45 => "is_integer",
        46 => "is_float",
        47 => "is_number",
        48 => "is_atom",
        49 => "is_pid",
        50 => "is_reference",
        51 => "is_port",
        52 => "is_nil",
        53 => "is_binary",
        55 => "is_list",
        56 => "is_nonempty_list",
        57 => "is_tuple",
        58 => "test_arity",
        59 => "select_val",
        60 => "select_tuple_arity",
        61 => "jump",
        62 => "catch",
        63 => "catch_end",
        64 => "move",
        65 => "get_list",
        66 => "get_tuple_element",
        67 => "set_tuple_element",
        69 => "put_list",
        72 => "badmatch",
        73 => "if_end",
        74 => "case_end",
        75 => "call_fun",
        77 => "is_function",
        78 => "call_ext_only",
        96 => "fmove",
        97 => "fconv",
        98 => "fadd",
        99 => "fsub",
        100 => "fmul",
        101 => "fdiv",
        102 => "fnegate",
        104 => "try",
        105 => "try_end",
        106 => "try_case",
        107 => "try_case_end",
        108 => "raise",
        112 => "apply",
        113 => "apply_last",
        114 => "is_boolean",
        115 => "is_function2",
        117 => "bs_get_integer2",
        118 => "bs_get_float2",
        119 => "bs_get_binary2",
        120 => "bs_skip_bits2",
        121 => "bs_test_tail2",
        124 => "gc_bif1",
        125 => "gc_bif2",
        129 => "is_bitstr",
        132 => "bs_match_string",
        133 => "bs_init_writable",
        136 => "trim",
        138 => "bs_get_utf8",
        139 => "bs_skip_utf8",
        140 => "bs_get_utf16",
        141 => "bs_skip_utf16",
        142 => "bs_get_utf32",
        143 => "bs_skip_utf32",
        149 => "on_load",
        152 => "gc_bif3",
        153 => "line",
        154 => "put_map_assoc",
        155 => "put_map_exact",
        156 => "is_map",
        157 => "has_map_fields",
        158 => "get_map_elements",
        159 => "is_tagged_tuple",
        160 => "build_stacktrace",
        161 => "raw_raise",
        162 => "get_hd",
        163 => "get_tl",
        164 => "put_tuple2",
        165 => "bs_get_tail",
        166 => "bs_start_match3",
        167 => "bs_get_position",
        168 => "bs_set_position",
        169 => "swap",
        170 => "bs_start_match4",
        171 => "make_fun3",
        172 => "init_yregs",
        173 => "recv_marker_bind",
        174 => "recv_marker_clear",
        175 => "recv_marker_reserve",
        176 => "recv_marker_use",
        177 => "bs_create_bin",
        178 => "call_fun2",
        179 => "nif_start",
        180 => "badrecord",
        181 => "update_record",
        182 => "bs_match",
        183 => "executable_line",
        184 => "debug_line",
        185 => "bif3",
        186 => "is_any_native_record",
        187 => "is_native_record",
        188 => "get_record_elements",
        189 => "put_record",
        190 => "is_record_accessible",
        191 => "get_record_field",
        _ => "<unknown>",
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // LabelOffsets is the dense-array replacement for the prior
    // `HashMap<Label, usize>`. These pin the API surface every interpreter
    // call site relies on (get/contains_key/iter/insert/from_iter) so the
    // The dense representation must preserve the map-like API every dispatch
    // site relies on.

    #[test]
    fn insert_then_get_returns_offset() {
        let mut t = LabelOffsets::new();
        t.insert(Label(3), 42);
        assert_eq!(t.get(&Label(3)), Some(&42));
    }

    #[test]
    fn absent_label_is_none() {
        let mut t = LabelOffsets::new();
        t.insert(Label(5), 1);
        // Below, above, and inside-the-gap label numbers all resolve to None.
        assert_eq!(t.get(&Label(0)), None);
        assert_eq!(t.get(&Label(4)), None);
        assert_eq!(t.get(&Label(6)), None);
        assert!(!t.contains_key(&Label(4)));
        assert!(t.contains_key(&Label(5)));
    }

    #[test]
    fn later_insert_overwrites_like_hashmap() {
        let mut t = LabelOffsets::new();
        t.insert(Label(2), 10);
        t.insert(Label(2), 20);
        assert_eq!(t.get(&Label(2)), Some(&20));
    }

    #[test]
    fn offset_zero_is_a_real_offset_not_absent() {
        // A label that maps to instruction offset 0 must read back as present
        // (function entries at the head of the stream do exactly this).
        let mut t = LabelOffsets::new();
        t.insert(Label(1), 0);
        assert_eq!(t.get(&Label(1)), Some(&0));
        assert!(t.contains_key(&Label(1)));
    }

    #[test]
    fn iter_yields_present_pairs_in_label_order() {
        let mut t = LabelOffsets::new();
        t.insert(Label(7), 70);
        t.insert(Label(2), 20);
        t.insert(Label(5), 50);
        let pairs: Vec<(Label, usize)> = t.iter().collect();
        assert_eq!(pairs, vec![(Label(2), 20), (Label(5), 50), (Label(7), 70)]);
    }

    #[test]
    fn from_iter_matches_repeated_insert() {
        let built: LabelOffsets = [(Label(1), 0), (Label(4), 12), (Label(4), 99)]
            .into_iter()
            .collect();
        // Last write wins, mirroring HashMap::from_iter / insert semantics.
        assert_eq!(built.get(&Label(1)), Some(&0));
        assert_eq!(built.get(&Label(4)), Some(&99));
        assert_eq!(built.get(&Label(2)), None);
    }

    #[test]
    fn borrowed_function_lookup_matches_owned_tuple_hash_and_equality() {
        use std::hash::{Hash, Hasher};

        use rustc_hash::FxHasher;

        let owned = ("f".parse::<Atom>().expect("valid atom"), 3);
        let lookup_name = "f".parse::<Atom>().expect("valid atom");
        let lookup = FunctionLookup {
            name: &lookup_name,
            arity: 3,
        };

        let mut owned_hash = FxHasher::default();
        owned.hash(&mut owned_hash);
        let mut borrowed_hash = FxHasher::default();
        lookup.hash(&mut borrowed_hash);
        assert_eq!(borrowed_hash.finish(), owned_hash.finish());
        assert!(hashbrown::Equivalent::equivalent(&lookup, &owned));

        let wrong_arity = FunctionLookup {
            name: &lookup_name,
            arity: 4,
        };
        assert!(!hashbrown::Equivalent::equivalent(&wrong_arity, &owned));
    }

    #[test]
    fn portable_term_image_rejects_a_same_ordinal_foreign_locus() {
        let term = erly_etf::Term::SmallInteger(7);
        let left = PortableModuleTermImage::from_parts(
            dreamvm_loader::PortableModuleLiteralImage::new(vec![term.clone()]),
            Vec::new(),
        );
        let right = PortableModuleTermImage::from_parts(
            dreamvm_loader::PortableModuleLiteralImage::new(vec![term]),
            Vec::new(),
        );
        let left_locus = left.indices().next().expect("left image has one locus");
        let right_locus = right.indices().next().expect("right image has one locus");

        assert_eq!(left_locus.ordinal(), right_locus.ordinal());
        assert!(left.get(left_locus).is_some());
        assert!(right.get(right_locus).is_some());
        assert!(left.get(right_locus).is_none());
        assert!(right.get(left_locus).is_none());
    }

    #[test]
    fn grouped_native_entry_module_is_canonical_complete_and_hidden() {
        let module = "native_group".parse::<Atom>().expect("valid module atom");
        let first = "first".parse::<Atom>().expect("valid function atom");
        let second = "second".parse::<Atom>().expect("valid function atom");
        let grouped = DreamModule::native_entry_module(
            &module,
            vec![
                Mfa::new(module.clone(), second.clone(), 0),
                Mfa::new(module.clone(), first.clone(), 2),
                Mfa::new(module.clone(), first.clone(), 1),
                Mfa::new(module.clone(), first.clone(), 2),
            ],
        )
        .expect("one canonical module accepts its native MFA set");

        assert!(grouped.is_native_process_entry());
        assert_eq!(grouped.module_name(), &module);
        assert!(grouped.metadata.exports.is_empty());
        assert_eq!(grouped.functions.len(), 3, "the exact duplicate collapses");
        assert_eq!(grouped.instructions.len(), 6);
        let expected = [(&first, 1, 0), (&first, 2, 2), (&second, 0, 4)];
        for (index, (function, arity, offset)) in expected.into_iter().enumerate() {
            let declared = &grouped.functions[index];
            assert_eq!(grouped.atom(declared.name), Some(function));
            assert_eq!(declared.arity, arity);
            assert_eq!(grouped.label_offsets.get(&declared.entry), Some(&offset));
            assert_eq!(grouped.resolve_function(function, arity), Some(offset));
            assert!(matches!(
                &grouped.instructions[offset..offset + 2],
                [
                    Instruction::Label { .. },
                    Instruction::CallExtOnly {
                        arity: call_arity,
                        dest: ExtFunc {
                            module: call_module,
                            function: call_function,
                            arity: target_arity,
                            bif_slot: None,
                        },
                    },
                ] if *call_arity == arity
                    && *target_arity == arity
                    && grouped.atom(*call_module) == Some(&module)
                    && grouped.atom(*call_function) == Some(function)
            ));
        }

        let foreign = "another_module".parse::<Atom>().expect("valid module atom");
        assert!(matches!(
            DreamModule::native_entry_module(
                &module,
                vec![Mfa::new(foreign.clone(), first, 0)],
            ),
            Err(IrError::NativeEntryModuleMismatch { expected, actual })
                if expected == module && actual == foreign
        ));
    }

    #[test]
    fn function_resolution_is_canonical_not_arc_identity() {
        let module_atom: Atom = "m".parse().expect("valid atom");
        let function_in_image = "f".parse::<Atom>().expect("valid atom");
        let atom_image =
            PortableModuleAtomImage::new(vec![module_atom.clone(), function_in_image.clone()])
                .unwrap();
        let module = atom_image.locus_of(&module_atom).unwrap();
        let function_in_code = atom_image.locus_of(&function_in_image).unwrap();
        // Parse the name independently for every identity. Each Atom therefore
        // owns a distinct Arc allocation; resolution must use canonical
        // content, not Arc identity.
        let function_at_lookup = "f".parse::<Atom>().expect("valid atom");
        assert_eq!(function_in_image, function_at_lookup);

        let mut label_offsets = LabelOffsets::new();
        label_offsets.insert(Label(1), 3);
        let mut module = DreamModule::with_defaults(
            atom_image,
            module,
            vec![FunctionIr {
                name: function_in_code,
                arity: 2,
                entry: Label(1),
            }],
            vec![],
            label_offsets,
        );
        module.metadata.exports = vec![(function_in_code, 2)];

        assert_eq!(module.resolve_function(&function_at_lookup, 2), Some(3));
        assert_eq!(
            module.resolve_exported_function(&function_at_lookup, 2),
            Some(3)
        );
        assert_eq!(module.resolve_function(&function_at_lookup, 3), None);
        assert_eq!(
            module.resolve_exported_function(&function_at_lookup, 3),
            None
        );
    }

    #[test]
    fn dense_select_val_lookup_accepts_only_a_scalar_small() {
        let module_atom: Atom = "select_index".parse().expect("valid atom");
        let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone()]).unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let mut cases = (-2_i64..14)
            .enumerate()
            .map(|(ordinal, value)| {
                (
                    ModuleValue::Small(value),
                    Label(u32::try_from(ordinal + 1).unwrap()),
                )
            })
            .collect::<Vec<_>>();
        cases.push((ModuleValue::Small(3), Label(99)));
        let module = DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![],
            vec![Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: Label(100),
                cases,
            }],
            LabelOffsets::new(),
        );

        assert_eq!(module.select_val_index_lookup(0, -2), Some(Some(Label(1))));
        assert_eq!(module.select_val_index_lookup(0, 3), Some(Some(Label(6))));
        assert_eq!(module.select_val_index_lookup(0, 14), Some(None));
        assert_eq!(module.select_val_index_lookup(1, 3), None);
    }

    #[test]
    fn dense_select_val_lookup_source_has_no_owning_term_boundary() {
        let source = include_str!("lib.rs");
        let signature = source
            .split("pub fn select_val_index_lookup")
            .nth(1)
            .and_then(|tail| tail.split('{').next())
            .expect("the dense select lookup remains present");
        let owning_term = ["value: &", "Term"].concat();

        assert!(signature.contains("value: i64"));
        assert!(!signature.contains(&owning_term));
    }

    fn cache_test_module(name: &str, index: u32) -> Arc<DreamModule> {
        let _ = index;
        let atom: Atom = name.parse().expect("valid atom");
        let atom_image = PortableModuleAtomImage::new(vec![atom.clone()]).unwrap();
        let name = atom_image.locus_of(&atom).unwrap();
        Arc::new(DreamModule::with_defaults(
            atom_image,
            name,
            vec![],
            vec![Instruction::Label { n: 1 }],
            LabelOffsets::new(),
        ))
    }

    #[test]
    fn export_call_cache_validates_epoch_and_module_table() {
        let caller = cache_test_module("caller", 1);

        caller.export_call_cache_put(0, 7, 11, 42);

        assert_eq!(
            caller.export_call_cache_get(0, 7, 11),
            Some(42),
            "matching epoch and module table should hit"
        );
        assert!(
            caller.export_call_cache_get(0, 8, 11).is_none(),
            "code epoch mismatch must miss"
        );
        assert!(
            caller.export_call_cache_get(0, 7, 12).is_none(),
            "module-table snapshot mismatch must miss"
        );
    }

    #[test]
    fn export_call_cache_misses_before_first_write() {
        let caller = cache_test_module("caller", 1);
        // An untouched slot carries module_table_id 0, which never matches a
        // live table's Arc pointer, so it reads as a clean miss for any real
        // dispatch keys.
        assert!(
            caller.export_call_cache_get(0, 7, 11).is_none(),
            "never-written slot must miss"
        );
        // An offset past the instruction table is a miss, not a panic.
        assert!(
            caller.export_call_cache_get(999_999, 7, 11).is_none(),
            "out-of-range offset must miss"
        );
    }

    #[test]
    fn export_call_cache_seqlock_reads_are_never_torn() {
        // Every stored triple ties entry_ip to its (epoch, module_table_id) via
        // `stamp`. A torn seqlock read -- fresh keys validated against a stale
        // offset -- would surface as a hit whose entry_ip disagrees with the
        // keys the reader queried. Hammer one shared slot with racing writers
        // cycling distinct triples and readers asserting that invariant.
        use std::sync::atomic::{AtomicBool, Ordering};

        fn stamp(epoch: u64, table_id: usize) -> usize {
            (epoch as usize)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(table_id.wrapping_mul(0xD1B5_4A32_D192_ED03))
        }

        let caller = cache_test_module("caller", 1);
        let stop = Arc::new(AtomicBool::new(false));
        // A handful of (epoch, module_table_id) pairs; module_table_id is
        // nonzero so it can never collide with an untouched slot.
        let keys: [(u64, usize); 4] = [(1, 101), (2, 202), (3, 303), (4, 404)];

        std::thread::scope(|scope| {
            for w in 0..4 {
                let caller = Arc::clone(&caller);
                let stop = Arc::clone(&stop);
                scope.spawn(move || {
                    let mut i = w;
                    while !stop.load(Ordering::Relaxed) {
                        let (e, m) = keys[i % keys.len()];
                        caller.export_call_cache_put(0, e, m, stamp(e, m));
                        i = i.wrapping_add(1);
                    }
                });
            }
            // Readers run to completion while the writers contend, then we stop
            // the writers so the scope can join them.
            let readers: Vec<_> = (0..4)
                .map(|r| {
                    let caller = Arc::clone(&caller);
                    scope.spawn(move || {
                        for n in 0..200_000usize {
                            let (e, m) = keys[(n + r) % keys.len()];
                            if let Some(entry_ip) = caller.export_call_cache_get(0, e, m) {
                                assert_eq!(
                                    entry_ip,
                                    stamp(e, m),
                                    "torn read: entry_ip does not match its validation keys"
                                );
                            }
                        }
                    })
                })
                .collect();
            for reader in readers {
                reader.join().expect("reader thread panicked (torn read)");
            }
            stop.store(true, Ordering::Relaxed);
        });
    }
}

#[cfg(test)]
mod instruction_size {
    use super::*;

    /// Every loaded module is a `Vec<Instruction>`, walked on the hot dispatch
    /// path, so `size_of::<Instruction>()` is the per-opcode cache footprint:
    /// the enum is the max over 592 variants, so one fat COLD variant taxes the
    /// density of the whole stream. Boxing the cold `MakeFun3` payload keeps
    /// its atom loci and environment vector from setting that width. The next tier is the hot
    /// `ExtFunc`-bearing `CallExt`/`CallExtOnly` (an external call target;
    /// boxing those would add an indirection on the HOT call path -- left
    /// inline). This guard fails if a new or grown variant re-inflates the
    /// enum: box the cold giant rather than taxing every instruction.
    #[test]
    fn instruction_stays_dense() {
        assert_eq!(
            std::mem::size_of::<MakeFun3Args>(),
            88,
            "MakeFun3 must retain old_index without widening the instruction"
        );
        let size = std::mem::size_of::<Instruction>();
        assert_eq!(
            size, 72,
            "size_of::<Instruction>() = {size}, expected 72: box the cold giant \
             (cf. MakeFun3) rather than widening every instruction"
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn local_fun_declarations_add_only_the_bounded_cold_header_delta() {
        type RemovedLambdaIndex =
            std::sync::OnceLock<rustc_hash::FxHashMap<(u32, u32), (ModuleAtomIndex, u32)>>;
        assert_eq!(
            std::mem::size_of::<RemovedLambdaIndex>(),
            40,
            "the base module's removed lazy resolver footprint is explicit"
        );
        assert_eq!(
            std::mem::size_of::<LocalFunDeclarations>(),
            48,
            "installed declarations retain only ordered rows and the canonical projection"
        );
        assert_eq!(
            std::mem::size_of::<ModuleMetadata>(),
            152,
            "portable metadata indices replace detached term owners without retaining validation storage"
        );
        assert_eq!(
            std::mem::size_of::<DreamModule>(),
            696,
            "the module retains one branded source image and one appended portable-root vector"
        );
    }
}
