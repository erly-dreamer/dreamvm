//! Closed object planning, lowering, and artifact inspection.
//!
//! Cranelift emits historical ABI field accesses from scalar descriptors.
//! No finalized function address, executable compiler owner, or runtime
//! binding escapes from this module.
//!
//! ## Module layout
//!
//! - `diagnostics`: `JitError` and the opt-in native diagnostic capture.
//! - `artifact_plan`: artifact module planning and prepared text-artifact builds.
//! - `artifact_emit`: object emission, ELF inspection, manifest and budget observation.
//! - `state`: compiler state, frame offsets, and continuation and unwind plumbing.
//! - `lowering`: `lower_body`, `emit_instrs`, and native-target planning.
//! - `patterns`, `recursion`, `lattice`, `fixnum`, `helper_call`: shapes and
//!   emitters the lowerer draws on.
//! - the integer and term text providers.

#![allow(clippy::result_large_err)]
// Several internal helpers (emit_move, materialize_two, materialize_one)
// pass the FunctionBuilder context and related fields as separate arguments
// to avoid borrowing conflicts (cannot have a compound context struct while
// mutably borrowing sub-fields). The argument counts are a direct consequence
// of Cranelift's builder API split.
#![allow(clippy::too_many_arguments)]

#[cfg(feature = "test-observability")]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
#[cfg(feature = "test-observability")]
use std::rc::Rc;
use std::sync::Arc;

use cranelift_codegen::Context;
use cranelift_codegen::FinalizedRelocTarget;
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, ExternalName, Function, InstBuilder, LibCall, MemFlagsData, SigRef,
    Signature, SourceLoc, UserExternalName, UserFuncName, Value,
};
#[cfg(test)]
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::isa::{CallConv, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, FuncId, Linkage, Module, default_libcall_names};
use cranelift_object::object::{
    self, Object as _, ObjectSection as _, ObjectSymbol as _, RelocationEncoding, RelocationKind,
    RelocationTarget, SectionIndex, SectionKind, SymbolIndex, SymbolKind, SymbolScope,
};
use cranelift_object::{ObjectBuilder, ObjectModule};
use dreamvm_native_code::{
    ARTIFACT_MANIFEST_ENCODING_VERSION, AbiHeader, AbiKind, AbiLayout, ArtifactAbiRequirements,
    ArtifactCallConvention as ManifestCallConvention, ArtifactDefinition,
    ArtifactDefinitionLinkage, ArtifactDimensionKind, ArtifactDimensions, ArtifactFunctionSymbol,
    ArtifactKeyDigest, ArtifactManifest, ArtifactManifestError, ArtifactMaterial,
    ArtifactMaterialKind, ArtifactObjectIdentity, ArtifactRelocation,
    ArtifactRelocationEncoding as ManifestRelocationEncoding, ArtifactRelocationKind,
    ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, CpuProfile, Endianness,
    HELPER_CATALOG_VERSION, NativeCodePlacement, NativeCompilerEvidence,
    NativeDefinitionDiagnostic, NativeDiagnosticArtifactKey, NativeDiagnosticBackend,
    NativeDiagnosticBytes, NativeDiagnosticDefinition, NativeDiagnosticMfa,
    NativeDiagnosticProducerIdentity, NativeDiagnosticProduct, NativeDiagnosticRecord,
    NativeDiagnosticRelocation, NativeDiagnosticRelocationKind, NativeDiagnosticRelocationTarget,
    NativeDiagnosticText, NativeDiagnosticValue, NativeEmissionRecipe, NativeExecutionProduct,
    NativeExitKind, NativeFunctionIdentity, NativeFunctionRole, NativeGuardDisposition,
    NativeGuardKind, NativeHelper, NativeMachineSourceRange, NativeRejectionDiagnostic,
    NativeRejectionPhase, NativeRejectionReason, NativeSemanticDecision, NativeSourceId,
    NativeSourceLocation, NativeSourceSite, NativeTypeFact, NativeTypeFactId, ObjectFormat,
    PersistentArtifactError, PersistentArtifactKey, RuntimeIdentity, StaticArtifactProvider,
    SyntheticSourceKind, TargetSpec, UnsupportedTarget,
};

use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "test-observability")]
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_interp::StandardCost;
#[cfg(feature = "test-observability")]
use dreamvm_ir::CompilerExecutionIr;
use dreamvm_ir::{
    BsMatchCommand, BsStartMode, DreamModule, FunctionIr, Instruction, Label, ModuleAtomIndex,
    ModuleValue, Operand, OperandRole, Register, TypeFactKind,
};
use dreamvm_term::AtomIndex;
use dreamvm_term::fixnum::{
    FIXNUM_MAX, FIXNUM_MIN, HEAP_TAG_MAX, NIL_WORD, SMALL_TAG, TAG_MASK, TAG_SHIFT,
};
use erly_etf::Term;
use erly_symbols::Atom;

use crate::artifact_material::{ArtifactMaterialEncodingError, SerializedArtifactMaterial};
#[cfg(feature = "test-observability")]
use crate::code_observation::{
    CurrentNativeLoweringObservation, JitCurrentNativeDefinitionSnapshot,
    JitCurrentNativeObservationError, JitCurrentNativeObservationPacket, JitNativeFrameField,
    JitNativePublicationKind, PendingNativePublicationSite, build_current_native_packet,
    capture_current_native_definition,
};
use crate::context::{
    MATERIAL_LITERAL_FLAG, MaterialBindingError, MaterialOperand, MaterialRef, MaterializationStore,
};
use crate::legacy_layout::{
    CODE_CTX_LOCAL_CONTEXTS_OFFSET, CODE_CTX_MATERIALS_OFFSET, CODE_CTX_RUNTIME_OFFSET,
    RUNTIME_CTX_HELPERS_OFFSET,
};
use crate::text_artifact_observation::{
    TextArtifactBudgetDeclarations, TextArtifactBudgetDeclaredBytes,
    TextArtifactBudgetFailureStage, TextArtifactBudgetObservation, TextArtifactBudgetSlack,
    TextArtifactBudgetTerminal, TextArtifactObjectReservationObservation,
    TextArtifactObjectReservationTerminal,
};

use crate::legacy_layout::{
    JITFRAME_BAIL, JITFRAME_DEOPT, JITFRAME_NATIVE_RECURSION_YIELD, JITFRAME_OK, JITFRAME_UNWIND,
    JITFRAME_YIELD,
};

mod patterns;
use self::patterns::*;

mod lowering;
use self::lowering::*;

mod state;
pub(crate) use self::state::*;

mod recursion;
pub(crate) use self::recursion::*;

mod helper_call;
use self::helper_call::*;

mod fixnum;
use self::fixnum::*;

mod lattice;
use self::lattice::*;

mod artifact_emit;
pub use self::artifact_emit::*;

mod artifact_plan;
use self::artifact_plan::*;

mod diagnostics;
pub use self::diagnostics::*;

#[cfg(test)]
mod tests;

#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_text_provider;
pub(crate) mod integer_machine_child_proof;
pub(crate) mod integer_text_provider;
pub(crate) mod term_text_provider;
#[cfg(feature = "scoped-transaction-jit")]
pub(crate) mod transaction_text_provider;
