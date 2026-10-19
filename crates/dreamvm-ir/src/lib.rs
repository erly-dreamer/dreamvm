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
mod instruction;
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
pub use instruction::{
    BsConstructSegment, BsFieldFlags, BsMatchCommand, BsStartMode, ExtFunc, FReg, Instruction,
    Label, LabelOffsets, MAX_RECEIVE_TIMEOUT_MS, MakeFun3Args, Operand, Register,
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
pub use source_map::{
    BreakpointLineTable, CoverageLineSlot, LineMap, ModuleCoverageTable, ResolvedLocation,
};
pub use type_facts::{
    FactBound, OperandFactKey, OperandRole, OperandTypeFact, OperandTypeFacts, TypeFactKind,
    project_fact,
};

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

// Re-export BifResolver from dreamvm-term so callers only need to import
// from dreamvm-ir.
pub use dreamvm_term::BifResolver;

#[cfg(test)]
mod tests;
