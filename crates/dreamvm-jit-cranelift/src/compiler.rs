//! Closed object planning, lowering, and artifact inspection.
//!
//! Cranelift emits historical ABI field accesses from scalar descriptors.
//! No finalized function address, executable compiler owner, or runtime
//! binding escapes from this module.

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
#[cfg(feature = "unsafe-jit")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "test-observability")]
use std::rc::Rc;
use std::sync::Arc;
#[cfg(feature = "test-observability")]
use std::sync::Mutex;
#[cfg(feature = "test-observability")]
use std::time::Instant;

use cranelift_codegen::Context;
use cranelift_codegen::FinalizedRelocTarget;
use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, ExternalName, Function, InstBuilder, LibCall, MemFlagsData, SigRef,
    Signature, SourceLoc, UserExternalName, UserFuncName, Value,
};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa, TargetIsa};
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
    PersistentArtifactError, PersistentArtifactKey, RuntimeIdentity,
    StaticArtifactProvider, SyntheticSourceKind, TargetSpec, UnsupportedTarget,
};

use dreamvm_bif_erlang::{BifTable, IntFastOp};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_interp::{CostModel, StandardCost};
use crate::legacy_layout::LegacyRecursionSite;
#[cfg(feature = "test-observability")]
use dreamvm_ir::CompilerExecutionIr;
use dreamvm_ir::{
    BsMatchCommand, BsStartMode, DreamModule, FunctionIr, Instruction, Label, ModuleAtomIndex,
    ModuleValue, Operand, OperandRole, Register, TypeFactKind,
};
use dreamvm_term::fixnum::{
    FIXNUM_MAX, FIXNUM_MIN, HEAP_TAG_MAX, NIL_WORD, SMALL_TAG, TAG_MASK, TAG_SHIFT,
};
use dreamvm_term::{AtomIndex, Term};
use erly_symbols::Atom;

use crate::artifact_material::{ArtifactMaterialEncodingError, SerializedArtifactMaterial};
#[cfg(feature = "test-observability")]
use crate::code_observation::{
    CurrentNativeLoweringObservation, JitCurrentNativeDefinitionSnapshot,
    JitCurrentNativeObservationError, JitCurrentNativeObservationPacket, JitNativeFrameField,
    JitNativePublicationKind, PendingNativePublicationSite, build_current_native_packet,
    capture_current_native_definition,
};
use crate::context::{MATERIAL_LITERAL_FLAG, MaterialBindingError, MaterialOperand, MaterialRef, MaterializationStore};
use crate::legacy_layout::{
    CODE_CTX_LOCAL_CONTEXTS_OFFSET, CODE_CTX_MATERIALS_OFFSET, CODE_CTX_RUNTIME_OFFSET,
    CODE_CTX_SLOTS_OFFSET, DISPATCH_SLOT_TARGET_OFFSET, NATIVE_TARGET_CODE_CTX_OFFSET,
    NATIVE_TARGET_ENTRY_OFFSET, RUNTIME_CTX_EPOCH_OFFSET, RUNTIME_CTX_HELPERS_OFFSET,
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
#[cfg(feature = "unsafe-jit")]
use crate::legacy_layout::{
    JITFRAME_PROCESS_EXIT, JITFRAME_PROCESS_STEP_CONTINUE, JITFRAME_PROCESS_STEP_WAIT,
};
// These imports are only used in the unsafe-jit execution path.
#[cfg(feature = "unsafe-jit")]
use crate::legacy_layout::{JITFRAME_EXCEPTION, X_REG_COUNT};

// ---------------------------------------------------------------------------
// JitError
// ---------------------------------------------------------------------------

/// Errors produced by the JIT compiler.
#[derive(Debug, thiserror::Error)]
pub enum JitError {
    /// A BEAM opcode outside the supported JIT set was encountered.
    #[error("unsupported opcode for JIT: {name}")]
    UnsupportedOpcode {
        /// Opcode variant name.
        name: &'static str,
    },

    /// A portable atom coordinate does not belong to the module being
    /// compiled.
    #[error("foreign module atom coordinate reached JIT compilation")]
    ForeignAtomLocus,

    /// Portable material could not bind through the exact activated owner.
    #[error(transparent)]
    MaterialBinding(#[from] MaterialBindingError),

    /// Cranelift module error.
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// Function atom index.
        name: AtomIndex,
        /// Function arity.
        arity: u32,
    },

    /// An opt-in native diagnostic could not preserve the schema's complete
    /// evidence contract. Normal compilation never enters this path.
    #[error("native diagnostic capture failed: {message}")]
    DiagnosticCapture {
        /// Exact capture invariant that could not be represented truthfully.
        message: String,
    },
}

// Opt-in native diagnostic capture.

/// Compile-scoped collector for one exact native definition.
///
/// The collector owns no global or thread-local state. Existing compiler and
/// artifact APIs do not allocate diagnostic data; their inner calls pass
/// `None`. The observed entry points accept this batch explicitly and append a
/// record only when the selected entry-label/role is emitted.
pub struct NativeDiagnosticBatch {
    selected: NativeFunctionIdentity,
    comparison: NativeDiagnosticArtifactKey,
    records: Vec<NativeDiagnosticRecord>,
    #[cfg(feature = "test-observability")]
    current_native_definitions: Vec<JitCurrentNativeDefinitionSnapshot>,
}

impl NativeDiagnosticBatch {
    /// Select one exact definition and the static artifact used only as the
    /// matched AOT/JIT comparison key.
    pub fn new(selected: NativeFunctionIdentity, comparison: &PersistentArtifactKey) -> Self {
        Self {
            selected,
            comparison: NativeDiagnosticArtifactKey::new(comparison),
            records: Vec::new(),
            #[cfg(feature = "test-observability")]
            current_native_definitions: Vec::new(),
        }
    }

    /// Return the exact selected entry-label/role identity.
    pub const fn selected(&self) -> NativeFunctionIdentity {
        self.selected
    }

    /// Return the canonical static comparison identity.
    pub const fn comparison_artifact(&self) -> &NativeDiagnosticArtifactKey {
        &self.comparison
    }

    /// Return records captured by observed compiler invocations.
    pub fn records(&self) -> &[NativeDiagnosticRecord] {
        &self.records
    }

    /// Consume the compile-scoped collector.
    pub fn into_records(self) -> Vec<NativeDiagnosticRecord> {
        self.records
    }

    /// Join the selected current-native definitions to validated VM-neutral
    /// execution facts.
    ///
    /// The returned definition counters describe static emitted work. Dynamic
    /// native entry and outcome counts remain in
    /// [`dreamvm_native_code::NativeBoundarySnapshot`] and use a separate
    /// execution denominator.
    ///
    /// # Errors
    ///
    /// Returns [`JitCurrentNativeObservationError`] when `execution` does not
    /// bind to the exact activated owner's module, names a different function,
    /// or this batch retained no selected definition.
    #[cfg(feature = "test-observability")]
    pub fn current_native_observation_packet(
        &self,
        owner: &ActivatedExecutionModule,
        execution: &CompilerExecutionIr,
    ) -> Result<JitCurrentNativeObservationPacket, JitCurrentNativeObservationError> {
        build_current_native_packet(
            owner,
            execution,
            self.selected,
            &self.current_native_definitions,
        )
    }

    fn wants(
        &self,
        source: dreamvm_ir::BeamSourceIdentity,
        function: NativeFunctionIdentity,
    ) -> bool {
        function == self.selected
            && matches!(source, dreamvm_ir::BeamSourceIdentity::RawBeam(raw) if raw == self.comparison.raw_beam())
    }

    fn push(&mut self, capture: DiagnosticDefinitionCapture) -> Result<(), JitError> {
        #[cfg(feature = "test-observability")]
        {
            let (record, current_native) = capture.finish()?;
            self.push_record(record)?;
            self.current_native_definitions.push(current_native);
            Ok(())
        }
        #[cfg(not(feature = "test-observability"))]
        self.push_record(capture.finish()?)
    }

    fn push_record(&mut self, record: NativeDiagnosticRecord) -> Result<(), JitError> {
        // Run the strict standalone validator while the producer still owns
        // every piece of evidence. This catches noncanonical construction at
        // the compiler boundary instead of persisting a record no reader can
        // accept.
        let bytes = record
            .canonical_bytes()
            .map_err(|error| JitError::DiagnosticCapture {
                message: error.to_string(),
            })?;
        NativeDiagnosticRecord::decode(&bytes).map_err(|error| JitError::DiagnosticCapture {
            message: error.to_string(),
        })?;
        self.records.push(record);
        Ok(())
    }
}

struct DiagnosticDefinitionCapture {
    definition: NativeDiagnosticDefinition,
    producer: NativeDiagnosticProducerIdentity,
    comparison_artifact: NativeDiagnosticArtifactKey,
    recipe: NativeEmissionRecipe,
    symbol: String,
    catalog_entry: Option<u32>,
    function_names: BTreeMap<u32, NativeFunctionIdentity>,
    lowering: DiagnosticLoweringCapture,
    pending_evidence: Option<PendingCompilerEvidence>,
    #[cfg(feature = "test-observability")]
    current_native: Option<JitCurrentNativeDefinitionSnapshot>,
    placement: Option<NativeCodePlacement>,
}

struct PendingCompilerEvidence {
    raw_clif: NativeDiagnosticText,
    canonical_clif: NativeDiagnosticText,
    vcode: Option<NativeDiagnosticText>,
    machine_code: NativeDiagnosticBytes,
    source_ranges: Vec<NativeMachineSourceRange>,
    #[cfg_attr(not(feature = "test-observability"), allow(dead_code))]
    machine_stack_slots: usize,
    frame_to_fp_offset: u32,
    alignment: u32,
    relocations: Vec<NativeDiagnosticRelocation>,
}

impl DiagnosticDefinitionCapture {
    #[allow(clippy::too_many_arguments)]
    fn live(
        module: &DreamModule,
        func_ir: &FunctionIr,
        function: NativeFunctionIdentity,
        producer: NativeDiagnosticProducerIdentity,
        comparison_artifact: NativeDiagnosticArtifactKey,
        recipe: NativeEmissionRecipe,
        symbol: String,
        source_ips: &[usize],
        function_names: BTreeMap<u32, NativeFunctionIdentity>,
    ) -> Self {
        Self {
            definition: NativeDiagnosticDefinition::live_jit(
                module.metadata.source_identity,
                function,
                diagnostic_navigation(module, func_ir),
            ),
            producer,
            comparison_artifact,
            recipe,
            symbol,
            catalog_entry: None,
            function_names,
            lowering: DiagnosticLoweringCapture::new(source_ips),
            pending_evidence: None,
            #[cfg(feature = "test-observability")]
            current_native: None,
            placement: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn static_artifact(
        module: &DreamModule,
        func_ir: &FunctionIr,
        function: NativeFunctionIdentity,
        artifact: ArtifactKeyDigest,
        producer: NativeDiagnosticProducerIdentity,
        comparison_artifact: NativeDiagnosticArtifactKey,
        recipe: NativeEmissionRecipe,
        symbol: String,
        catalog_entry: Option<u32>,
        source_ips: &[usize],
        function_names: BTreeMap<u32, NativeFunctionIdentity>,
    ) -> Result<Self, JitError> {
        let dreamvm_ir::BeamSourceIdentity::RawBeam(raw) = module.metadata.source_identity else {
            return Err(JitError::DiagnosticCapture {
                message: "static diagnostic source is synthetic".to_owned(),
            });
        };
        Ok(Self {
            definition: NativeDiagnosticDefinition::static_artifact(
                raw,
                artifact,
                function,
                diagnostic_navigation(module, func_ir),
            ),
            producer,
            comparison_artifact,
            recipe,
            symbol,
            catalog_entry,
            function_names,
            lowering: DiagnosticLoweringCapture::new(source_ips),
            pending_evidence: None,
            #[cfg(feature = "test-observability")]
            current_native: None,
            placement: None,
        })
    }

    fn finish(self) -> Result<FinishedDiagnosticCapture, JitError> {
        #[cfg(feature = "test-observability")]
        let current_native = self
            .current_native
            .ok_or_else(|| JitError::DiagnosticCapture {
                message: format!(
                    "definition {:?} has no current-native work observation",
                    self.definition.shared()
                ),
            })?;
        let pending = self
            .pending_evidence
            .ok_or_else(|| JitError::DiagnosticCapture {
                message: format!(
                    "definition {:?} has no compiled evidence",
                    self.definition.shared()
                ),
            })?;
        let placement = self.placement.ok_or_else(|| JitError::DiagnosticCapture {
            message: format!(
                "definition {:?} has no final placement",
                self.definition.shared()
            ),
        })?;
        let record = NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition: self.definition,
            producer: self.producer,
            comparison_artifact: Some(self.comparison_artifact),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: self.recipe,
            symbol: self.symbol,
            catalog_entry: self.catalog_entry,
            sources: self.lowering.sources,
            decisions: self.lowering.decisions,
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: pending.raw_clif,
                canonical_clif: pending.canonical_clif,
                vcode: pending.vcode,
                machine_code: pending.machine_code,
                placement,
                source_ranges: pending.source_ranges,
                frame_to_fp_offset: pending.frame_to_fp_offset,
                alignment: pending.alignment,
                relocations: pending.relocations,
            }),
        });
        #[cfg(feature = "test-observability")]
        return Ok((record, current_native));
        #[cfg(not(feature = "test-observability"))]
        Ok(record)
    }
}

#[cfg(feature = "test-observability")]
type FinishedDiagnosticCapture = (NativeDiagnosticRecord, JitCurrentNativeDefinitionSnapshot);
#[cfg(not(feature = "test-observability"))]
type FinishedDiagnosticCapture = NativeDiagnosticRecord;

fn diagnostic_navigation(module: &DreamModule, func_ir: &FunctionIr) -> Vec<NativeDiagnosticMfa> {
    vec![NativeDiagnosticMfa::new(
        module.module_name().as_str(),
        module
            .atom(func_ir.name)
            .expect("a diagnostic function belongs to its module image")
            .as_str(),
        func_ir.arity,
        func_ir.entry.0,
    )]
}

struct DiagnosticLoweringCapture {
    sources: Vec<NativeSourceSite>,
    beam_sources: HashMap<usize, NativeSourceId>,
    synthetic_sources: HashMap<(SyntheticSourceKind, Option<usize>), NativeSourceId>,
    decisions: Vec<NativeSemanticDecision>,
    fact_ids: HashMap<(usize, OperandRole), NativeTypeFactId>,
    next_fact: usize,
    #[cfg(feature = "test-observability")]
    current_native: Rc<RefCell<CurrentNativeLoweringObservation>>,
}

fn diagnostic_isa() -> Result<OwnedTargetIsa, cranelift_module::ModuleError> {
    let mut flags = settings::builder();
    flags.set("preserve_frame_pointers", "true")?;
    // Keep these explicit here because `JITBuilder::with_flags` used to set
    // them internally. Moving ISA ownership into DREAM must not change the
    // shipped relocation policy.
    flags.set("use_colocated_libcalls", "false")?;
    flags.set("is_pic", "false")?;
    let isa_builder = cranelift_native::builder().unwrap_or_else(|message| {
        panic!("host machine is not supported: {message}");
    });
    Ok(isa_builder.finish(settings::Flags::new(flags))?)
}

fn diagnostic_producer(
    comparison: &NativeDiagnosticArtifactKey,
    isa: &dyn TargetIsa,
    cpu_profile: CpuProfile,
    per_function_sections: bool,
) -> NativeDiagnosticProducerIdentity {
    let key = comparison.decode_key();
    let mut dimensions = key.dimensions().clone();
    dimensions.compiler = CompilerIdentity {
        backend: "cranelift".to_owned(),
        version: cranelift_codegen::VERSION.to_owned(),
        shared_flags: isa
            .flags()
            .iter()
            .map(|value| (value.name.to_owned(), value.value_string()))
            .collect(),
    };
    dimensions.target = TargetSpec {
        triple: isa.triple().to_string(),
        object_format: ObjectFormat::Elf,
        endianness: if isa.endianness() == cranelift_codegen::ir::Endianness::Little {
            Endianness::Little
        } else {
            Endianness::Big
        },
        pointer_width: isa.pointer_type().bits() as u8,
        cpu_profile,
        isa_flags: isa
            .isa_flags()
            .into_iter()
            .map(|value| (value.name.to_owned(), value.value_string()))
            .collect(),
    };
    let flags = isa.flags();
    dimensions.codegen = CodegenPolicy {
        optimization_level: flags.opt_level().to_string(),
        calling_convention: match isa.default_call_conv() {
            CallConv::SystemV => "system_v".to_owned(),
            other => format!("{other:?}").to_ascii_lowercase(),
        },
        relocation_model: if flags.is_pic() {
            "pic".to_owned()
        } else {
            "non_pic".to_owned()
        },
        code_model: "small".to_owned(),
        preserve_frame_pointers: flags.preserve_frame_pointers(),
        unwind: flags.unwind_info(),
        per_function_sections,
        use_colocated_libcalls: flags.use_colocated_libcalls(),
    };
    NativeDiagnosticProducerIdentity::new(comparison.raw_beam(), dimensions)
}

impl DiagnosticLoweringCapture {
    fn new(source_ips: &[usize]) -> Self {
        let mut sources = Vec::new();
        let mut beam_sources = HashMap::new();
        for &offset in source_ips {
            if beam_sources.contains_key(&offset) {
                continue;
            }
            let id = NativeSourceId::from_index(sources.len())
                .expect("one native definition source table fits u32");
            sources.push(NativeSourceSite::new(
                id,
                NativeSourceLocation::BeamInstruction {
                    offset: offset as u64,
                },
            ));
            beam_sources.insert(offset, id);
        }
        Self {
            sources,
            beam_sources,
            synthetic_sources: HashMap::new(),
            decisions: Vec::new(),
            fact_ids: HashMap::new(),
            next_fact: 0,
            #[cfg(feature = "test-observability")]
            current_native: Rc::new(RefCell::new(CurrentNativeLoweringObservation::default())),
        }
    }

    fn beam(&self, offset: usize) -> NativeSourceId {
        self.beam_sources[&offset]
    }

    fn synthetic(
        &mut self,
        kind: SyntheticSourceKind,
        nearest_beam_offset: Option<usize>,
    ) -> NativeSourceId {
        let key = (kind, nearest_beam_offset);
        if let Some(&id) = self.synthetic_sources.get(&key) {
            return id;
        }
        let id = NativeSourceId::from_index(self.sources.len())
            .expect("one native definition source table fits u32");
        self.sources.push(NativeSourceSite::new(
            id,
            NativeSourceLocation::Synthetic {
                kind,
                nearest_beam_offset: nearest_beam_offset.map(|offset| offset as u64),
            },
        ));
        self.synthetic_sources.insert(key, id);
        id
    }

    fn set_beam_source(&self, builder: &mut FunctionBuilder<'_>, offset: usize) {
        builder.set_srcloc(SourceLoc::new(self.beam(offset).cranelift_bits()));
    }

    fn set_synthetic_source(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        kind: SyntheticSourceKind,
        nearest_beam_offset: Option<usize>,
    ) {
        let source = self.synthetic(kind, nearest_beam_offset);
        builder.set_srcloc(SourceLoc::new(source.cranelift_bits()));
    }

    fn record_available_facts(&mut self, module: &DreamModule, instr: &Instruction, offset: usize) {
        let source = self.beam(offset);
        for role in [
            OperandRole::A,
            OperandRole::B,
            OperandRole::C,
            OperandRole::Src,
            OperandRole::Dst,
        ] {
            let Some(fact) = module.operand_type_facts.get(offset, role) else {
                continue;
            };
            let Some(value) = diagnostic_operand_value(instr, role) else {
                continue;
            };
            let fact_id = NativeTypeFactId::from_index(self.next_fact)
                .expect("one native definition fact table fits u32");
            self.next_fact += 1;
            self.fact_ids.insert((offset, role), fact_id);
            self.decisions
                .push(NativeSemanticDecision::TypeFactAvailable {
                    fact_id,
                    source,
                    value,
                    fact: match fact.kind {
                        TypeFactKind::SmallInteger => NativeTypeFact::SmallInteger,
                        TypeFactKind::Integer => NativeTypeFact::Integer,
                        TypeFactKind::Float => NativeTypeFact::Float,
                    },
                });
        }
    }

    fn guard(&mut self, source: NativeSourceId, kind: NativeGuardKind) {
        self.decisions.push(NativeSemanticDecision::Guard {
            source,
            kind,
            disposition: NativeGuardDisposition::Emitted,
        });
    }

    fn helper(&mut self, source: NativeSourceId, helper: NativeHelper) {
        self.decisions
            .push(NativeSemanticDecision::HelperCall { source, helper });
    }

    fn exit(&mut self, source: NativeSourceId, kind: NativeExitKind) {
        self.decisions
            .push(NativeSemanticDecision::Exit { source, kind });
    }

    fn consume_fact(&mut self, offset: usize, role: OperandRole) {
        let fact_id = self.fact_ids[&(offset, role)];
        self.decisions
            .push(NativeSemanticDecision::TypeFactConsumed {
                fact_id,
                source: self.beam(offset),
            });
        let guard = self.synthetic(SyntheticSourceKind::Guard, Some(offset));
        self.decisions.push(NativeSemanticDecision::Guard {
            source: guard,
            kind: NativeGuardKind::Type,
            disposition: NativeGuardDisposition::Elided,
        });
    }

    fn materialization(
        &mut self,
        offset: usize,
        kind: ArtifactMaterialKind,
        ordinal: usize,
    ) -> Result<(), JitError> {
        let ordinal = u32::try_from(ordinal).map_err(|_| JitError::DiagnosticCapture {
            message: "diagnostic material ordinal does not fit u32".to_owned(),
        })?;
        let source = self.synthetic(SyntheticSourceKind::Material, Some(offset));
        self.decisions
            .push(NativeSemanticDecision::Materialization {
                source,
                kind,
                ordinal,
            });
        Ok(())
    }
}

fn diagnostic_operand_value(
    instr: &Instruction,
    role: OperandRole,
) -> Option<NativeDiagnosticValue> {
    let operand = match (instr, role) {
        (Instruction::GcBif2 { a, .. } | Instruction::Bif2 { a, .. }, OperandRole::A) => Some(a),
        (Instruction::GcBif2 { b, .. } | Instruction::Bif2 { b, .. }, OperandRole::B) => Some(b),
        (Instruction::IsInteger { src, .. }, OperandRole::Src) => Some(src),
        (
            Instruction::BsStartMatch3 { src, .. } | Instruction::BsStartMatch4 { src, .. },
            OperandRole::Src,
        ) => Some(src),
        _ => None,
    };
    if role == OperandRole::Dst {
        return Some(NativeDiagnosticValue::Result);
    }
    match operand? {
        Operand::Register(Register::X(index)) => Some(NativeDiagnosticValue::X(u32::from(*index))),
        Operand::Register(Register::Y(index)) => Some(NativeDiagnosticValue::Y(u32::from(*index))),
        Operand::Literal(_) => None,
    }
}

fn module_atom(module: &DreamModule, index: ModuleAtomIndex) -> Result<&Atom, JitError> {
    module.atom(index).ok_or(JitError::ForeignAtomLocus)
}

fn function_locus(
    module: &DreamModule,
    name: &AtomIndex,
    arity: u32,
) -> Result<ModuleAtomIndex, JitError> {
    module
        .functions
        .iter()
        .find(|function| function.arity == arity && module.atom(function.name) == Some(name.atom()))
        .map(|function| function.name)
        .ok_or_else(|| JitError::FunctionNotFound {
            name: name.clone(),
            arity,
        })
}

/// Current-code external dispatch remains an MFA resolution point. Unlike a
/// local JIT cache entry, it does not represent an old frame's generation.
type DispatchKey = (Atom, Atom, u32);

fn dispatch_key(module: &Atom, name: &Atom, arity: u32) -> DispatchKey {
    (module.clone(), name.clone(), arity)
}

fn dispatch_key_for_ext(
    module: &DreamModule,
    dest: &dreamvm_ir::ExtFunc,
) -> Result<DispatchKey, JitError> {
    let target_module = module.atom(dest.module).ok_or(JitError::ForeignAtomLocus)?;
    let target_function = module
        .atom(dest.function)
        .ok_or(JitError::ForeignAtomLocus)?;
    Ok(dispatch_key(target_module, target_function, dest.arity))
}

#[cfg(feature = "unsafe-jit")]
fn static_module_matches_current(module: &DreamModule, current: Option<&DreamModule>) -> bool {
    current.is_some_and(|current| {
        RuntimeModuleIdentity::of(current) == RuntimeModuleIdentity::of(module)
    })
}

#[derive(Clone, Copy)]
pub(crate) struct ExtRawFixnumOp {
    op: IntFastOp,
    a_x: usize,
    b_x: usize,
    dst_x: usize,
    reduction_cost: i32,
}

/// Count of functions that took the cross-module `CallExt` native-lowering path
/// (P1/P2), across every thread's compiler. Observability for tests + the perf
/// lab: a nonzero count proves the ext-caller path activated (vs. a silent
/// deopt-to-interpreter fallback). Monotonic, process-global, `Relaxed` (a
/// diagnostic counter with no ordering obligations).
static EXT_CALLER_LOWERINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return how many functions have native-lowered a cross-module
/// `CallExt`/`CallExtOnly` in this process.
pub fn ext_caller_lowerings() -> u64 {
    EXT_CALLER_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Count of static BIF `CallExt` sites lowered directly in native code.
///
/// Admitted cases include `erlang:++/2` and the exact checked
/// `counters:add/3` tail window. Diagnostic only, `Relaxed`.
static STATIC_BIF_CALLEXT_LOWERINGS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Return the number of static BIF `CallExt` sites lowered in this process.
pub fn static_bif_callext_lowerings() -> u64 {
    STATIC_BIF_CALLEXT_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Count of retained static entries that completed natively without deopting.
///
/// This diagnostic is monotonic and process-global. A completion rules out a
/// bytecode replay after a native guard miss, which lets generated-executable
/// tests prove that a linked entry actually ran.
static STATIC_ENTRY_NATIVE_COMPLETIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Count of dynamically compiled entries that completed without deopting.
///
/// This diagnostic complements the retained-entry counter so generated
/// executable tests can prove that an exact-source variant used the ordinary
/// hot dynamic tier rather than retained text or bytecode replay.
#[cfg(feature = "test-observability")]
static DYNAMIC_ENTRY_NATIVE_COMPLETIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Count of retained static recursion continuations re-entered natively.
///
/// A nonzero delta proves a parked retained SCC resumed through its linked
/// wrapper instead of materializing its continuation into interpreter frames.
static STATIC_ENTRY_NATIVE_RESUMES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Return how many retained static entries have been invoked in this process.
#[doc(hidden)]
pub fn static_entry_native_attempts() -> u64 {
    STATIC_ENTRY_NATIVE_ATTEMPTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many retained static entries completed natively in this process.
#[doc(hidden)]
pub fn static_entry_native_completions() -> u64 {
    STATIC_ENTRY_NATIVE_COMPLETIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many dynamically compiled entries completed natively.
#[doc(hidden)]
#[cfg(feature = "test-observability")]
pub fn dynamic_entry_native_completions() -> u64 {
    DYNAMIC_ENTRY_NATIVE_COMPLETIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Return how many retained static recursion continuations resumed natively.
#[doc(hidden)]
pub fn static_entry_native_resumes() -> u64 {
    STATIC_ENTRY_NATIVE_RESUMES.load(std::sync::atomic::Ordering::Relaxed)
}

static STATIC_ENTRY_NATIVE_ATTEMPTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Monotonic counter of recursion-SCC batch compiles (self-recursion, mutual
/// non-tail recursion, and tail-call cycles). Incremented once per
/// [`compile_scc`] call; read by activation tests to prove a bench workload
/// really did take the native recursion path (not a silent deopt). Diagnostic
/// only, `Relaxed`.
static RECURSIVE_SCC_LOWERINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of recursion-SCC batch compiles this process has
/// performed, including self, mutual, and tail-call cycles.
pub fn recursive_scc_lowerings() -> u64 {
    RECURSIVE_SCC_LOWERINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Monotonic count of exact-generation entries inserted into a JIT cache.
/// Diagnostic only; activation tests use it to rule out interpreter-only
/// success when exercising cache identity.
static JIT_CACHE_INSERTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of exact-generation JIT cache insertions in this process.
pub fn jit_cache_insertions() -> u64 {
    JIT_CACHE_INSERTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Monotonic counter of Tier-2 unboxed-lattice activations. Incremented once
/// per self-tail loop whose loop-header PHI is established, and once per
/// straight-line leaf region that keeps raw fixnum values between BIF ops.
/// Read by activation tests to prove a workload really did take the lattice
/// path. Diagnostic only, `Relaxed`.
static LATTICE_ACTIVATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Return the number of regions that activated the unboxed lattice in this
/// process.
pub fn lattice_activations() -> u64 {
    LATTICE_ACTIVATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The resolved non-member native call-out targets of a recursion SCC
/// (`entry-label -> FuncId + exact context ordinal`) plus the owned compiled
/// callees whose bindings and code must outlive the calling body.
#[derive(Debug, Clone, Copy)]
struct NativeCalleeEdge {
    identity: NativeFunctionIdentity,
    func_id: FuncId,
    context_ordinal: usize,
}

type NativeMap = HashMap<u32, NativeCalleeEdge>;

/// One value-only definition in the canonical per-module artifact graph.
///
/// `local_contexts` is the dense context-ordinal projection for direct local
/// callees. It names stable definition identities, never Cranelift `FuncId`s or
/// live JIT bindings. Catalog classification is deliberately separate from the
/// definition role: internal bodies and callable entries can share the same
/// symbol vocabulary without sharing link-retention policy.
///
/// `recipe` is the graph authority for later object emission. It records the
/// selected emission family and canonical SCC member/body relationships so an
/// object adapter never has to recover them from a role or rerun recursion
/// analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
enum ArtifactCallConvention {
    /// Use the target ISA's default calling convention (`main_sig(..., None)`).
    Standard,
    /// Use Cranelift's tail-call ABI (`main_sig(..., Some(CallConv::Tail))`).
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
enum ArtifactEmissionRecipe {
    Ordinary {
        entry_label: u32,
    },
    ListFilterRemNeZero {
        entry_label: u32,
        cost_pack: u64,
    },
    RecursionBody {
        members: Vec<u32>,
        selected_entry: u32,
        calling_convention: ArtifactCallConvention,
    },
    TailEntryWrapper {
        body: NativeFunctionIdentity,
    },
    FusedCall {
        members: Vec<u32>,
        selected_entry: u32,
    },
    FusedSharedBody {
        members: Vec<u32>,
    },
    FusedEntryWrapper {
        entry_label: u32,
        body: NativeFunctionIdentity,
    },
    FusedTail {
        members: Vec<u32>,
        selected_entry: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactDefinitionPlan {
    identity: NativeFunctionIdentity,
    symbol: String,
    catalog_entry: bool,
    local_contexts: Vec<NativeFunctionIdentity>,
    recipe: ArtifactEmissionRecipe,
}

/// Exact persistent identity retained by a production artifact plan.
///
/// Digest-only construction exists solely for focused synthetic graph tests;
/// the variant does not exist in a non-test build.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ArtifactPlanKey {
    Persistent(Box<PersistentArtifactKey>),
    #[cfg(test)]
    TestDigest(ArtifactKeyDigest),
}

impl ArtifactPlanKey {
    fn digest(&self) -> ArtifactKeyDigest {
        match self {
            Self::Persistent(key) => key.digest(),
            #[cfg(test)]
            Self::TestDigest(digest) => *digest,
        }
    }
}

/// Why a module cannot produce a persistent artifact definition plan.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum ArtifactPlanError {
    /// The module has no complete raw BEAM representation to key.
    #[error("synthetic modules cannot produce persistent native artifacts")]
    SyntheticSource,
    /// The key names different complete BEAM bytes than the lowered module.
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch { module: [u8; 32], key: [u8; 32] },
}

/// Canonical closed native definition graph for one exact BEAM module.
///
/// The graph is build-time planning only. It contains no object backend,
/// manifest, runtime registration, executable pointer, or context layout. Its
/// fixed lowering policy is the persistent counterpart of the live JIT's
/// benchmark-tunable policy.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactModulePlan {
    artifact_key: ArtifactPlanKey,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    rejected_entries: BTreeSet<u32>,
    rejection_provenance: BTreeMap<u32, StaticEntryRejection>,
    catalog_identities: BTreeMap<u32, NativeFunctionIdentity>,
}

/// Linkage selected by the private object-consumer adapter.
///
/// This is intentionally not persistent manifest or native-ABI vocabulary.
/// Catalog entries must remain externally referenceable by the catalog object;
/// implementation bodies remain object-local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactConsumerLinkage {
    CatalogEntry,
    InternalBody,
}

impl ArtifactConsumerLinkage {
    fn cranelift(self) -> Linkage {
        match self {
            Self::CatalogEntry => Linkage::Export,
            Self::InternalBody => Linkage::Local,
        }
    }
}

/// One deterministic context-table binding required by an artifact definition.
///
/// The ordinal is a portable value used while constructing that definition's
/// private code context. The Cranelift `FuncId` is resolved later inside one
/// emitter-owned arena and can never escape into this projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactLocalBinding {
    ordinal: u32,
    target: NativeFunctionIdentity,
}

/// Minimum value-only input consumed by an object-module adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactConsumerDefinition {
    identity: NativeFunctionIdentity,
    symbol: String,
    linkage: ArtifactConsumerLinkage,
    calling_convention: ArtifactCallConvention,
    local_bindings: Vec<ArtifactLocalBinding>,
    recipe: ArtifactEmissionRecipe,
}

/// Closed, deterministic object-consumer projection for one module artifact.
///
/// This remains private to the Cranelift adapter. It deliberately exposes no
/// JIT context layout, live address, backend identifier, or runtime ownership
/// as a durable AOT contract.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactConsumerPlan {
    artifact_key: ArtifactPlanKey,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactConsumerDefinition>,
    rejected_entries: BTreeSet<u32>,
}

/// Complete persistent identity used to join equivalent prepared builds.
///
/// This is private build-time vocabulary. It contains no VM identity, store
/// identity, map provenance, executable address, binding, or publication
/// authority.
#[derive(Debug, PartialEq, Eq)]
struct PreparedTextArtifactIdentity {
    canonical_key: Box<[u8]>,
    definitions: Box<[ArtifactConsumerDefinition]>,
    rejected_entries: Box<[u32]>,
}

/// Whether one byte extent is known before object emission and inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedTextArtifactDeclaredBytes {
    Exact(u64),
    UnavailableBeforeObjectInspection,
}

/// Truthful pre-build dimensions for later bounded admission.
///
/// Counts and the canonical identity payload are exact. Cranelift text,
/// material, and sealed-metadata extents do not exist yet and therefore stay
/// typed unavailable rather than receiving a guessed production budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreparedTextArtifactBuildDeclarations {
    artifact_count: u64,
    source_entry_count: u64,
    admitted_source_entry_count: u64,
    definition_count: u64,
    local_binding_count: u64,
    recipe_count: u64,
    recipe_member_count: u64,
    rejected_entry_count: u64,
    canonical_key_bytes: PreparedTextArtifactDeclaredBytes,
    identity_heap_payload_bytes: PreparedTextArtifactDeclaredBytes,
    object_bytes: PreparedTextArtifactDeclaredBytes,
    text_mapped_bytes: PreparedTextArtifactDeclaredBytes,
    material_mapped_bytes: PreparedTextArtifactDeclaredBytes,
    sealed_metadata_bytes: PreparedTextArtifactDeclaredBytes,
    retained_requested_bytes: PreparedTextArtifactDeclaredBytes,
    transient_build_bytes: PreparedTextArtifactDeclaredBytes,
}

/// One canonical object build prepared before any backend state is created.
///
/// The value is deliberately not `Clone`. Object emission consumes it once,
/// so a later singleflight store can retain the identity and hand the same
/// already-planned consumer to its elected builder without replanning.
#[derive(Debug)]
struct PreparedTextArtifactBuild {
    identity: PreparedTextArtifactIdentity,
    declarations: PreparedTextArtifactBuildDeclarations,
    consumer: ArtifactConsumerPlan,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum PreparedTextArtifactBuildError {
    #[cfg(test)]
    #[error("digest-only test plans cannot prepare persistent artifact builds")]
    NonPersistentPlan,
    #[error("prepared artifact identity has an invalid {dimension} declaration")]
    InvalidDeclaration { dimension: &'static str },
    #[error("prepared artifact {dimension} declaration overflows u64")]
    DeclarationOverflow { dimension: &'static str },
    #[error("prepared artifact identity no longer matches its consumer plan")]
    ConsumerClosureMismatch,
    #[error("prepared artifact identity does not match the complete persistent key")]
    PersistentIdentityMismatch,
}

/// A backend-local definition and its resolved context bindings.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct BoundArtifactDefinition {
    func_id: FuncId,
    signature: Signature,
    linkage: ArtifactConsumerLinkage,
    local_bindings: Vec<(u32, NativeFunctionIdentity, FuncId)>,
}

/// Cranelift identifiers owned only for the lifetime of one module emitter.
///
/// The arena declares the whole closed graph before resolving any edge. This
/// is the object-side equivalent of allocating SCC contexts before binding
/// them, without making a transient `FuncId` part of the artifact plan.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct ArtifactModuleBindingArena {
    definitions: BTreeMap<NativeFunctionIdentity, BoundArtifactDefinition>,
    identities_by_func_id: BTreeMap<FuncId, NativeFunctionIdentity>,
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactConsumerError {
    #[error(
        "artifact definition map key {key:?} does not match stored definition identity {definition:?}"
    )]
    DefinitionIdentityMismatch {
        key: NativeFunctionIdentity,
        definition: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} has a non-canonical symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has too many local bindings")]
    TooManyLocalBindings { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} repeats local binding {target:?}")]
    DuplicateLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("artifact definition {definition:?} references missing local binding {target:?}")]
    UnresolvedLocalBinding {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("Cranelift reused function id {func_id:?} for {first:?} and {second:?}")]
    DuplicateFunctionId {
        func_id: FuncId,
        first: NativeFunctionIdentity,
        second: NativeFunctionIdentity,
    },
    #[error("artifact binding arena does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("completed CLIF for {definition:?} does not have a module-local function identity")]
    UnsupportedDefinitionName { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} has function identity u{namespace}:{index}, expected u0:{expected}"
    )]
    DefinitionNameMismatch {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
        expected: u32,
    },
    #[error("completed CLIF for {definition:?} has the wrong native entry signature")]
    DefinitionSignatureMismatch { definition: NativeFunctionIdentity },
    #[error(
        "completed CLIF for {definition:?} imports unsupported user namespace {namespace} index {index}"
    )]
    UnsupportedUserNamespace {
        definition: NativeFunctionIdentity,
        namespace: u32,
        index: u32,
    },
    #[error("completed CLIF for {definition:?} has invalid user-name reference {name_reference}")]
    InvalidUserNameReference {
        definition: NativeFunctionIdentity,
        name_reference: u32,
    },
    #[error(
        "completed CLIF for {definition:?} imports unknown module function id {function_index}"
    )]
    UnknownFunctionImport {
        definition: NativeFunctionIdentity,
        function_index: u32,
    },
    #[error("completed CLIF for {definition:?} imports unbound local function {target:?}")]
    UnboundLocalImport {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports {target:?} with the wrong signature")]
    LocalImportSignatureMismatch {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "completed CLIF for {definition:?} imports {import} with an invalid signature reference"
    )]
    InvalidImportSignature {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error(
        "completed CLIF for {definition:?} has invalid local relocation metadata for {target:?}"
    )]
    InvalidLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("completed CLIF for {definition:?} imports non-allowlisted libcall {libcall}")]
    UnsupportedLibCall {
        definition: NativeFunctionIdentity,
        libcall: LibCall,
    },
    #[error("completed CLIF for {definition:?} imports unsupported symbol {import}")]
    UnsupportedSymbolImport {
        definition: NativeFunctionIdentity,
        import: String,
    },
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlan {
    fn new(
        module: &DreamModule,
        key: &PersistentArtifactKey,
        bif_table: &BifTable,
    ) -> Result<Self, ArtifactPlanError> {
        match module.metadata.source_identity {
            dreamvm_ir::BeamSourceIdentity::Synthetic => {
                return Err(ArtifactPlanError::SyntheticSource);
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(module_source)
                if module_source != key.beam() =>
            {
                return Err(ArtifactPlanError::SourceMismatch {
                    module: module_source.into_bytes(),
                    key: key.beam().into_bytes(),
                });
            }
            dreamvm_ir::BeamSourceIdentity::RawBeam(_) => {}
        }
        let roots = module.functions.iter().map(|function| function.entry.0);
        Ok(Self::build(
            module,
            ArtifactPlanKey::Persistent(Box::new(key.clone())),
            bif_table,
            roots,
        ))
    }

    #[cfg(test)]
    fn from_roots(
        module: &DreamModule,
        artifact: ArtifactKeyDigest,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        Self::build(
            module,
            ArtifactPlanKey::TestDigest(artifact),
            bif_table,
            roots,
        )
    }

    fn build(
        module: &DreamModule,
        artifact_key: ArtifactPlanKey,
        bif_table: &BifTable,
        roots: impl IntoIterator<Item = u32>,
    ) -> Self {
        let artifact = artifact_key.digest();
        let mut planner = ArtifactModulePlanner {
            module,
            artifact,
            bif_table,
            definitions: BTreeMap::new(),
            rejected_entries: BTreeSet::new(),
            rejection_provenance: BTreeMap::new(),
            visiting_entries: BTreeSet::new(),
            catalog_identities: BTreeMap::new(),
        };
        let canonical_roots: BTreeSet<u32> = roots.into_iter().collect();
        for &root in &canonical_roots {
            planner.plan_entry(root);
        }
        planner.validate_contexts();
        assert_eq!(
            planner.rejected_entries,
            planner
                .rejection_provenance
                .keys()
                .copied()
                .collect::<BTreeSet<_>>(),
            "every rejected artifact entry must retain typed provenance"
        );
        for root in canonical_roots {
            let admitted = planner.catalog_identities.contains_key(&root);
            let rejected = planner.rejected_entries.contains(&root);
            assert_ne!(
                admitted, rejected,
                "every artifact source root must be admitted or rejected exactly once"
            );
        }
        Self {
            artifact_key,
            definitions: planner.definitions,
            rejected_entries: planner.rejected_entries,
            rejection_provenance: planner.rejection_provenance,
            catalog_identities: planner.catalog_identities,
        }
    }
}

impl ArtifactEmissionRecipe {
    fn calling_convention(&self) -> ArtifactCallConvention {
        match self {
            Self::RecursionBody {
                calling_convention, ..
            } => *calling_convention,
            Self::Ordinary { .. }
            | Self::ListFilterRemNeZero { .. }
            | Self::TailEntryWrapper { .. }
            | Self::FusedCall { .. }
            | Self::FusedSharedBody { .. }
            | Self::FusedEntryWrapper { .. }
            | Self::FusedTail { .. } => ArtifactCallConvention::Standard,
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactConsumerPlan {
    fn from_plan(plan: &ArtifactModulePlan) -> Result<Self, ArtifactConsumerError> {
        let artifact = plan.artifact_key.digest();
        let mut definitions = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            if definition.identity != identity {
                return Err(ArtifactConsumerError::DefinitionIdentityMismatch {
                    key: identity,
                    definition: definition.identity,
                });
            }
            let canonical_symbol = ArtifactFunctionSymbol::new(artifact, identity).linker_name();
            if definition.symbol != canonical_symbol {
                return Err(ArtifactConsumerError::NonCanonicalSymbol {
                    definition: identity,
                });
            }

            let mut seen_targets = BTreeSet::new();
            let mut local_bindings = Vec::with_capacity(definition.local_contexts.len());
            for (index, &target) in definition.local_contexts.iter().enumerate() {
                if !plan.definitions.contains_key(&target) {
                    return Err(ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                if !seen_targets.insert(target) {
                    return Err(ArtifactConsumerError::DuplicateLocalBinding {
                        definition: identity,
                        target,
                    });
                }
                let ordinal = u32::try_from(index).map_err(|_| {
                    ArtifactConsumerError::TooManyLocalBindings {
                        definition: identity,
                    }
                })?;
                local_bindings.push(ArtifactLocalBinding { ordinal, target });
            }

            definitions.insert(
                identity,
                ArtifactConsumerDefinition {
                    identity,
                    symbol: canonical_symbol,
                    linkage: if definition.catalog_entry {
                        ArtifactConsumerLinkage::CatalogEntry
                    } else {
                        ArtifactConsumerLinkage::InternalBody
                    },
                    calling_convention: definition.recipe.calling_convention(),
                    local_bindings,
                    recipe: definition.recipe.clone(),
                },
            );
        }

        Ok(Self {
            artifact_key: plan.artifact_key.clone(),
            definitions,
            rejected_entries: plan.rejected_entries.clone(),
        })
    }
}

impl PreparedTextArtifactIdentity {
    fn from_consumer(consumer: &ArtifactConsumerPlan, canonical_key: Vec<u8>) -> Self {
        Self {
            canonical_key: canonical_key.into_boxed_slice(),
            definitions: consumer
                .definitions
                .values()
                .cloned()
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            rejected_entries: consumer
                .rejected_entries
                .iter()
                .copied()
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }
    }

    fn matches_consumer(&self, consumer: &ArtifactConsumerPlan, canonical_key: &[u8]) -> bool {
        self.canonical_key.as_ref() == canonical_key
            && self.definitions.iter().eq(consumer.definitions.values())
            && self.rejected_entries.len() == consumer.rejected_entries.len()
            && self
                .rejected_entries
                .iter()
                .copied()
                .eq(consumer.rejected_entries.iter().copied())
    }
}

impl PreparedTextArtifactBuildDeclarations {
    fn try_from_identity(
        identity: &PreparedTextArtifactIdentity,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        if identity.canonical_key.is_empty() {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "canonical key bytes",
            });
        }
        if identity.definitions.is_empty() {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "definition count",
            });
        }
        if identity
            .definitions
            .windows(2)
            .any(|pair| pair[0].identity >= pair[1].identity)
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "definition order",
            });
        }
        if identity
            .rejected_entries
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "rejected entry order",
            });
        }

        let canonical_key_bytes =
            prepared_usize_as_u64(identity.canonical_key.len(), "canonical key bytes")?;
        let definition_count =
            prepared_usize_as_u64(identity.definitions.len(), "definition count")?;
        let catalog_entry_count = prepared_usize_as_u64(
            identity
                .definitions
                .iter()
                .filter(|definition| definition.linkage == ArtifactConsumerLinkage::CatalogEntry)
                .count(),
            "catalog entry count",
        )?;
        let rejected_entry_count =
            prepared_usize_as_u64(identity.rejected_entries.len(), "rejected entry count")?;
        let source_entry_count = catalog_entry_count
            .checked_add(rejected_entry_count)
            .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                dimension: "source entry count",
            })?;
        let definition_array_bytes = prepared_declared_product(
            definition_count,
            std::mem::size_of::<ArtifactConsumerDefinition>() as u64,
            "definition array bytes",
        )?;
        let rejected_entry_bytes = prepared_declared_product(
            rejected_entry_count,
            std::mem::size_of::<u32>() as u64,
            "rejected entry bytes",
        )?;

        let mut local_binding_count = 0_u64;
        let mut recipe_member_count = 0_u64;
        let mut nested_identity_bytes = 0_u64;
        for definition in &identity.definitions {
            if definition.symbol.is_empty() {
                return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                    dimension: "definition symbol bytes",
                });
            }
            for (index, binding) in definition.local_bindings.iter().enumerate() {
                let expected = u32::try_from(index).map_err(|_| {
                    PreparedTextArtifactBuildError::DeclarationOverflow {
                        dimension: "local binding ordinal",
                    }
                })?;
                if binding.ordinal != expected {
                    return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                        dimension: "local binding ordinal",
                    });
                }
            }
            local_binding_count = local_binding_count
                .checked_add(prepared_usize_as_u64(
                    definition.local_bindings.len(),
                    "local binding count",
                )?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "local binding count",
                })?;
            recipe_member_count = recipe_member_count
                .checked_add(prepared_recipe_member_count(&definition.recipe)?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "recipe member count",
                })?;
            nested_identity_bytes = nested_identity_bytes
                .checked_add(prepared_definition_heap_payload_bytes(definition)?)
                .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow {
                    dimension: "nested identity payload bytes",
                })?;
        }

        let identity_heap_payload_bytes = prepared_declared_sum(
            [
                canonical_key_bytes,
                definition_array_bytes,
                rejected_entry_bytes,
                nested_identity_bytes,
            ],
            "identity heap payload bytes",
        )?;

        Ok(Self {
            artifact_count: 1,
            source_entry_count,
            admitted_source_entry_count: catalog_entry_count,
            definition_count,
            local_binding_count,
            recipe_count: definition_count,
            recipe_member_count,
            rejected_entry_count,
            canonical_key_bytes: PreparedTextArtifactDeclaredBytes::Exact(canonical_key_bytes),
            identity_heap_payload_bytes: PreparedTextArtifactDeclaredBytes::Exact(
                identity_heap_payload_bytes,
            ),
            object_bytes: PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            text_mapped_bytes: PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            material_mapped_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            sealed_metadata_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            retained_requested_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
            transient_build_bytes:
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection,
        })
    }

    fn budget_observation(self) -> TextArtifactBudgetDeclarations {
        let declared = |bytes| match bytes {
            PreparedTextArtifactDeclaredBytes::Exact(bytes) => {
                TextArtifactBudgetDeclaredBytes::Exact(bytes)
            }
            PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection => {
                TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection
            }
        };
        TextArtifactBudgetDeclarations {
            artifact_count: self.artifact_count,
            source_entry_count: self.source_entry_count,
            admitted_source_entry_count: self.admitted_source_entry_count,
            definition_count: self.definition_count,
            rejected_entry_count: self.rejected_entry_count,
            local_binding_count: self.local_binding_count,
            recipe_count: self.recipe_count,
            recipe_member_count: self.recipe_member_count,
            canonical_key_bytes: declared(self.canonical_key_bytes),
            identity_heap_payload_bytes: declared(self.identity_heap_payload_bytes),
            object_bytes: declared(self.object_bytes),
            text_mapped_bytes: declared(self.text_mapped_bytes),
            material_mapped_bytes: declared(self.material_mapped_bytes),
            sealed_metadata_bytes: declared(self.sealed_metadata_bytes),
            retained_requested_bytes: declared(self.retained_requested_bytes),
            transient_build_bytes: declared(self.transient_build_bytes),
        }
    }
}

fn prepared_recipe_members(recipe: &ArtifactEmissionRecipe) -> Option<&Vec<u32>> {
    match recipe {
        ArtifactEmissionRecipe::RecursionBody { members, .. }
        | ArtifactEmissionRecipe::FusedCall { members, .. }
        | ArtifactEmissionRecipe::FusedSharedBody { members }
        | ArtifactEmissionRecipe::FusedTail { members, .. } => Some(members),
        ArtifactEmissionRecipe::Ordinary { .. }
        | ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
        | ArtifactEmissionRecipe::TailEntryWrapper { .. }
        | ArtifactEmissionRecipe::FusedEntryWrapper { .. } => None,
    }
}

fn prepared_recipe_member_count(
    recipe: &ArtifactEmissionRecipe,
) -> Result<u64, PreparedTextArtifactBuildError> {
    prepared_usize_as_u64(
        prepared_recipe_members(recipe).map_or(0, Vec::len),
        "recipe member count",
    )
}

fn prepared_definition_heap_payload_bytes(
    definition: &ArtifactConsumerDefinition,
) -> Result<u64, PreparedTextArtifactBuildError> {
    let symbol_bytes = prepared_usize_as_u64(
        definition.symbol.capacity(),
        "definition symbol allocation bytes",
    )?;
    let local_binding_capacity = prepared_usize_as_u64(
        definition.local_bindings.capacity(),
        "definition local binding allocation count",
    )?;
    let local_binding_bytes = prepared_declared_product(
        local_binding_capacity,
        std::mem::size_of::<ArtifactLocalBinding>() as u64,
        "definition local binding allocation bytes",
    )?;
    let recipe_members = prepared_recipe_members(&definition.recipe).map_or(0, Vec::capacity);
    let recipe_member_capacity =
        prepared_usize_as_u64(recipe_members, "recipe member allocation count")?;
    let recipe_member_bytes = prepared_declared_product(
        recipe_member_capacity,
        std::mem::size_of::<u32>() as u64,
        "recipe member allocation bytes",
    )?;
    prepared_declared_sum(
        [symbol_bytes, local_binding_bytes, recipe_member_bytes],
        "definition identity payload bytes",
    )
}

impl PreparedTextArtifactBuild {
    fn try_new(consumer: ArtifactConsumerPlan) -> Result<Self, PreparedTextArtifactBuildError> {
        let canonical_key = match &consumer.artifact_key {
            ArtifactPlanKey::Persistent(key) => key.canonical_bytes(),
            #[cfg(test)]
            ArtifactPlanKey::TestDigest(_) => {
                return Err(PreparedTextArtifactBuildError::NonPersistentPlan);
            }
        };
        Self::try_new_with_canonical_key(consumer, canonical_key)
    }

    #[cfg(test)]
    fn try_new_for_key(
        consumer: ArtifactConsumerPlan,
        key: &PersistentArtifactKey,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        Self::try_new_with_canonical_key(consumer, key.canonical_bytes())
    }

    fn try_new_with_canonical_key(
        consumer: ArtifactConsumerPlan,
        canonical_key: Vec<u8>,
    ) -> Result<Self, PreparedTextArtifactBuildError> {
        let identity = PreparedTextArtifactIdentity::from_consumer(&consumer, canonical_key);
        let declarations = PreparedTextArtifactBuildDeclarations::try_from_identity(&identity)?;
        Ok(Self {
            identity,
            declarations,
            consumer,
        })
    }

    fn into_persistent_consumer(
        self,
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        let canonical_key = match &self.consumer.artifact_key {
            ArtifactPlanKey::Persistent(key) => key.canonical_bytes(),
            #[cfg(test)]
            ArtifactPlanKey::TestDigest(_) => {
                return Err(PreparedTextArtifactBuildError::NonPersistentPlan);
            }
        };
        self.into_consumer_for_canonical_key(&canonical_key)
    }

    fn into_consumer_for_key(
        self,
        key: &PersistentArtifactKey,
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        let canonical_key = key.canonical_bytes();
        self.into_consumer_for_canonical_key(&canonical_key)
    }

    fn into_consumer_for_canonical_key(
        self,
        canonical_key: &[u8],
    ) -> Result<ArtifactConsumerPlan, PreparedTextArtifactBuildError> {
        if self.identity.canonical_key.as_ref() != canonical_key {
            return Err(PreparedTextArtifactBuildError::PersistentIdentityMismatch);
        }
        if !self
            .identity
            .matches_consumer(&self.consumer, canonical_key)
        {
            return Err(PreparedTextArtifactBuildError::ConsumerClosureMismatch);
        }
        if PreparedTextArtifactBuildDeclarations::try_from_identity(&self.identity)?
            != self.declarations
        {
            return Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "prepared build dimensions",
            });
        }
        Ok(self.consumer)
    }
}

fn prepared_usize_as_u64(
    value: usize,
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    u64::try_from(value)
        .map_err(|_| PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
}

fn prepared_declared_product(
    count: u64,
    width: u64,
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    count
        .checked_mul(width)
        .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
}

fn prepared_declared_sum<const N: usize>(
    values: [u64; N],
    dimension: &'static str,
) -> Result<u64, PreparedTextArtifactBuildError> {
    values.into_iter().try_fold(0_u64, |total, value| {
        total
            .checked_add(value)
            .ok_or(PreparedTextArtifactBuildError::DeclarationOverflow { dimension })
    })
}

#[cfg_attr(not(test), allow(dead_code))]
impl ArtifactModuleBindingArena {
    /// Declare the complete graph, then resolve every context-table edge.
    ///
    /// A declaration error can leave `module_backend` partially populated, so
    /// callers must discard that backend instead of trying to emit a subset.
    fn declare(
        module_backend: &mut impl Module,
        plan: &ArtifactConsumerPlan,
    ) -> Result<Self, ArtifactConsumerError> {
        let mut definitions = BTreeMap::new();
        let mut identities_by_func_id = BTreeMap::new();

        for (&identity, definition) in &plan.definitions {
            let call_conv = match definition.calling_convention {
                ArtifactCallConvention::Standard => None,
                ArtifactCallConvention::Tail => Some(CallConv::Tail),
            };
            let linkage = definition.linkage.cranelift();
            let func_id =
                declare_native_function(module_backend, &definition.symbol, linkage, call_conv)?;
            if let Some(first) = identities_by_func_id.insert(func_id, identity) {
                return Err(ArtifactConsumerError::DuplicateFunctionId {
                    func_id,
                    first,
                    second: identity,
                });
            }
            definitions.insert(
                identity,
                BoundArtifactDefinition {
                    func_id,
                    signature: main_sig(module_backend, call_conv),
                    linkage: definition.linkage,
                    local_bindings: Vec::with_capacity(definition.local_bindings.len()),
                },
            );
        }

        for (&identity, definition) in &plan.definitions {
            let mut resolved = Vec::with_capacity(definition.local_bindings.len());
            for binding in &definition.local_bindings {
                let target = definitions.get(&binding.target).ok_or(
                    ArtifactConsumerError::UnresolvedLocalBinding {
                        definition: identity,
                        target: binding.target,
                    },
                )?;
                resolved.push((binding.ordinal, binding.target, target.func_id));
            }
            definitions
                .get_mut(&identity)
                .expect("all definitions were declared above")
                .local_bindings = resolved;
        }

        Ok(Self {
            definitions,
            identities_by_func_id,
        })
    }

    /// Reject every completed-CLIF import outside the closed local graph.
    ///
    /// Runtime helpers are table-loaded `call_indirect` operations and
    /// therefore do not appear here. The initial object consumer has an empty
    /// libcall allowlist: any backend libcall or other symbol class fails
    /// closed until it is deliberately reviewed and represented in a manifest.
    fn validate_completed_clif(
        &self,
        definition: NativeFunctionIdentity,
        function: &Function,
    ) -> Result<(), ArtifactConsumerError> {
        let bound = self
            .definitions
            .get(&definition)
            .ok_or(ArtifactConsumerError::UnknownDefinition { definition })?;

        let Some(name) = function.name.get_user() else {
            return Err(ArtifactConsumerError::UnsupportedDefinitionName { definition });
        };
        if name.namespace != 0 || name.index != bound.func_id.as_u32() {
            return Err(ArtifactConsumerError::DefinitionNameMismatch {
                definition,
                namespace: name.namespace,
                index: name.index,
                expected: bound.func_id.as_u32(),
            });
        }
        if function.signature != bound.signature {
            return Err(ArtifactConsumerError::DefinitionSignatureMismatch { definition });
        }

        for external in function.dfg.ext_funcs.values() {
            match &external.name {
                ExternalName::User(name_ref) => {
                    let name = function.params.user_named_funcs().get(*name_ref).ok_or(
                        ArtifactConsumerError::InvalidUserNameReference {
                            definition,
                            name_reference: name_ref.as_u32(),
                        },
                    )?;
                    if name.namespace != 0 {
                        return Err(ArtifactConsumerError::UnsupportedUserNamespace {
                            definition,
                            namespace: name.namespace,
                            index: name.index,
                        });
                    }
                    let func_id = FuncId::from_u32(name.index);
                    let target = self.identities_by_func_id.get(&func_id).copied().ok_or(
                        ArtifactConsumerError::UnknownFunctionImport {
                            definition,
                            function_index: name.index,
                        },
                    )?;
                    if !bound
                        .local_bindings
                        .iter()
                        .any(|(_, candidate, _)| *candidate == target)
                    {
                        return Err(ArtifactConsumerError::UnboundLocalImport {
                            definition,
                            target,
                        });
                    }
                    let target_definition = &self.definitions[&target];
                    let import_signature = function
                        .dfg
                        .signatures
                        .get(external.signature)
                        .ok_or_else(|| ArtifactConsumerError::InvalidImportSignature {
                            definition,
                            import: format!("u{}:{}", name.namespace, name.index),
                        })?;
                    if import_signature != &target_definition.signature {
                        return Err(ArtifactConsumerError::LocalImportSignatureMismatch {
                            definition,
                            target,
                        });
                    }
                    if external.patchable
                        || external.colocated != target_definition.linkage.cranelift().is_final()
                    {
                        return Err(ArtifactConsumerError::InvalidLocalRelocation {
                            definition,
                            target,
                        });
                    }
                }
                ExternalName::LibCall(libcall) => {
                    return Err(ArtifactConsumerError::UnsupportedLibCall {
                        definition,
                        libcall: *libcall,
                    });
                }
                ExternalName::TestCase(_) | ExternalName::KnownSymbol(_) => {
                    return Err(ArtifactConsumerError::UnsupportedSymbolImport {
                        definition,
                        import: external.name.display(Some(&function.params)).to_string(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// One deterministic, self-describing artifact for an exact BEAM module.
///
/// Object bytes and manifest are produced together from the same closed plan,
/// lowering inventory, and final ELF inspection. Neither half is accepted as
/// an independent proof of the other.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct StaticModuleArtifact {
    object: Vec<u8>,
    manifest: ArtifactManifest,
}

/// Typed build-time reason one BEAM entry remains bytecode-only.
///
/// This is diagnostic projection data, not persistent manifest vocabulary.
/// The runtime manifest continues to retain only rejected entry labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticEntryRejection {
    phase: NativeRejectionPhase,
    reason: NativeRejectionReason,
    detail: String,
    source: Option<NativeSourceLocation>,
    dependency_entry_label: Option<u32>,
}

impl StaticEntryRejection {
    /// Compiler phase that rejected the source entry.
    pub const fn phase(&self) -> NativeRejectionPhase {
        self.phase
    }

    /// Stable rejection family.
    pub const fn reason(&self) -> NativeRejectionReason {
        self.reason
    }

    /// Exact compiler-owned explanation of the rejected shape.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Nearest BEAM instruction known at the rejection boundary.
    pub const fn source(&self) -> Option<NativeSourceLocation> {
        self.source
    }

    /// Rejected local entry whose availability this entry depended on.
    pub const fn dependency_entry_label(&self) -> Option<u32> {
        self.dependency_entry_label
    }
}

/// Offline AOT outcome for one source-level BEAM entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticSourceEntryAdmission {
    /// The entry maps to this callable generated definition.
    Admitted(NativeFunctionIdentity),
    /// The entry remains bytecode-only for the recorded reason.
    Rejected(StaticEntryRejection),
}

/// One source-level function accounted for by an offline AOT projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticSourceEntryProjection {
    entry_label: u32,
    function: String,
    arity: u32,
    admission: StaticSourceEntryAdmission,
}

impl StaticSourceEntryProjection {
    /// BEAM entry label within the exact module generation.
    pub const fn entry_label(&self) -> u32 {
        self.entry_label
    }

    /// Function atom spelling retained for maintainer navigation.
    pub fn function(&self) -> &str {
        &self.function
    }

    /// Source function arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Exact admitted or rejected outcome.
    pub const fn admission(&self) -> &StaticSourceEntryAdmission {
        &self.admission
    }
}

/// One generated definition in an offline AOT projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticDefinitionProjection {
    identity: NativeFunctionIdentity,
    catalog_ordinal: Option<u32>,
    code_size: u64,
    local_contexts: Vec<NativeFunctionIdentity>,
    materials: Vec<ArtifactMaterial>,
}

impl StaticDefinitionProjection {
    /// Stable entry-label and role identity.
    pub const fn identity(&self) -> NativeFunctionIdentity {
        self.identity
    }

    /// Callable catalog ordinal, absent for an internal body.
    pub const fn catalog_ordinal(&self) -> Option<u32> {
        self.catalog_ordinal
    }

    /// Exact final object symbol size.
    pub const fn code_size(&self) -> u64 {
        self.code_size
    }

    /// Ordered generated-code context targets.
    pub fn local_contexts(&self) -> &[NativeFunctionIdentity] {
        &self.local_contexts
    }

    /// Ordered typed serialized material identities.
    pub fn materials(&self) -> &[ArtifactMaterial] {
        &self.materials
    }
}

/// Value-only diagnostic projection of current AOT coverage for one module.
///
/// Construction may transiently emit an object so final inspected sizes and
/// relocations are authoritative. No object bytes, registration descriptor,
/// executable pointer, runtime binding, or loader publication escapes in this
/// value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticModuleAotProjection {
    module: String,
    raw_beam: dreamvm_loader::RawBeamSha256,
    artifact: ArtifactKeyDigest,
    object_identity: Option<ArtifactObjectIdentity>,
    source_entries: Vec<StaticSourceEntryProjection>,
    definitions: Vec<StaticDefinitionProjection>,
    relocations: Vec<ArtifactRelocation>,
}

impl StaticModuleAotProjection {
    /// Module atom spelling retained for maintainer navigation.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Exact raw BEAM generation covered by the projection.
    pub const fn raw_beam(&self) -> dreamvm_loader::RawBeamSha256 {
        self.raw_beam
    }

    /// Complete persistent artifact-key digest used for the projection.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Exact transient object identity, absent when no entry was admitted.
    pub const fn object_identity(&self) -> Option<ArtifactObjectIdentity> {
        self.object_identity
    }

    /// Every source-level function in canonical entry-label order.
    pub fn source_entries(&self) -> &[StaticSourceEntryProjection] {
        &self.source_entries
    }

    /// Every emitted definition in stable native-identity order.
    pub fn definitions(&self) -> &[StaticDefinitionProjection] {
        &self.definitions
    }

    /// Every inspected artifact-local relocation in canonical order.
    pub fn relocations(&self) -> &[ArtifactRelocation] {
        &self.relocations
    }
}

impl StaticModuleArtifact {
    /// Exact relocatable object bytes validated by [`Self::manifest`].
    pub fn object(&self) -> &[u8] {
        &self.object
    }

    /// Complete manifest derived from the same plan and final ELF inspection.
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }

    /// Consume the product without separating either half during emission.
    pub fn into_parts(self) -> (Vec<u8>, ArtifactManifest) {
        (self.object, self.manifest)
    }
}

/// Opaque failure from exact static module emission.
///
/// The display text preserves the precise planning, consumer, lowering,
/// object, or manifest rejection. Internal plan and backend types remain
/// private so generated-project assembly depends only on this narrow
/// production boundary.
#[derive(Debug)]
pub struct StaticArtifactEmissionError {
    inner: StaticArtifactEmissionErrorInner,
}

#[derive(Debug, thiserror::Error)]
enum StaticArtifactEmissionErrorInner {
    #[error("artifact planning failed: {0}")]
    Plan(#[from] ArtifactPlanError),
    #[error("artifact consumer projection failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact build preparation failed: {0}")]
    Preparation(#[from] PreparedTextArtifactBuildError),
    #[error("artifact object emission failed: {0}")]
    Object(#[from] ArtifactObjectError),
}

impl std::fmt::Display for StaticArtifactEmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(formatter)
    }
}

impl std::error::Error for StaticArtifactEmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.inner)
    }
}

impl From<StaticArtifactEmissionErrorInner> for StaticArtifactEmissionError {
    fn from(inner: StaticArtifactEmissionErrorInner) -> Self {
        Self { inner }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectedArtifactDefinition {
    code_size: u64,
    materials: Vec<ArtifactMaterial>,
    section: String,
    section_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectedArtifactObject {
    definitions: BTreeMap<NativeFunctionIdentity, InspectedArtifactDefinition>,
    relocations: Vec<ArtifactRelocation>,
}

#[derive(Debug, Clone, Copy)]
enum ArtifactObjectOutputMode {
    Production,
    BudgetDiagnostic { max_bytes: Option<usize> },
}

struct ArtifactModuleEmission {
    artifact: StaticModuleArtifact,
    object_reservation: Option<TextArtifactObjectReservationObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundedObjectBufferTerminal {
    AwaitingReservation,
    Accepted,
    RejectedByLimit,
    AllocationFailed,
    ProtocolViolation,
}

/// Diagnostic-only object buffer which observes the dependency's exact size
/// callback before attempting output allocation.
struct BoundedObjectBuffer {
    max_bytes: Option<usize>,
    bytes: Vec<u8>,
    exact_size: Option<usize>,
    allocation_attempted_before_exact_size: bool,
    allocation_attempted_after_exact_size: bool,
    terminal: BoundedObjectBufferTerminal,
}

impl BoundedObjectBuffer {
    fn new(max_bytes: Option<usize>) -> Self {
        Self {
            max_bytes,
            bytes: Vec::new(),
            exact_size: None,
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: false,
            terminal: BoundedObjectBufferTerminal::AwaitingReservation,
        }
    }

    fn record_protocol_violation(&mut self) {
        if matches!(
            self.terminal,
            BoundedObjectBufferTerminal::AwaitingReservation
                | BoundedObjectBufferTerminal::Accepted
        ) {
            self.terminal = BoundedObjectBufferTerminal::ProtocolViolation;
        }
    }

    fn record_pre_reservation_operation(&mut self) {
        self.allocation_attempted_before_exact_size = true;
        self.record_protocol_violation();
    }

    fn observation(&self) -> TextArtifactObjectReservationObservation {
        let exact_serialized_bytes = self.exact_size.map(|exact_size| {
            u64::try_from(exact_size).expect("usize fits u64 on supported Rust targets")
        });
        let diagnostic_limit_bytes = self
            .max_bytes
            .map(|limit| u64::try_from(limit).expect("usize fits u64 on supported Rust targets"));
        let terminal = match self.terminal {
            BoundedObjectBufferTerminal::Accepted => {
                TextArtifactObjectReservationTerminal::Accepted
            }
            BoundedObjectBufferTerminal::RejectedByLimit => {
                TextArtifactObjectReservationTerminal::RejectedByLimit
            }
            BoundedObjectBufferTerminal::AllocationFailed => {
                TextArtifactObjectReservationTerminal::AllocationFailed
            }
            BoundedObjectBufferTerminal::ProtocolViolation
            | BoundedObjectBufferTerminal::AwaitingReservation => {
                TextArtifactObjectReservationTerminal::ProtocolViolation
            }
        };
        TextArtifactObjectReservationObservation {
            exact_serialized_bytes,
            diagnostic_limit_bytes,
            allocation_attempted_before_exact_size: self.allocation_attempted_before_exact_size,
            allocation_attempted_after_exact_size: self.allocation_attempted_after_exact_size,
            terminal,
        }
    }

    fn finish(
        mut self,
        emission: Result<(), object::write::Error>,
    ) -> Result<(Vec<u8>, TextArtifactObjectReservationObservation), ArtifactObjectError> {
        if self.terminal == BoundedObjectBufferTerminal::AwaitingReservation
            || (self.terminal == BoundedObjectBufferTerminal::Accepted && self.exact_size.is_none())
        {
            self.record_protocol_violation();
        }
        let observation = self.observation();
        match observation.terminal {
            TextArtifactObjectReservationTerminal::RejectedByLimit => {
                return Err(ArtifactObjectError::DiagnosticObjectLimit { observation });
            }
            TextArtifactObjectReservationTerminal::AllocationFailed => {
                return Err(ArtifactObjectError::DiagnosticObjectAllocation { observation });
            }
            TextArtifactObjectReservationTerminal::ProtocolViolation => {
                return Err(ArtifactObjectError::DiagnosticObjectProtocol {
                    detail: "object writer violated its exact reservation",
                    observation,
                });
            }
            TextArtifactObjectReservationTerminal::Accepted => {}
        }
        emission?;
        if self.bytes.len()
            != self
                .exact_size
                .expect("accepted reservation has exact size")
        {
            self.record_protocol_violation();
            return Err(ArtifactObjectError::DiagnosticObjectProtocol {
                detail: "object writer emitted a byte count different from its reservation",
                observation: self.observation(),
            });
        }
        Ok((self.bytes, observation))
    }
}

impl object::write::WritableBuffer for BoundedObjectBuffer {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn reserve(&mut self, size: usize) -> Result<(), ()> {
        if self.terminal != BoundedObjectBufferTerminal::AwaitingReservation
            || self.exact_size.is_some()
        {
            self.record_protocol_violation();
            return Err(());
        }
        self.exact_size = Some(size);
        if self.max_bytes.is_some_and(|limit| size > limit) {
            self.terminal = BoundedObjectBufferTerminal::RejectedByLimit;
            return Err(());
        }
        self.allocation_attempted_after_exact_size = true;
        if self.bytes.try_reserve_exact(size).is_err() {
            self.terminal = BoundedObjectBufferTerminal::AllocationFailed;
            return Err(());
        }
        self.terminal = BoundedObjectBufferTerminal::Accepted;
        Ok(())
    }

    fn resize(&mut self, new_len: usize) {
        let Some(exact_size) = self.exact_size else {
            self.record_pre_reservation_operation();
            return;
        };
        if self.terminal != BoundedObjectBufferTerminal::Accepted {
            self.record_protocol_violation();
            return;
        }
        if new_len < self.bytes.len() || new_len > exact_size {
            self.record_protocol_violation();
            return;
        }
        self.bytes.resize(new_len, 0);
    }

    fn write_bytes(&mut self, value: &[u8]) {
        let Some(exact_size) = self.exact_size else {
            self.record_pre_reservation_operation();
            return;
        };
        if self.terminal != BoundedObjectBufferTerminal::Accepted {
            self.record_protocol_violation();
            return;
        }
        let Some(new_len) = self.bytes.len().checked_add(value.len()) else {
            self.record_protocol_violation();
            return;
        };
        if new_len > exact_size {
            self.record_protocol_violation();
            return;
        }
        self.bytes.extend_from_slice(value);
    }
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
enum ArtifactObjectError {
    #[error("synthetic digest-only plans cannot emit persistent objects")]
    NonPersistentPlan,
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch,
    #[error("artifact consumer digest does not match the complete persistent key")]
    ArtifactIdentityMismatch,
    #[error("artifact build preparation failed: {0}")]
    Preparation(#[from] PreparedTextArtifactBuildError),
    #[error("artifact key differs from the current provider at {kind:?}")]
    DimensionMismatch { kind: ArtifactDimensionKind },
    #[error(transparent)]
    InvalidBifInventory(#[from] crate::static_catalog::StaticBifInventoryError),
    #[error("artifact compiler identity is not the accepted Cranelift {expected} baseline")]
    UnsupportedCompiler { expected: &'static str },
    #[error("artifact code-generation policy is not the initial static-object policy")]
    UnsupportedCodegenPolicy,
    #[error(transparent)]
    UnsupportedTarget(#[from] UnsupportedTarget),
    #[error("artifact consumer does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} does not have a canonical linker symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has an incompatible recipe: {reason}")]
    IncompatibleRecipe {
        definition: NativeFunctionIdentity,
        reason: &'static str,
    },
    #[error("artifact recipe for {definition:?} names missing entry label {entry_label}")]
    MissingRecipeEntry {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact definition {definition:?} repeats local entry binding {entry_label}")]
    DuplicateLocalEntryBinding {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact object backend configuration failed: {0}")]
    BackendConfiguration(String),
    #[error("artifact target lookup failed: {0}")]
    TargetLookup(#[from] cranelift_codegen::isa::LookupError),
    #[error("artifact ISA construction failed: {0}")]
    Isa(#[from] cranelift_codegen::CodegenError),
    #[error("artifact consumer binding failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact lowering failed: {0}")]
    Lowering(#[from] JitError),
    #[error(
        "artifact definition {definition:?} material ordinal {ordinal} cannot be serialized: {source}"
    )]
    MaterialSerialization {
        definition: NativeFunctionIdentity,
        ordinal: usize,
        #[source]
        source: ArtifactMaterialEncodingError,
    },
    #[error("artifact definition {definition:?} has too many runtime materials")]
    TooManyMaterials { definition: NativeFunctionIdentity },
    #[error("artifact object module failed: {0}")]
    Module(#[from] cranelift_module::ModuleError),
    #[error("artifact object write failed: {0}")]
    Write(#[from] object::write::Error),
    #[error("artifact object output exceeded its diagnostic limit: {observation:?}")]
    DiagnosticObjectLimit {
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact output allocation failed after exact reservation: {observation:?}")]
    DiagnosticObjectAllocation {
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact output reservation protocol failed: {detail}: {observation:?}")]
    DiagnosticObjectProtocol {
        detail: &'static str,
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact object inspection failed: {0}")]
    Read(#[from] object::Error),
    #[error("artifact object has incompatible normalized fields: {actual}")]
    IncompatibleObject { actual: String },
    #[error("artifact object does not define exact symbol {symbol}")]
    MissingDefinition { symbol: String },
    #[error("artifact object symbol {symbol} has incompatible definition or linkage")]
    IncompatibleDefinition { symbol: String },
    #[error("artifact object defines unexpected text symbol {symbol}")]
    UnexpectedTextDefinition { symbol: String },
    #[error("artifact object does not define exact material symbol {symbol}")]
    MissingMaterial { symbol: String },
    #[error("artifact object material symbol {symbol} has incompatible bytes or linkage")]
    IncompatibleMaterial { symbol: String },
    #[error("artifact object defines unexpected material symbol {symbol}")]
    UnexpectedMaterial { symbol: String },
    #[error("artifact object contains undefined symbol {symbol}")]
    UndefinedSymbol { symbol: String },
    #[error("artifact object contains relocation in unknown definition section {section}")]
    UnknownRelocationSource { section: String },
    #[error(
        "artifact object definition {definition:?} contains relocation to unsupported target {target}"
    )]
    UnsupportedRelocationTarget {
        definition: NativeFunctionIdentity,
        target: String,
    },
    #[error(
        "artifact object definition {definition:?} relocates to unbound local target {target:?}"
    )]
    UnboundLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "artifact object definition {definition:?} has incompatible relocation to {target:?}: {actual}"
    )]
    IncompatibleLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
        actual: String,
    },
    #[error("artifact manifest construction failed: {0}")]
    Manifest(#[from] ArtifactManifestError),
}

fn baseline_object_module(
    key: &PersistentArtifactKey,
) -> Result<ObjectModule, ArtifactObjectError> {
    let dimensions = key.dimensions();
    dimensions.target.support()?;
    if dimensions.compiler.backend != "cranelift"
        || dimensions.compiler.version != cranelift_object::VERSION
        || !dimensions.compiler.shared_flags.is_empty()
    {
        return Err(ArtifactObjectError::UnsupportedCompiler {
            expected: cranelift_object::VERSION,
        });
    }
    if dimensions.codegen != CodegenPolicy::initial_static_object() {
        return Err(ArtifactObjectError::UnsupportedCodegenPolicy);
    }

    let mut flags = settings::builder();
    for (name, value) in [
        ("opt_level", "speed"),
        ("is_pic", "true"),
        ("use_colocated_libcalls", "false"),
        ("preserve_frame_pointers", "true"),
        ("unwind_info", "false"),
    ] {
        flags.set(name, value).map_err(|error| {
            ArtifactObjectError::BackendConfiguration(format!("{name}={value}: {error}"))
        })?;
    }
    let isa = cranelift_codegen::isa::lookup_by_name(&dimensions.target.triple)?
        .finish(settings::Flags::new(flags))?;
    if isa.default_call_conv() != CallConv::SystemV {
        return Err(ArtifactObjectError::BackendConfiguration(format!(
            "target default call convention is {:?}, expected system_v",
            isa.default_call_conv()
        )));
    }

    let object_name = format!("dreamvm-{}.o", key.digest());
    let mut builder = ObjectBuilder::new(isa, object_name, default_libcall_names())?;
    builder.per_function_section(true);
    Ok(ObjectModule::new(builder))
}

fn validate_current_static_artifact_key(
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<(), ArtifactObjectError> {
    let mut runtime = key.dimensions().runtime.clone();
    runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
    runtime.bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)?;
    let provider = current_static_artifact_provider(runtime);
    if let Some(kind) = key.dimensions().first_mismatch(provider.dimensions()) {
        return Err(ArtifactObjectError::DimensionMismatch { kind });
    }
    Ok(())
}

type SerializedArtifactInventory =
    BTreeMap<NativeFunctionIdentity, Vec<SerializedArtifactMaterial>>;

/// One fully lowered definition waiting for its backend definition phase.
///
/// The current object adapter consumes each value immediately to preserve its
/// established data/text definition order. A fresh per-artifact backend may
/// instead retain the complete closed-graph inventory before defining and
/// finalizing it. This stage owns no executable pointer or runtime binding.
struct LoweredArtifactDefinition {
    identity: NativeFunctionIdentity,
    context: Context,
    materials: Vec<SerializedArtifactMaterial>,
    diagnostics: Option<DiagnosticDefinitionCapture>,
}

fn define_artifact_materials(
    module_backend: &mut impl Module,
    artifact: ArtifactKeyDigest,
    definition: NativeFunctionIdentity,
    materials: &[SerializedArtifactMaterial],
) -> Result<(), ArtifactObjectError> {
    for (ordinal, material) in materials.iter().enumerate() {
        let ordinal = u32::try_from(ordinal)
            .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
        let symbol = material
            .identity()
            .linker_name(artifact, definition, ordinal);
        let data_id = module_backend.declare_data(&symbol, Linkage::Export, false, false)?;
        let mut description = DataDescription::new();
        description.define(material.bytes().to_vec().into_boxed_slice());
        description.set_align(1);
        module_backend.define_data(data_id, &description)?;
    }
    Ok(())
}

fn inspect_artifact_module_object(
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    expected_materials: &SerializedArtifactInventory,
) -> Result<InspectedArtifactObject, ArtifactObjectError> {
    let file = object::File::parse(bytes)?;
    if file.format() != object::BinaryFormat::Elf
        || file.architecture() != object::Architecture::X86_64
        || !file.is_little_endian()
        || !file.is_64()
        || file.kind() != object::ObjectKind::Relocatable
    {
        return Err(ArtifactObjectError::IncompatibleObject {
            actual: format!(
                "{:?}/{:?}/{:?}/{}-bit/{:?}",
                file.format(),
                file.architecture(),
                file.endianness(),
                if file.is_64() { 64 } else { 32 },
                file.kind()
            ),
        });
    }

    let expected_symbols: BTreeMap<&str, &ArtifactConsumerDefinition> = plan
        .definitions
        .values()
        .map(|definition| (definition.symbol.as_str(), definition))
        .collect();
    let artifact = plan.artifact_key.digest();
    let expected_material_symbols = expected_materials
        .iter()
        .flat_map(|(&definition, materials)| {
            materials
                .iter()
                .enumerate()
                .map(move |(ordinal, material)| {
                    material.identity().linker_name(
                        artifact,
                        definition,
                        u32::try_from(ordinal).expect("serialized material ordinal fits u32"),
                    )
                })
        })
        .collect::<BTreeSet<_>>();
    let mut definitions_by_symbol = HashMap::<SymbolIndex, NativeFunctionIdentity>::new();
    let mut definitions_by_section =
        HashMap::<SectionIndex, (NativeFunctionIdentity, u64, u64)>::new();
    let mut definitions = BTreeMap::new();

    for symbol in file.symbols() {
        let name = symbol.name()?;
        if symbol.is_undefined() && !name.is_empty() {
            return Err(ArtifactObjectError::UndefinedSymbol {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Text
            && symbol.is_definition()
            && !expected_symbols.contains_key(name)
        {
            return Err(ArtifactObjectError::UnexpectedTextDefinition {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Data
            && symbol.is_definition()
            && name.starts_with("dream_aot_m")
            && !expected_material_symbols.contains(name)
        {
            return Err(ArtifactObjectError::UnexpectedMaterial {
                symbol: name.to_owned(),
            });
        }
    }

    for definition in plan.definitions.values() {
        let symbol = file.symbol_by_name(&definition.symbol).ok_or_else(|| {
            ArtifactObjectError::MissingDefinition {
                symbol: definition.symbol.clone(),
            }
        })?;
        let expected_linkage = match definition.linkage {
            ArtifactConsumerLinkage::CatalogEntry => {
                symbol.scope() == SymbolScope::Dynamic && symbol.is_global()
            }
            ArtifactConsumerLinkage::InternalBody => {
                symbol.scope() == SymbolScope::Compilation && symbol.is_local()
            }
        };
        let text_section = symbol
            .section_index()
            .map(|index| file.section_by_index(index))
            .transpose()?;
        if !symbol.is_definition()
            || symbol.kind() != SymbolKind::Text
            || symbol.is_weak()
            || symbol.size() == 0
            || !expected_linkage
            || text_section
                .as_ref()
                .is_none_or(|section| section.kind() != SectionKind::Text)
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        let section = symbol
            .section_index()
            .expect("a validated text definition has a section");
        let text_section = text_section.expect("validated text definition has a section");
        let section_name = text_section.name()?.to_owned();
        let section_offset = symbol
            .address()
            .checked_sub(text_section.address())
            .ok_or_else(|| ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            })?;
        if definitions_by_section
            .insert(
                section,
                (definition.identity, symbol.address(), symbol.size()),
            )
            .is_some()
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        definitions_by_symbol.insert(symbol.index(), definition.identity);
        definitions.insert(
            definition.identity,
            InspectedArtifactDefinition {
                code_size: symbol.size(),
                materials: Vec::new(),
                section: section_name,
                section_offset,
            },
        );
    }

    for (&definition, materials) in expected_materials {
        let inspected_definition = definitions
            .get_mut(&definition)
            .ok_or(ArtifactObjectError::UnknownDefinition { definition })?;
        for (ordinal, material) in materials.iter().enumerate() {
            let ordinal = u32::try_from(ordinal)
                .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
            let name = material
                .identity()
                .linker_name(artifact, definition, ordinal);
            let symbol =
                file.symbol_by_name(&name)
                    .ok_or_else(|| ArtifactObjectError::MissingMaterial {
                        symbol: name.clone(),
                    })?;
            let section = symbol
                .section_index()
                .map(|index| file.section_by_index(index))
                .transpose()?;
            if !symbol.is_definition()
                || symbol.kind() != SymbolKind::Data
                || symbol.is_weak()
                || !symbol.is_global()
                || symbol.scope() != SymbolScope::Dynamic
                || symbol.size() != material.bytes().len() as u64
                || section
                    .as_ref()
                    .is_none_or(|section| section.kind() != SectionKind::ReadOnlyData)
            {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let section = section.expect("validated material has a data section");
            let offset = symbol
                .address()
                .checked_sub(section.address())
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            let size = usize::try_from(symbol.size()).map_err(|_| {
                ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                }
            })?;
            let actual = section
                .data()?
                .get(offset..offset.saturating_add(size))
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            if actual != material.bytes() {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let identity = ArtifactMaterial::from_bytes(material.kind(), actual);
            identity.validate_bytes(actual)?;
            inspected_definition.materials.push(identity);
        }
    }

    let mut relocations = Vec::new();
    for section in file.sections() {
        let section_name = section.name()?.to_owned();
        for (section_offset, relocation) in section.relocations() {
            let Some(&(definition_identity, definition_address, definition_size)) =
                definitions_by_section.get(&section.index())
            else {
                return Err(ArtifactObjectError::UnknownRelocationSource {
                    section: section_name,
                });
            };
            let definition_end = definition_address.checked_add(definition_size).ok_or(
                ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                },
            )?;
            if section_offset < definition_address || section_offset >= definition_end {
                return Err(ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                });
            }
            let RelocationTarget::Symbol(target_index) = relocation.target() else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{:?}", relocation.kind(), relocation.target()),
                });
            };
            let target = file.symbol_by_index(target_index)?;
            let target_name = target.name()?;
            let Some(&target_identity) = definitions_by_symbol.get(&target_index) else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{target_name}", relocation.kind()),
                });
            };
            let definition = &plan.definitions[&definition_identity];
            if !definition
                .local_bindings
                .iter()
                .any(|binding| binding.target == target_identity)
            {
                return Err(ArtifactObjectError::UnboundLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                });
            }

            if relocation.kind() != RelocationKind::PltRelative
                || relocation.encoding() != RelocationEncoding::X86Branch
                || relocation.size() != 32
                || relocation.addend() != -4
                || relocation.has_implicit_addend()
            {
                return Err(ArtifactObjectError::IncompatibleLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                    actual: format!(
                        "{:?}/{:?}/{}-bit/addend={}/implicit={}",
                        relocation.kind(),
                        relocation.encoding(),
                        relocation.size(),
                        relocation.addend(),
                        relocation.has_implicit_addend()
                    ),
                });
            }
            relocations.push(ArtifactRelocation::new(
                definition_identity,
                section_offset - definition_address,
                target_identity,
                ArtifactRelocationKind::PltRelative,
                ManifestRelocationEncoding::X86Branch,
                32,
                -4,
            ));
        }
    }
    relocations.sort_unstable();
    Ok(InspectedArtifactObject {
        definitions,
        relocations,
    })
}

fn artifact_native_map(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    excluded: &BTreeSet<NativeFunctionIdentity>,
) -> Result<NativeMap, ArtifactObjectError> {
    let mut native_map = NativeMap::new();
    for &(ordinal, identity, func_id) in &bound.local_bindings {
        if excluded.contains(&identity) {
            continue;
        }
        let entry_label = identity.entry_label();
        if native_map
            .insert(
                entry_label,
                NativeCalleeEdge {
                    identity,
                    func_id,
                    context_ordinal: ordinal as usize,
                },
            )
            .is_some()
        {
            return Err(ArtifactObjectError::DuplicateLocalEntryBinding {
                definition,
                entry_label,
            });
        }
    }
    Ok(native_map)
}

fn artifact_recipe_members(
    definition: NativeFunctionIdentity,
    member_labels: &[u32],
    cache_guarded_x_operands: bool,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
) -> Result<Vec<SccMember>, ArtifactObjectError> {
    if member_labels.is_empty()
        || member_labels.len() > RECURSION_SCC_MAX
        || !member_labels.windows(2).all(|pair| pair[0] < pair[1])
    {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "SCC members are not a nonempty canonical label set",
        });
    }

    let mut functions = Vec::with_capacity(member_labels.len());
    for &entry_label in member_labels {
        let function = label_map.get(&entry_label).copied().ok_or(
            ArtifactObjectError::MissingRecipeEntry {
                definition,
                entry_label,
            },
        )?;
        functions.push(function);
    }
    let member_set: HashSet<(u32, u32)> = functions
        .iter()
        .map(|function| (function.entry.0, function.arity))
        .collect();

    functions
        .into_iter()
        .map(|function| {
            let (start, end) = function_instruction_range(module, function);
            let y_depth = recursion_admit(
                module,
                &module.instructions[start..end],
                &member_set,
                bif_table,
            )
            .map_err(|name| JitError::UnsupportedOpcode { name })?;
            Ok(SccMember {
                func_ir: function.clone(),
                y_depth,
                cache_guarded_x_operands,
            })
        })
        .collect::<Result<Vec<_>, JitError>>()
        .map_err(ArtifactObjectError::Lowering)
}

fn artifact_bound_local(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<(u32, FuncId), ArtifactObjectError> {
    bound
        .local_bindings
        .iter()
        .find_map(|&(ordinal, candidate, func_id)| {
            (candidate == target).then_some((ordinal, func_id))
        })
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "recipe target is not an exact local binding",
        })
}

fn artifact_wrapper_target(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<FuncId, ArtifactObjectError> {
    let [(ordinal, candidate, func_id)] = bound.local_bindings.as_slice() else {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper does not have exactly one local binding",
        });
    };
    if *ordinal != 0 || *candidate != target {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper binding does not match its recipe target",
        });
    }
    Ok(*func_id)
}

fn artifact_member_index(
    definition: NativeFunctionIdentity,
    members: &[SccMember],
    selected_entry: u32,
) -> Result<usize, ArtifactObjectError> {
    members
        .iter()
        .position(|member| member.func_ir.entry.0 == selected_entry)
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "selected entry is not an SCC recipe member",
        })
}

#[allow(clippy::too_many_lines)]
fn lower_artifact_definition(
    module_backend: &mut impl Module,
    arena: &ArtifactModuleBindingArena,
    definition_identity: NativeFunctionIdentity,
    definition: &ArtifactConsumerDefinition,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
    diagnostics: Option<&mut DiagnosticDefinitionCapture>,
) -> Result<(Context, MaterializationStore), ArtifactObjectError> {
    let bound = arena.definitions.get(&definition_identity).ok_or(
        ArtifactObjectError::UnknownDefinition {
            definition: definition_identity,
        },
    )?;
    let empty_ext = ExtCallCtx::default();
    let standard = definition.calling_convention == ArtifactCallConvention::Standard;

    match &definition.recipe {
        ArtifactEmissionRecipe::Ordinary { entry_label } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "ordinary identity or calling convention does not match",
                });
            }
            let function = label_map.get(entry_label).copied().ok_or(
                ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                },
            )?;
            let (start, end) = function_instruction_range(module, function);
            let instructions = &module.instructions[start..end];
            let y_depth = leaf_y_depth(module, instructions)
                .map_err(|name| JitError::UnsupportedOpcode { name })?;
            let source_ips: Vec<usize> = (start..end).collect();
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                function,
                instructions,
                &native_map,
                &empty_ext,
                None,
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                diagnostics.map(|capture| &mut capture.lowering),
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
                || !bound.local_bindings.is_empty()
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "list-filter identity, convention, or bindings do not match",
                });
            }
            if !label_map.contains_key(entry_label) {
                return Err(ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                });
            }
            Ok((
                lower_list_filter_rem_ne_zero(
                    module_backend,
                    bound.func_id,
                    ListFilterRemNeZeroPlan {
                        cost_pack: *cost_pack,
                    },
                ),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            if definition.calling_convention != *calling_convention {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion recipe and declaration conventions differ",
                });
            }
            let tail = *calling_convention == ArtifactCallConvention::Tail;
            let expected_role = if tail {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            if definition_identity != NativeFunctionIdentity::new(*selected_entry, expected_role) {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion body identity does not match its selected entry",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                tail,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let member_identities: BTreeSet<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role))
                .collect();
            let native_map = artifact_native_map(definition_identity, bound, &member_identities)?;
            let mut member_map = HashMap::new();
            for member in &members {
                let target = NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role);
                let (ordinal, func_id) = artifact_bound_local(definition_identity, bound, target)?;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, ordinal as usize),
                );
            }
            let member = &members[selected];
            let (start, end) = function_instruction_range(module, &member.func_ir);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: start,
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: tail,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &module.instructions[start..end],
                &native_map,
                &empty_ext,
                Some(rec),
                &member.y_depth,
                bound.func_id,
                bif_table,
                tail.then_some(CallConv::Tail),
                None,
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::TailEntryWrapper { body } => {
            if definition_identity.role() != NativeFunctionRole::TailEntry
                || definition_identity.entry_label() != body.entry_label()
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "tail wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_main_wrapper(module_backend, bound.func_id, body_id),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedCall)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-call identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-call recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_entry_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedSharedBody { members } => {
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let expected = NativeFunctionIdentity::new(
                members[0].func_ir.entry.0,
                NativeFunctionRole::FusedBody,
            );
            if definition_identity != expected || !standard {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "shared fused-body identity or convention does not match",
                });
            }
            let entry_labels: Vec<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let fused_labels: HashSet<u32> = entry_labels.iter().copied().collect();
            let member_map = members
                .iter()
                .enumerate()
                .map(|(member_index, member)| {
                    (
                        member.func_ir.entry.0,
                        (bound.func_id, member.func_ir.arity, member_index),
                    )
                })
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_shared_body_inputs(module, &members);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: members[0].cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(entry_labels),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &members[0].func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::FusedEntry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused entry-wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_entry_label_wrapper(module_backend, bound.func_id, body_id, *entry_label),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedTail)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-tail identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                true,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-tail recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let (instructions, source_ips, y_depth) =
                fused_tail_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(fused_labels),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                &empty_ext,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
    }
}

fn stage_artifact_definition(
    module_backend: &mut impl Module,
    arena: &ArtifactModuleBindingArena,
    definition_identity: NativeFunctionIdentity,
    definition: &ArtifactConsumerDefinition,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
    mut diagnostics: Option<DiagnosticDefinitionCapture>,
) -> Result<LoweredArtifactDefinition, ArtifactObjectError> {
    let (context, materials) = lower_artifact_definition(
        module_backend,
        arena,
        definition_identity,
        definition,
        module,
        label_map,
        bif_table,
        diagnostics.as_mut(),
    )?;
    let materials =
        materials
            .serialize_artifact_materials(module)
            .map_err(
                |(ordinal, source)| ArtifactObjectError::MaterialSerialization {
                    definition: definition_identity,
                    ordinal,
                    source,
                },
            )?;
    Ok(LoweredArtifactDefinition {
        identity: definition_identity,
        context,
        materials,
        diagnostics,
    })
}

fn current_static_artifact_dimensions(runtime: RuntimeIdentity) -> ArtifactDimensions {
    ArtifactDimensions {
        product: NativeExecutionProduct::LegacyOwningAbi12,
        schemas: ArtifactSchemaVersions::new(
            ARTIFACT_MANIFEST_ENCODING_VERSION,
            3,
            1,
            1,
            1,
            1,
            1,
            1,
        ),
        compiler: CompilerIdentity {
            backend: "cranelift".to_owned(),
            version: cranelift_object::VERSION.to_owned(),
            shared_flags: BTreeMap::new(),
        },
        target: TargetSpec::baseline_x86_64_linux(),
        codegen: CodegenPolicy::initial_static_object(),
        runtime,
    }
}

pub(crate) fn current_static_artifact_provider(runtime: RuntimeIdentity) -> StaticArtifactProvider {
    let product = NativeExecutionProduct::LegacyOwningAbi12;
    StaticArtifactProvider::new(
        current_static_artifact_dimensions(runtime),
        AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyRuntimeLayout>(),
        ),
        AbiHeader::new(
            AbiKind::CODE_CTX,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyCodeLayout>(),
        ),
        AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyFrameLayout>(),
        ),
        HELPER_CATALOG_VERSION,
        u32::try_from(NativeHelper::COUNT).expect("native helper count fits its ABI field"),
    )
}

fn artifact_abi_requirements(key: &PersistentArtifactKey) -> ArtifactAbiRequirements {
    current_static_artifact_provider(key.dimensions().runtime.clone()).requirements()
}

fn artifact_manifest_from_inspection(
    key: &PersistentArtifactKey,
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    inspected: &InspectedArtifactObject,
) -> Result<ArtifactManifest, ArtifactObjectError> {
    let definitions = plan
        .definitions
        .values()
        .map(|definition| {
            let inspected = inspected.definitions.get(&definition.identity).ok_or(
                ArtifactObjectError::UnknownDefinition {
                    definition: definition.identity,
                },
            )?;
            let linkage = match definition.linkage {
                ArtifactConsumerLinkage::CatalogEntry => ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactConsumerLinkage::InternalBody => ArtifactDefinitionLinkage::InternalBody,
            };
            let calling_convention = match definition.calling_convention {
                ArtifactCallConvention::Standard => ManifestCallConvention::SystemV,
                ArtifactCallConvention::Tail => ManifestCallConvention::Tail,
            };
            Ok(ArtifactDefinition::new(
                definition.identity,
                linkage,
                calling_convention,
                inspected.code_size,
                definition
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect(),
                inspected.materials.clone(),
            ))
        })
        .collect::<Result<Vec<_>, ArtifactObjectError>>()?;
    let manifest = ArtifactManifest::try_new(
        key.clone(),
        ArtifactObjectIdentity::from_bytes(bytes),
        artifact_abi_requirements(key),
        definitions,
        plan.rejected_entries.iter().copied().collect(),
        inspected.relocations.clone(),
    )?;
    manifest.validate_object(bytes)?;
    Ok(manifest)
}

/// Emit one baseline object and complete manifest from one prepared build.
///
/// The prepared value is consumed exactly once. This function does not rerun
/// graph planning or consumer projection, select a subset, introduce JIT
/// namespaces, or accept a lowering inventory that cannot be represented
/// exactly.
fn emit_prepared_artifact_module_product(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let plan = prepared.into_persistent_consumer()?;
    #[cfg(not(test))]
    let ArtifactPlanKey::Persistent(key) = &plan.artifact_key;
    #[cfg(test)]
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    emit_artifact_module_product_from_plan(&plan, module, bif_table, key, None)
}

fn emit_prepared_artifact_module_product_for_budget(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
    max_object_bytes: Option<usize>,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    let plan = prepared.into_persistent_consumer()?;
    #[cfg(not(test))]
    let ArtifactPlanKey::Persistent(key) = &plan.artifact_key;
    #[cfg(test)]
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    emit_artifact_module_product_from_plan_for_budget(
        &plan,
        module,
        bif_table,
        key,
        max_object_bytes,
    )
}

#[cfg(test)]
fn emit_artifact_module_product(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    let prepared = PreparedTextArtifactBuild::try_new(plan.clone())?;
    emit_prepared_artifact_module_product(prepared, module, bif_table)
}

#[cfg(test)]
fn emit_artifact_module_product_with_key(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    if plan.artifact_key.digest() != key.digest() {
        return Err(ArtifactObjectError::ArtifactIdentityMismatch);
    }
    let prepared = PreparedTextArtifactBuild::try_new_for_key(plan.clone(), key)?;
    emit_prepared_artifact_module_product_with_key_and_diagnostics(
        prepared, module, bif_table, key, None,
    )
}

fn emit_prepared_artifact_module_product_with_key_and_diagnostics(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    if prepared.consumer.artifact_key.digest() != key.digest() {
        return Err(ArtifactObjectError::ArtifactIdentityMismatch);
    }
    let plan = prepared.into_consumer_for_key(key)?;
    emit_artifact_module_product_from_plan(&plan, module, bif_table, key, diagnostics)
}

fn emit_artifact_module_product_from_plan(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let emission = emit_artifact_module_product_from_plan_with_output(
        plan,
        module,
        bif_table,
        key,
        diagnostics,
        ArtifactObjectOutputMode::Production,
    )?;
    debug_assert!(emission.object_reservation.is_none());
    Ok(emission.artifact)
}

fn emit_artifact_module_product_from_plan_for_budget(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    max_object_bytes: Option<usize>,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    let emission = emit_artifact_module_product_from_plan_with_output(
        plan,
        module,
        bif_table,
        key,
        None,
        ArtifactObjectOutputMode::BudgetDiagnostic {
            max_bytes: max_object_bytes,
        },
    )?;
    debug_assert!(emission.object_reservation.is_some());
    Ok(emission)
}

fn emit_artifact_module_product_from_plan_with_output(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
    output_mode: ArtifactObjectOutputMode,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    validate_current_static_artifact_key(key, bif_table)?;
    let mut object_module = baseline_object_module(key)?;
    let producer = diagnostics.as_ref().map(|batch| {
        diagnostic_producer(
            &batch.comparison,
            object_module.isa(),
            CpuProfile::Baseline,
            true,
        )
    });
    let arena = ArtifactModuleBindingArena::declare(&mut object_module, plan)?;
    let label_map: HashMap<u32, &FunctionIr> = module
        .functions
        .iter()
        .map(|function| (function.entry.0, function))
        .collect();
    let artifact = plan.artifact_key.digest();
    let mut serialized_materials = SerializedArtifactInventory::new();
    let catalog_entries: BTreeMap<NativeFunctionIdentity, u32> = plan
        .definitions
        .values()
        .filter(|definition| definition.linkage == ArtifactConsumerLinkage::CatalogEntry)
        .enumerate()
        .map(|(ordinal, definition)| {
            (
                definition.identity,
                u32::try_from(ordinal).expect("artifact catalog fits u32"),
            )
        })
        .collect();
    let mut diagnostic_captures = Vec::new();

    for (&definition_identity, definition) in &plan.definitions {
        let canonical_symbol =
            ArtifactFunctionSymbol::new(artifact, definition_identity).linker_name();
        if definition.identity != definition_identity || definition.symbol != canonical_symbol {
            return Err(ArtifactObjectError::NonCanonicalSymbol {
                definition: definition_identity,
            });
        }
        let bound = &arena.definitions[&definition_identity];
        let capture = if diagnostics
            .as_ref()
            .is_some_and(|batch| batch.wants(module.metadata.source_identity, definition_identity))
        {
            match &definition.recipe {
                ArtifactEmissionRecipe::Ordinary { entry_label } => {
                    let function = label_map.get(entry_label).copied().ok_or(
                        ArtifactObjectError::MissingRecipeEntry {
                            definition: definition_identity,
                            entry_label: *entry_label,
                        },
                    )?;
                    let (start, end) = function_instruction_range(module, function);
                    Some(DiagnosticDefinitionCapture::static_artifact(
                        module,
                        function,
                        definition_identity,
                        artifact,
                        producer
                            .clone()
                            .expect("observed artifact retains producer identity"),
                        diagnostics
                            .as_ref()
                            .expect("observed artifact retains batch")
                            .comparison
                            .clone(),
                        NativeEmissionRecipe::Ordinary {
                            entry_label: *entry_label,
                        },
                        definition.symbol.clone(),
                        catalog_entries.get(&definition_identity).copied(),
                        &(start..end).collect::<Vec<_>>(),
                        arena
                            .identities_by_func_id
                            .iter()
                            .map(|(func_id, identity)| (func_id.as_u32(), *identity))
                            .collect(),
                    )?)
                }
                _ => None,
            }
        } else {
            None
        };
        let LoweredArtifactDefinition {
            identity,
            mut context,
            materials,
            diagnostics: mut capture,
        } = stage_artifact_definition(
            &mut object_module,
            &arena,
            definition_identity,
            definition,
            module,
            &label_map,
            bif_table,
            capture,
        )?;
        define_artifact_materials(&mut object_module, artifact, identity, &materials)?;
        if !materials.is_empty() {
            serialized_materials.insert(identity, materials);
        }
        arena.validate_completed_clif(identity, &context.func)?;
        define_shared_clif(
            &mut object_module,
            bound.func_id,
            &mut context,
            capture.as_mut(),
        )?;
        if let Some(capture) = capture {
            diagnostic_captures.push(capture);
        }
    }

    let product = object_module.finish();
    let (object, object_reservation) = match output_mode {
        ArtifactObjectOutputMode::Production => (product.emit()?, None),
        ArtifactObjectOutputMode::BudgetDiagnostic { max_bytes } => {
            let mut buffer = BoundedObjectBuffer::new(max_bytes);
            let emission = product.object.emit(&mut buffer);
            let (object, observation) = buffer.finish(emission)?;
            (object, Some(observation))
        }
    };
    let inspected = inspect_artifact_module_object(&object, plan, &serialized_materials)?;
    if let Some(batch) = diagnostics {
        let file = object::File::parse(object.as_slice())?;
        for mut capture in diagnostic_captures {
            let definition = inspected
                .definitions
                .get(&capture.definition.shared().function())
                .ok_or(ArtifactObjectError::UnknownDefinition {
                    definition: capture.definition.shared().function(),
                })?;
            let machine_code = capture
                .pending_evidence
                .as_ref()
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: "static placement join has no compiled machine bytes".to_owned(),
                })?
                .machine_code
                .value();
            if machine_code.len() as u64 != definition.code_size {
                return Err(JitError::DiagnosticCapture {
                    message: format!(
                        "static placement size {} differs from compiled byte length {}",
                        definition.code_size,
                        machine_code.len()
                    ),
                }
                .into());
            }
            let section = file.section_by_name(&definition.section).ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: format!(
                        "inspected static placement section {} is absent",
                        definition.section
                    ),
                }
            })?;
            let start = usize::try_from(definition.section_offset).map_err(|_| {
                JitError::DiagnosticCapture {
                    message: "static placement offset does not fit usize".to_owned(),
                }
            })?;
            let end = start.checked_add(machine_code.len()).ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: "static placement byte range overflows usize".to_owned(),
                }
            })?;
            let placed =
                section
                    .data()?
                    .get(start..end)
                    .ok_or_else(|| JitError::DiagnosticCapture {
                        message: "static placement byte range exceeds its section".to_owned(),
                    })?;
            if placed != machine_code {
                return Err(JitError::DiagnosticCapture {
                    message: "final static section bytes differ from compiled evidence".to_owned(),
                }
                .into());
            }
            capture.placement = Some(NativeCodePlacement::ObjectSection {
                section: definition.section.clone(),
                offset: definition.section_offset,
            });
            batch.push(capture)?;
        }
    }
    let manifest = artifact_manifest_from_inspection(key, &object, plan, &inspected)?;
    debug_assert_eq!(manifest.artifact(), artifact);
    Ok(ArtifactModuleEmission {
        artifact: StaticModuleArtifact { object, manifest },
        object_reservation,
    })
}

fn budget_declared_slack(
    declaration: TextArtifactBudgetDeclaredBytes,
    actual: u64,
    dimension: &'static str,
) -> Result<TextArtifactBudgetDeclaredBytes, &'static str> {
    match declaration {
        TextArtifactBudgetDeclaredBytes::Exact(declared) => declared
            .checked_sub(actual)
            .map(TextArtifactBudgetDeclaredBytes::Exact)
            .ok_or(dimension),
        TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection => {
            Ok(TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection)
        }
    }
}

fn budget_slack(
    declarations: TextArtifactBudgetDeclarations,
    actuals: crate::text_artifact_observation::TextArtifactBudgetActuals,
) -> Result<TextArtifactBudgetSlack, &'static str> {
    Ok(TextArtifactBudgetSlack {
        object_bytes: budget_declared_slack(
            declarations.object_bytes,
            actuals.object_bytes,
            "object bytes",
        )?,
        text_mapped_bytes: budget_declared_slack(
            declarations.text_mapped_bytes,
            actuals.text.mapped_bytes,
            "text mapped bytes",
        )?,
        material_mapped_bytes: budget_declared_slack(
            declarations.material_mapped_bytes,
            actuals.material.map_or(0, |material| material.mapped_bytes),
            "material mapped bytes",
        )?,
        sealed_metadata_bytes: budget_declared_slack(
            declarations.sealed_metadata_bytes,
            actuals.metadata.retained_heap_bytes,
            "sealed metadata bytes",
        )?,
        retained_requested_bytes: budget_declared_slack(
            declarations.retained_requested_bytes,
            actuals.retained_requested_bytes,
            "retained requested bytes",
        )?,
        transient_build_bytes: budget_declared_slack(
            declarations.transient_build_bytes,
            actuals.transient_peak_bytes,
            "transient build bytes",
        )?,
    })
}

fn budget_object_failure_observation(
    error: &ArtifactObjectError,
) -> (
    TextArtifactBudgetFailureStage,
    Option<TextArtifactObjectReservationObservation>,
) {
    match error {
        ArtifactObjectError::DiagnosticObjectLimit { observation } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        ArtifactObjectError::DiagnosticObjectAllocation { observation } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        ArtifactObjectError::DiagnosticObjectProtocol { observation, .. } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        _ => (TextArtifactBudgetFailureStage::ObjectEmission, None),
    }
}

/// Observe one exact prepared build through emission, P1 load, P2 seal, and
/// final owner drop without exposing the artifact or changing production
/// compilation.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn observe_text_artifact_budget(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
    max_object_bytes: Option<usize>,
) -> TextArtifactBudgetObservation {
    let artifact = key.digest();
    let source_entry_count = match u64::try_from(module.functions.len()) {
        Ok(count) => count,
        Err(_) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                u64::MAX,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Planning,
                "source entry count does not fit u64",
            );
        }
    };
    if let Err(error) = validate_current_static_artifact_key(key, bif_table) {
        return TextArtifactBudgetObservation::rejected(
            artifact,
            source_entry_count,
            None,
            None,
            None,
            TextArtifactBudgetFailureStage::KeyValidation,
            error.to_string(),
        );
    }
    let graph = match ArtifactModulePlan::new(module, key, bif_table) {
        Ok(graph) => graph,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Planning,
                error.to_string(),
            );
        }
    };
    if graph.definitions.is_empty() {
        let rejected_entry_count = u64::try_from(graph.rejected_entries.len()).unwrap_or(u64::MAX);
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: None,
            object_reservation: None,
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop: None,
            failure_witness: None,
            terminal: TextArtifactBudgetTerminal::NoDefinitions {
                rejected_entry_count,
            },
        };
    }
    let consumer = match ArtifactConsumerPlan::from_plan(&graph) {
        Ok(consumer) => consumer,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::ConsumerProjection,
                error.to_string(),
            );
        }
    };
    let prepared = match PreparedTextArtifactBuild::try_new(consumer) {
        Ok(prepared) => prepared,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Preparation,
                error.to_string(),
            );
        }
    };
    let declarations = prepared.declarations.budget_observation();
    if declarations.source_entry_count != source_entry_count {
        return TextArtifactBudgetObservation::rejected(
            artifact,
            source_entry_count,
            Some(declarations),
            None,
            None,
            TextArtifactBudgetFailureStage::ObservationJoin,
            "prepared source-entry count differs from the exact module",
        );
    }
    let emission = match emit_prepared_artifact_module_product_for_budget(
        prepared,
        module,
        bif_table,
        max_object_bytes,
    ) {
        Ok(emission) => emission,
        Err(error) => {
            let (stage, object_reservation) = budget_object_failure_observation(&error);
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                Some(declarations),
                object_reservation,
                None,
                stage,
                error.to_string(),
            );
        }
    };
    let object_reservation = emission
        .object_reservation
        .expect("budget emission records one output reservation");
    let loader =
        crate::safe_artifact_loader::observe_static_module_artifact_budget(emission.artifact);
    if let Some(failure) = loader.failure {
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: Some(declarations),
            object_reservation: Some(object_reservation),
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop: Some(loader.accounting_after_drop),
            failure_witness: loader.failure_witness,
            terminal: TextArtifactBudgetTerminal::Rejected(failure),
        };
    }
    let actuals = loader
        .actuals
        .expect("successful loader observation retains exact actuals");
    if object_reservation.exact_serialized_bytes != Some(actuals.object_bytes) {
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: Some(declarations),
            object_reservation: Some(object_reservation),
            actuals: Some(actuals),
            slack: None,
            accounting_while_live: loader.accounting_while_live,
            accounting_after_drop: Some(loader.accounting_after_drop),
            failure_witness: None,
            terminal: TextArtifactBudgetTerminal::Rejected(
                crate::text_artifact_observation::TextArtifactBudgetFailure {
                    stage: TextArtifactBudgetFailureStage::ObservationJoin,
                    detail: "output reservation differs from the P1 temporary object extent"
                        .to_owned(),
                },
            ),
        };
    }
    let slack = match budget_slack(declarations, actuals) {
        Ok(slack) => slack,
        Err(dimension) => {
            return TextArtifactBudgetObservation {
                artifact,
                source_entry_count,
                declarations: Some(declarations),
                object_reservation: Some(object_reservation),
                actuals: Some(actuals),
                slack: None,
                accounting_while_live: loader.accounting_while_live,
                accounting_after_drop: Some(loader.accounting_after_drop),
                failure_witness: None,
                terminal: TextArtifactBudgetTerminal::Rejected(
                    crate::text_artifact_observation::TextArtifactBudgetFailure {
                        stage: TextArtifactBudgetFailureStage::ObservationJoin,
                        detail: format!("actual {dimension} exceeds its prepared declaration"),
                    },
                ),
            };
        }
    };
    TextArtifactBudgetObservation {
        artifact,
        source_entry_count,
        declarations: Some(declarations),
        object_reservation: Some(object_reservation),
        actuals: Some(actuals),
        slack: Some(slack),
        accounting_while_live: loader.accounting_while_live,
        accounting_after_drop: Some(loader.accounting_after_drop),
        failure_witness: None,
        terminal: TextArtifactBudgetTerminal::Completed,
    }
}

/// Project one exact module's current static admission and emitted shape.
///
/// This maintainer and test seam accounts for every source function exactly
/// once and exposes final inspected definition sizes and relocations. It may
/// transiently emit an object, but the returned value deliberately omits its
/// bytes and every runtime registration or publication capability.
///
/// # Errors
///
/// Returns a fail-closed error when planning, consumer projection, lowering,
/// object emission, final inspection, or manifest validation rejects the
/// module.
///
/// # Panics
///
/// Panics when the private planner, emitted manifest, and source-function
/// inventory disagree. Such disagreement is a compiler invariant violation,
/// not an unsupported input shape.
pub fn project_static_module_aot(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<StaticModuleAotProjection, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let product = if graph.definitions.is_empty() {
        None
    } else {
        let plan = ArtifactConsumerPlan::from_plan(&graph)
            .map_err(StaticArtifactEmissionErrorInner::from)?;
        let prepared = PreparedTextArtifactBuild::try_new(plan)
            .map_err(StaticArtifactEmissionErrorInner::from)?;
        Some(
            emit_prepared_artifact_module_product(prepared, module, bif_table)
                .map_err(StaticArtifactEmissionErrorInner::from)?,
        )
    };

    let (object_identity, definitions, relocations) = match product {
        Some(product) => {
            let manifest = product.manifest();
            assert_eq!(
                manifest.rejected_entries(),
                graph.rejected_entries.iter().copied().collect::<Vec<_>>(),
                "offline projection and emitted manifest must agree on rejected labels"
            );
            assert_eq!(
                manifest
                    .definitions()
                    .iter()
                    .map(ArtifactDefinition::identity)
                    .collect::<Vec<_>>(),
                graph.definitions.keys().copied().collect::<Vec<_>>(),
                "offline projection and emitted manifest must agree on definitions"
            );
            let definitions = manifest
                .definitions()
                .iter()
                .map(|definition| StaticDefinitionProjection {
                    identity: definition.identity(),
                    catalog_ordinal: definition.entry_ordinal().map(|ordinal| ordinal.get()),
                    code_size: definition.code_size(),
                    local_contexts: definition.local_contexts().to_vec(),
                    materials: definition.materials().to_vec(),
                })
                .collect();
            (
                Some(manifest.object()),
                definitions,
                manifest.relocations().to_vec(),
            )
        }
        None => {
            assert!(
                graph.catalog_identities.is_empty(),
                "an empty artifact plan cannot retain admitted catalog entries"
            );
            (None, Vec::new(), Vec::new())
        }
    };

    let mut functions: Vec<_> = module.functions.iter().collect();
    functions.sort_by_key(|function| function.entry.0);
    let source_entries = functions
        .into_iter()
        .map(|function| {
            let entry_label = function.entry.0;
            let admission = match (
                graph.catalog_identities.get(&entry_label),
                graph.rejection_provenance.get(&entry_label),
            ) {
                (Some(identity), None) => StaticSourceEntryAdmission::Admitted(*identity),
                (None, Some(rejection)) => StaticSourceEntryAdmission::Rejected(rejection.clone()),
                _ => panic!("source entry {entry_label} must be admitted or rejected exactly once"),
            };
            StaticSourceEntryProjection {
                entry_label,
                function: module
                    .atom(function.name)
                    .expect("an artifact function belongs to its module image")
                    .as_str()
                    .to_owned(),
                arity: function.arity,
                admission,
            }
        })
        .collect();

    Ok(StaticModuleAotProjection {
        module: module.module_name().as_str().to_owned(),
        raw_beam: key.beam(),
        artifact: key.digest(),
        object_identity,
        source_entries,
        definitions,
        relocations,
    })
}

/// Emit one deterministic, self-describing artifact for an exact BEAM module.
///
/// The caller supplies a complete persistent key rather than loose dimensions.
/// The emitter verifies that key against the lowered module's raw BEAM identity,
/// plans the complete admitted definition graph, rejects incompatible imports,
/// and derives both returned halves from final ELF inspection. A valid module
/// with no admitted native definitions returns `Ok(None)` and remains
/// interpreter-only; no empty object or manifest is fabricated.
///
/// The product is not executable by itself. Static linking, descriptor
/// retention, runtime materialization, registration, and generation binding
/// remain separate assembly steps.
///
/// # Errors
///
/// Returns a fail-closed error when planning, consumer projection, lowering,
/// object emission, final inspection, or manifest validation rejects the
/// module.
pub fn emit_static_module_artifact(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    let prepared =
        PreparedTextArtifactBuild::try_new(plan).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_prepared_artifact_module_product(prepared, module, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)
        .map_err(StaticArtifactEmissionError::from)
        .map(Some)
}

/// Emit one store-bound artifact with the admitted object-output ceiling.
///
/// This is the private P3 worker seam. It follows the same one-shot prepared
/// build as ordinary static emission, but passes the already-reserved object
/// extent into the diagnostic output buffer's hard allocation gate. It grants
/// no store insertion, address, binding, publication, or invocation authority.
pub(super) fn emit_static_module_artifact_for_store(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
    max_object_bytes: usize,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    let prepared =
        PreparedTextArtifactBuild::try_new(plan).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_prepared_artifact_module_product_for_budget(
        prepared,
        module,
        bif_table,
        Some(max_object_bytes),
    )
    .map(|emission| Some(emission.artifact))
    .map_err(StaticArtifactEmissionErrorInner::from)
    .map_err(StaticArtifactEmissionError::from)
}

/// Emit one static module artifact while collecting an opt-in diagnostic for
/// one exact admitted definition.
///
/// The diagnostic is joined to its final object section only after the same
/// object inspection that constructs the manifest. Existing static emission
/// remains on the `None` path.
///
/// # Errors
///
/// Returns the same fail-closed errors as [`emit_static_module_artifact`], plus
/// a lowering error if complete schema-versioned evidence cannot be retained.
#[cfg_attr(not(test), allow(dead_code))]
pub fn emit_static_module_artifact_with_diagnostics(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
    diagnostics: &mut NativeDiagnosticBatch,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    record_selected_static_rejection(module, key, &graph, diagnostics)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    let prepared =
        PreparedTextArtifactBuild::try_new(plan).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_prepared_artifact_module_product_with_key_and_diagnostics(
        prepared,
        module,
        bif_table,
        key,
        Some(diagnostics),
    )
    .map_err(StaticArtifactEmissionErrorInner::from)
    .map_err(StaticArtifactEmissionError::from)
    .map(Some)
}

fn record_selected_static_rejection(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    graph: &ArtifactModulePlan,
    diagnostics: &mut NativeDiagnosticBatch,
) -> Result<(), ArtifactObjectError> {
    let selected = diagnostics.selected();
    if selected.role() != NativeFunctionRole::Entry
        || !graph.rejected_entries.contains(&selected.entry_label())
        || !diagnostics.wants(module.metadata.source_identity, selected)
    {
        return Ok(());
    }
    let function = module
        .functions
        .iter()
        .find(|function| function.entry.0 == selected.entry_label())
        .ok_or(ArtifactObjectError::MissingRecipeEntry {
            definition: selected,
            entry_label: selected.entry_label(),
        })?;
    let rejection = graph
        .rejection_provenance
        .get(&selected.entry_label())
        .expect("every rejected artifact entry retains typed provenance");
    let dreamvm_ir::BeamSourceIdentity::RawBeam(raw_beam) = module.metadata.source_identity else {
        return Err(ArtifactObjectError::Lowering(JitError::DiagnosticCapture {
            message: "static rejection diagnostic source is synthetic".to_owned(),
        }));
    };
    let object_module = baseline_object_module(key)?;
    let record = NativeDiagnosticRecord::Rejection(NativeRejectionDiagnostic {
        raw_beam,
        producer: diagnostic_producer(
            diagnostics.comparison_artifact(),
            object_module.isa(),
            CpuProfile::Baseline,
            true,
        ),
        comparison_artifact: Some(diagnostics.comparison.clone()),
        backend: NativeDiagnosticBackend::Cranelift,
        product: NativeDiagnosticProduct::StaticArtifact(key.digest()),
        entry_label: selected.entry_label(),
        navigation: diagnostic_navigation(module, function),
        phase: rejection.phase,
        reason: rejection.reason,
        detail: rejection.detail.clone(),
        source: rejection.source,
    });
    diagnostics
        .push_record(record)
        .map_err(ArtifactObjectError::Lowering)
}

/// Construct the exact persistent key accepted by the static Cranelift
/// emitter for one runtime identity.
///
/// This keeps backend version and lowering-policy dimensions with the backend
/// that owns them. Assembly supplies only the raw module identity and the
/// exact runtime provenance against which the object is compiled.
///
/// # Errors
///
/// Returns [`PersistentArtifactError`] when `source` is synthetic and has no
/// canonical BEAM byte identity.
pub fn static_artifact_key(
    source: dreamvm_ir::BeamSourceIdentity,
    runtime: RuntimeIdentity,
) -> Result<PersistentArtifactKey, PersistentArtifactError> {
    PersistentArtifactKey::try_new(source, current_static_artifact_dimensions(runtime))
}

fn static_external_call_rejection(
    module: &DreamModule,
    instructions: &[Instruction],
    start: usize,
) -> Option<StaticEntryRejection> {
    instructions
        .iter()
        .enumerate()
        .find_map(|(index, instruction)| match instruction {
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. }
                if !is_static_append_call_ext(module, instruction)
                    && !is_never_returning_error_call(module, instruction) =>
            {
                Some(StaticEntryRejection {
                    phase: NativeRejectionPhase::Admission,
                    reason: NativeRejectionReason::UnsupportedOpcode,
                    detail: format!(
                        "external call to {}:{}/{} is outside static artifact admission",
                        module
                            .atom(dest.module)
                            .map(Atom::as_str)
                            .unwrap_or("<foreign-module-locus>"),
                        module
                            .atom(dest.function)
                            .map(Atom::as_str)
                            .unwrap_or("<foreign-function-locus>"),
                        dest.arity
                    ),
                    source: Some(NativeSourceLocation::BeamInstruction {
                        offset: (start + index) as u64,
                    }),
                    dependency_entry_label: None,
                })
            }
            _ => None,
        })
}

fn admission_rejection(
    detail: &'static str,
    source: Option<NativeSourceLocation>,
) -> StaticEntryRejection {
    let reason = match detail {
        "Call-inline-budget" => NativeRejectionReason::ResourceLimit,
        "Call-unresolved-callee"
        | "Call-recursive-inline"
        | "CallOnly"
        | "CallOnly-unresolved-callee"
        | "CallOnly-arity-mismatch"
        | "CallOnly-recursive-tail" => NativeRejectionReason::UnsupportedShape,
        _ => NativeRejectionReason::UnsupportedOpcode,
    };
    StaticEntryRejection {
        phase: NativeRejectionPhase::Admission,
        reason,
        detail: detail.to_owned(),
        source,
        dependency_entry_label: None,
    }
}

fn planning_rejection(
    detail: impl Into<String>,
    dependency_entry_label: Option<u32>,
) -> StaticEntryRejection {
    StaticEntryRejection {
        phase: NativeRejectionPhase::Planning,
        reason: NativeRejectionReason::UnsupportedShape,
        detail: detail.into(),
        source: None,
        dependency_entry_label,
    }
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
struct ArtifactModulePlanner<'a> {
    module: &'a DreamModule,
    artifact: ArtifactKeyDigest,
    bif_table: &'a BifTable,
    definitions: BTreeMap<NativeFunctionIdentity, ArtifactDefinitionPlan>,
    rejected_entries: BTreeSet<u32>,
    rejection_provenance: BTreeMap<u32, StaticEntryRejection>,
    visiting_entries: BTreeSet<u32>,
    catalog_identities: BTreeMap<u32, NativeFunctionIdentity>,
}

#[cfg_attr(not(test), allow(dead_code))] // Object emission activates this private AOT pipeline.
impl ArtifactModulePlanner<'_> {
    fn plan_entry(&mut self, entry_label: u32) -> Option<NativeFunctionIdentity> {
        if self.rejected_entries.contains(&entry_label) {
            return None;
        }
        if let Some(identity) = self.catalog_identities.get(&entry_label) {
            return Some(*identity);
        }
        if !self.visiting_entries.insert(entry_label) {
            return None;
        }

        let Some(function) = self
            .module
            .functions
            .iter()
            .find(|function| function.entry.0 == entry_label)
            .cloned()
        else {
            self.reject(
                entry_label,
                planning_rejection(
                    format!(
                        "local entry label {entry_label} does not resolve to a source function"
                    ),
                    None,
                ),
            );
            return None;
        };

        let (start, end) = function_instruction_range(self.module, &function);
        let instrs = &self.module.instructions[start..end];
        if let Some(plan) = list_filter_rem_ne_zero_plan(&function, instrs, self.bif_table) {
            let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
            self.insert_definition(
                identity,
                true,
                Vec::new(),
                ArtifactEmissionRecipe::ListFilterRemNeZero {
                    entry_label: function.entry.0,
                    cost_pack: plan.cost_pack,
                },
            );
            self.catalog_identities.insert(function.entry.0, identity);
        } else if let Some(mut members) = recursion_scc(self.module, &function, self.bif_table) {
            members.sort_by_key(|member| member.func_ir.entry.0);
            self.plan_scc(&members);
        } else {
            self.plan_ordinary(&function);
        }
        self.visiting_entries.remove(&entry_label);
        self.catalog_identities.get(&entry_label).copied()
    }

    fn plan_ordinary(&mut self, function: &FunctionIr) {
        let (start, end) = function_instruction_range(self.module, function);
        let instrs = &self.module.instructions[start..end];
        if let Some(rejection) = static_external_call_rejection(self.module, instrs, start) {
            self.reject(function.entry.0, rejection);
            return;
        }

        let label_map: HashMap<u32, &FunctionIr> = self
            .module
            .functions
            .iter()
            .map(|candidate| (candidate.entry.0, candidate))
            .collect();
        let fully_inlinable = {
            let mut stack = vec![(function.name, function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &HashSet::new(),
                false,
                false,
                self.bif_table,
            )
            .is_ok()
        };

        let mut local_labels = Vec::new();
        if !fully_inlinable {
            let native = match plan_native_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            ) {
                Ok(native) => native,
                Err(detail) => {
                    self.reject(function.entry.0, admission_rejection(detail, None));
                    return;
                }
            };
            let tails = plan_tail_targets(
                self.module,
                &label_map,
                instrs,
                (&function.name, function.arity),
                function.entry.0,
                NativeLoweringPolicy::ARTIFACT,
                self.bif_table,
            );
            let targets: HashSet<u32> = native.union(&tails).copied().collect();
            let mut stack = vec![(function.name, function.arity)];
            let mut budget = NativeLoweringPolicy::ARTIFACT.inline_budget;
            if let Err(detail) = region_inlinable(
                self.module,
                &label_map,
                instrs,
                &mut stack,
                &mut budget,
                &targets,
                false,
                false,
                self.bif_table,
            ) {
                self.reject(function.entry.0, admission_rejection(detail, None));
                return;
            }
            local_labels = ordered_local_targets(instrs, &targets);
        }

        let mut local_contexts = Vec::with_capacity(local_labels.len());
        for callee in local_labels {
            let Some(identity) = self.plan_entry(callee) else {
                self.reject(
                    function.entry.0,
                    planning_rejection(
                        format!("required local entry label {callee} was rejected"),
                        Some(callee),
                    ),
                );
                return;
            };
            local_contexts.push(identity);
        }
        let identity = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
        self.insert_definition(
            identity,
            true,
            local_contexts,
            ArtifactEmissionRecipe::Ordinary {
                entry_label: function.entry.0,
            },
        );
        self.catalog_identities.insert(function.entry.0, identity);
    }

    fn plan_scc(&mut self, members: &[SccMember]) {
        let member_entries: Vec<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        debug_assert!(
            member_entries.windows(2).all(|pair| pair[0] < pair[1]),
            "artifact SCC recipes require canonical member order"
        );
        let member_labels: BTreeSet<u32> = members
            .iter()
            .map(|member| member.func_ir.entry.0)
            .collect();
        // This mirrors `plan_recursion_call_outs`: only a nonmember `Call`
        // can be a single-shot call-out. `recursion_admit` rejects every
        // nonmember `CallOnly`, so no tail-call edge class reaches this plan.
        let callout_labels: BTreeSet<u32> = members
            .iter()
            .flat_map(|member| {
                let (start, end) = function_instruction_range(self.module, &member.func_ir);
                self.module.instructions[start..end]
                    .iter()
                    .filter_map(|instruction| match instruction {
                        Instruction::Call { label, .. } if !member_labels.contains(&label.0) => {
                            Some(label.0)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let mut callouts = Vec::with_capacity(callout_labels.len());
        for &callout in &callout_labels {
            let Some(callee) = self
                .module
                .functions
                .iter()
                .find(|function| function.entry.0 == callout)
            else {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("recursion call-out label {callout} does not resolve"),
                            Some(callout),
                        ),
                    );
                }
                return;
            };
            if !self.recursion_callout_is_single_shot(callee) {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("recursion call-out label {callout} is not single-shot"),
                            Some(callout),
                        ),
                    );
                }
                return;
            }
            let Some(identity) = self.plan_entry(callout) else {
                for &member in &member_labels {
                    self.reject(
                        member,
                        planning_rejection(
                            format!("required recursion call-out label {callout} was rejected"),
                            Some(callout),
                        ),
                    );
                }
                return;
            };
            callouts.push(identity);
        }

        let tail_return_calls = members.iter().all(|member| member.cache_guarded_x_operands);
        if tail_return_calls && fused_tail_cycle_admitted(self.module, members) {
            for member in members {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                // Fused-tail member jumps select another label inside the
                // same emitted definition context. Only nonmember call-outs
                // consume local-context ordinals.
                self.insert_definition(
                    identity,
                    true,
                    callouts.clone(),
                    ArtifactEmissionRecipe::FusedTail {
                        members: member_entries.clone(),
                        selected_entry: member.func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            }
        } else if !tail_return_calls && fused_non_tail_scc_admitted(self.module, members) {
            if members.len() == 1 {
                let identity = NativeFunctionIdentity::new(
                    members[0].func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                self.insert_definition(
                    identity,
                    true,
                    callouts,
                    ArtifactEmissionRecipe::FusedCall {
                        members: member_entries,
                        selected_entry: members[0].func_ir.entry.0,
                    },
                );
                self.catalog_identities
                    .insert(identity.entry_label(), identity);
            } else {
                let body = canonical_fused_body_identity(members);
                self.insert_definition(
                    body,
                    false,
                    callouts,
                    ArtifactEmissionRecipe::FusedSharedBody {
                        members: member_entries,
                    },
                );
                for member in members {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::FusedEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::FusedEntryWrapper {
                            entry_label: member.func_ir.entry.0,
                            body,
                        },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        } else {
            let body_role = if tail_return_calls {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            let member_bodies: Vec<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, body_role))
                .collect();
            let mut contexts = callouts;
            contexts.extend(member_bodies.iter().copied());
            for body in &member_bodies {
                self.insert_definition(
                    *body,
                    !tail_return_calls,
                    contexts.clone(),
                    ArtifactEmissionRecipe::RecursionBody {
                        members: member_entries.clone(),
                        selected_entry: body.entry_label(),
                        calling_convention: if tail_return_calls {
                            ArtifactCallConvention::Tail
                        } else {
                            ArtifactCallConvention::Standard
                        },
                    },
                );
                if !tail_return_calls {
                    self.catalog_identities.insert(body.entry_label(), *body);
                }
            }
            if tail_return_calls {
                for (member, body) in members.iter().zip(member_bodies) {
                    let entry = NativeFunctionIdentity::new(
                        member.func_ir.entry.0,
                        NativeFunctionRole::TailEntry,
                    );
                    self.insert_definition(
                        entry,
                        true,
                        vec![body],
                        ArtifactEmissionRecipe::TailEntryWrapper { body },
                    );
                    self.catalog_identities.insert(entry.entry_label(), entry);
                }
            }
        }

        for &member in &member_labels {
            self.visiting_entries.remove(&member);
        }
    }

    /// Static counterpart of the live JIT's post-compile
    /// `callee_is_single_shot` check. Artifact planning has no executable owner
    /// to inspect, so it applies the same shape constraints before closing a
    /// recursion call-out into the graph.
    fn recursion_callout_is_single_shot(&self, callee: &FunctionIr) -> bool {
        let (start, end) = function_instruction_range(self.module, callee);
        let instrs = &self.module.instructions[start..end];
        if list_filter_rem_ne_zero_plan(callee, instrs, self.bif_table).is_some() {
            return true;
        }
        if instrs.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            )
        }) {
            return false;
        }
        recursion_scc(self.module, callee, self.bif_table).is_none()
            && !has_self_tail_backedge(self.module, callee)
    }

    fn insert_definition(
        &mut self,
        identity: NativeFunctionIdentity,
        catalog_entry: bool,
        local_contexts: Vec<NativeFunctionIdentity>,
        recipe: ArtifactEmissionRecipe,
    ) {
        let definition = ArtifactDefinitionPlan {
            identity,
            symbol: NativeSymbolNamespace(self.artifact).function_name(identity),
            catalog_entry,
            local_contexts,
            recipe,
        };
        if let Some(existing) = self.definitions.get(&identity) {
            assert_eq!(
                existing, &definition,
                "one artifact identity must have one canonical definition"
            );
        } else {
            self.definitions.insert(identity, definition);
        }
    }

    fn reject(&mut self, entry_label: u32, rejection: StaticEntryRejection) {
        self.rejected_entries.insert(entry_label);
        self.rejection_provenance
            .entry(entry_label)
            .or_insert(rejection);
        self.visiting_entries.remove(&entry_label);
    }

    fn validate_contexts(&self) {
        let catalog: BTreeSet<_> = self.catalog_identities.values().copied().collect();
        for definition in self.definitions.values() {
            for context in &definition.local_contexts {
                let target = self
                    .definitions
                    .get(context)
                    .expect("every local context identity must name a closed definition");
                if catalog.contains(context) {
                    assert!(
                        target.catalog_entry,
                        "resolved BEAM callee contexts must name catalog entries"
                    );
                }
            }
        }
    }
}

fn ordered_local_targets(instrs: &[Instruction], targets: &HashSet<u32>) -> Vec<u32> {
    let mut ordered = Vec::with_capacity(targets.len());
    for instruction in instrs {
        let label = match instruction {
            Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
            _ => continue,
        };
        if targets.contains(&label) && !ordered.contains(&label) {
            ordered.push(label);
        }
    }
    let mut missing: Vec<u32> = targets
        .iter()
        .copied()
        .filter(|label| !ordered.contains(label))
        .collect();
    missing.sort_unstable();
    ordered.extend(missing);
    ordered
}

// ---------------------------------------------------------------------------
// Instruction range for a function
// ---------------------------------------------------------------------------

fn function_instruction_range(module: &DreamModule, func_ir: &FunctionIr) -> (usize, usize) {
    let entry_ip = *module.label_offsets.get(&func_ir.entry).unwrap_or(&0);

    // `func_ir.entry` is the label immediately *after* this function's own
    // `FuncInfo` (DREAM IR contract -- see `dreamvm-ir::lower`). The scan
    // therefore starts past the current function's prologue, so the FIRST
    // `FuncInfo` it encounters is the NEXT function's prologue: that is where
    // this function's slice ends. Waiting for a second `FuncInfo` would swallow
    // the entire next function and let its opcodes leak into this function's
    // unsupported-opcode pre-scan (misclassifying a JIT-safe leaf as
    // interpreter-only based on a sibling's instructions).
    let end_ip = {
        let mut end = module.instructions.len();
        for ip in entry_ip..module.instructions.len() {
            if let Instruction::FuncInfo { .. } = &module.instructions[ip] {
                end = ip;
                // Back up past the next function's preceding info-label, if any,
                // so it is not pulled into this function's slice.
                if ip > 0 && matches!(&module.instructions[ip - 1], Instruction::Label { .. }) {
                    end = ip - 1;
                }
                break;
            }
        }
        end
    };

    (entry_ip, end_ip)
}

// ---------------------------------------------------------------------------
// The 5-arg shim signature
// ---------------------------------------------------------------------------

fn helper_sig(m: &impl Module) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    for _ in 0..5 {
        sig.params.push(AbiParam::new(I64));
    }
    sig.returns.push(AbiParam::new(I64));
    sig
}

fn main_sig(m: &impl Module, call_conv: Option<CallConv>) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    if let Some(call_conv) = call_conv {
        sig.call_conv = call_conv;
    }
    sig.params.push(AbiParam::new(I64)); // frame_ptr
    sig.params.push(AbiParam::new(I64)); // ctx_ptr
    sig.returns.push(AbiParam::new(I64)); // status
    sig
}

// ---------------------------------------------------------------------------
// Compiler state
// ---------------------------------------------------------------------------

struct State {
    materials: MaterializationStore,
    /// Label-target Cranelift blocks, keyed by `(inline_instance_id, label_n)`.
    ///
    /// Raw label numbers are unique per module, but S3a inter-function inlining
    /// (see `docs/perf/experiments/jit-s3-inter-function-inlining.md`) can splice
    /// the SAME callee twice into one region, so its labels appear twice and must
    /// map to DISTINCT blocks. Namespacing by a per-splice instance id keeps the
    /// head (id 0) and each inlined body on disjoint blocks. A plain leaf compile
    /// only ever uses instance id 0.
    label_blocks: HashMap<(u32, u32), Block>,
    native_recursion_sites: Vec<LegacyRecursionSite>,
    /// When true, continuation stack base/cap SSA Variables are active
    /// (multi-member SCC only -- avoids register pressure on single-function
    /// recursion like fib where the tighter body makes extra live registers
    /// costly).
    use_cont_vars: bool,
    cont_stack_var: Variable,
}

impl State {
    fn new() -> Self {
        Self {
            materials: MaterializationStore::default(),
            label_blocks: HashMap::new(),
            native_recursion_sites: Vec::new(),
            use_cont_vars: false,
            cont_stack_var: Variable::from_u32(0),
        }
    }

    fn pin_literal(&mut self, t: Term) -> MaterialRef {
        self.materials.pin_literal(t)
    }

    /// Pin one portable module value without snapshotting compound image data.
    fn pin_module_value(
        &mut self,
        module: &DreamModule,
        value: &ModuleValue,
    ) -> Result<MaterialRef, JitError> {
        match value {
            ModuleValue::Image(index) => {
                if module
                    .literal_image
                    .indices()
                    .any(|candidate| candidate == *index)
                {
                    Ok(self.materials.pin_module_value(*value))
                } else {
                    Err(JitError::MaterialBinding(
                        MaterialBindingError::ForeignCoordinate,
                    ))
                }
            }
            _ => Ok(self.pin_literal(inline_module_value(module, value)?)),
        }
    }

    fn pin_cases(&mut self, cases: Vec<(Term, u32)>) -> MaterialRef {
        self.materials.pin_cases(cases)
    }

    fn pin_module_cases(
        &mut self,
        module: &DreamModule,
        cases: Vec<(ModuleValue, u32)>,
    ) -> Result<MaterialRef, JitError> {
        for (value, _) in &cases {
            match value {
                ModuleValue::Atom(index) => {
                    if module.atom(*index).is_none() {
                        return Err(JitError::ForeignAtomLocus);
                    }
                }
                ModuleValue::Image(index) => {
                    if !module
                        .literal_image
                        .indices()
                        .any(|candidate| candidate == *index)
                    {
                        return Err(JitError::MaterialBinding(
                            MaterialBindingError::ForeignCoordinate,
                        ));
                    }
                }
                ModuleValue::Small(_) | ModuleValue::Nil => {}
            }
        }
        Ok(self.materials.pin_module_cases(cases))
    }

    /// Retain a typed `put_tuple` element-encoding slice and return its material
    /// ordinal. Literal elements remain typed references until the exact code
    /// binding projects the complete runtime encoding.
    fn pin_encodings(&mut self, encs: Vec<MaterialOperand>) -> MaterialRef {
        self.materials.pin_encodings(encs)
    }

    /// Retain a `bs_match` command list and return its material ordinal and
    /// length. The exact code binding owns the cloned list so `shim_bs_match`
    /// can read its runtime projection after the source module is purged.
    fn pin_bs_commands(&mut self, commands: Vec<BsMatchCommand>) -> (MaterialRef, u64) {
        let (material, len) = self.materials.pin_bs_commands(commands);
        (material, len as u64)
    }
}

/// Project only the process-independent scalar subset used by JIT materials.
/// Compound image values stay as portable coordinates until publication.
fn inline_module_value(module: &DreamModule, value: &ModuleValue) -> Result<Term, JitError> {
    Ok(match value {
        ModuleValue::Small(value) => Term::int(*value),
        ModuleValue::Atom(atom) => Term::atom(
            module
                .atom(*atom)
                .ok_or(JitError::ForeignAtomLocus)?
                .clone(),
        ),
        ModuleValue::Nil => Term::nil(),
        ModuleValue::Image(_) => {
            return Err(JitError::MaterialBinding(
                MaterialBindingError::ResidentAuthorityUnavailable,
            ));
        }
    })
}

/// LIT_FLAG: high bit set means the u64 is a pointer to a `Term`.
const LIT_FLAG: u64 = MATERIAL_LITERAL_FLAG;
const Y_REG_FLAG: u64 = 1 << 62;

fn load_material_address(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    material: MaterialRef,
) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_MATERIALS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(material.ordinal() * std::mem::size_of::<usize>())
            .expect("material table offset fits Cranelift's i32 displacement"),
    )
}

fn load_local_context(builder: &mut FunctionBuilder<'_>, ctx_ptr: Value, ordinal: usize) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_LOCAL_CONTEXTS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(ordinal * std::mem::size_of::<usize>())
            .expect("local context table offset fits Cranelift's i32 displacement"),
    )
}

/// Per-field Y-destination flag for the `get_list` packed `(hd << 32) | tl`
/// encoding. The top bit of each 32-bit field marks a Y-register destination;
/// the low 31 bits are the index. Kept in sync with the shim-side constant of
/// the same name. Only recursion mode emits Y destinations (the saved-head cons
/// pattern); the leaf path emits X destinations, leaving the flag clear.
const GETLIST_DST_Y_FLAG: u32 = 1 << 31;

/// Encode one `get_list` destination register into a 32-bit packed field.
fn encode_get_list_dst(dst: Register) -> u32 {
    match dst {
        Register::X(i) => u32::from(i),
        Register::Y(i) => u32::from(i) | GETLIST_DST_Y_FLAG,
    }
}

/// S3a inline budget: the maximum total IR-instruction count that may be spliced
/// into one region (the head plus the transitive closure of its inlined callees).
/// Bounds code size and Cranelift compile time; a region that would exceed it is
/// rejected whole and the head stays interpreter-only. See
/// `docs/perf/experiments/jit-s3-inter-function-inlining.md` (Q1).
const S3_INLINE_BUDGET: usize = 256;

/// Compile-time choices that can change the native definition graph.
///
/// The live JIT keeps its benchmark-only environment controls. Persistent
/// artifacts use [`Self::ARTIFACT`], whose values are fixed inputs to the
/// versioned lowering/admission policy rather than ambient process state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeLoweringPolicy {
    inline_budget: usize,
    force_inline_only: bool,
}

impl NativeLoweringPolicy {
    const ARTIFACT: Self = Self {
        inline_budget: S3_INLINE_BUDGET,
        force_inline_only: false,
    };

    fn jit() -> Self {
        Self {
            inline_budget: s3_inline_budget(),
            force_inline_only: force_inline_only(),
        }
    }
}

/// The effective inline budget, overridable via `DREAM_JIT_BUDGET` for the S3d
/// budget-bump A/B (comparing "raise the budget so S3a inlines the repeated head"
/// against the native JIT->JIT call). Read once. NOT a production knob -- it
/// exists so the perf lab can measure the inline-N-copies stopgap at realistic
/// head sizes without a recompile; unset it falls back to `S3_INLINE_BUDGET`.
fn s3_inline_budget() -> usize {
    use std::sync::OnceLock;
    static BUDGET: OnceLock<usize> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        std::env::var("DREAM_JIT_BUDGET")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(S3_INLINE_BUDGET)
    })
}

/// When `DREAM_JIT_FORCE_INLINE` is set, `plan_native_targets` returns no native
/// targets, forcing every eligible callee onto the S3a inline path. Read once.
/// Bench-only (the budget-bump baseline leg of the S3d A/B), not a production
/// knob -- it lets the lab measure inline-N-copies vs native-call on the same
/// module by toggling an env var instead of recompiling.
fn force_inline_only() -> bool {
    use std::sync::OnceLock;
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| std::env::var_os("DREAM_JIT_FORCE_INLINE").is_some())
}

// ---------------------------------------------------------------------------
// Scratch X-register slot allocation
//
// The high end of the X-register array (X_REG_COUNT = 1024) is reserved for
// internal JIT temporaries. Normal BEAM code never generates X-register
// references above ~255; these slots are invisible to user bytecode.
//
// Allocated slots:
//   1008..=1017 -- BIF Y-dst per-call-site scratch (BIF_Y_SCRATCH_BASE, 10 slots)
//   1019        -- Swap X<->X temp
//   1021        -- materialize_two second literal
//   1022        -- materialize_two/one first literal; emit_move Y->Y second step
//   1023        -- emit_move Y->Y scratch
//
// Slot 1020 was previously shared by all Bif2/GcBif2/Bif1/GcBif1 Y-dst
// operations. Using a per-call-site counter (A.10 fix) eliminates any
// possibility of two consecutive BIF-with-Y-dst instructions aliasing the
// same scratch slot -- e.g. if a future pass reads X[scratch] between the
// shim call and the copy-to-Y, or if the fail-label path observes a stale
// value from a prior BIF.
const BIF_Y_SCRATCH_BASE: usize = 1008;
const BIF_Y_SCRATCH_SLOTS: usize = 10; // 1008..=1017
const JIT_SMALL_INT_SELECT_MAX_CASES: usize = DreamModule::SELECT_VAL_INDEX_MIN_CASES - 1;

/// Encode an operand for the comparison shims.
///
/// X-register: just the index as u64.
/// Literal: a typed material reference; codegen loads its runtime address from
/// the exact `CodeCtx` and applies `LIT_FLAG` at execution time.
/// Y-register: not supported at Tier 1 -- the pre-scan (`unsupported_name`)
/// must reject any instruction with a Y-register comparison operand before
/// this function is called. Callers must ensure Y-register operands are caught
/// in the pre-scan; this is checked by the `has_y_operand` predicate.
fn encode_cmp_operand(
    state: &mut State,
    module: &DreamModule,
    op: &Operand,
) -> Result<MaterialOperand, JitError> {
    Ok(match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(_)) => {
            // Pre-scan invariant violated: Y-register in comparison operand.
            // This branch is dead in correct compilations. Return a sentinel
            // that encodes a nil literal so codegen is well-formed even if
            // somehow reached; the function should have been rejected earlier.
            MaterialOperand::literal(state.pin_literal(Term::nil()))
        }
        Operand::Literal(value) => MaterialOperand::literal(state.pin_module_value(module, value)?),
    })
}

fn encode_process_operand(
    state: &mut State,
    module: &DreamModule,
    op: &Operand,
) -> Result<MaterialOperand, JitError> {
    Ok(match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(i)) => MaterialOperand::immediate(Y_REG_FLAG | u64::from(*i)),
        Operand::Literal(value) => MaterialOperand::literal(state.pin_module_value(module, value)?),
    })
}

fn emit_material_operand(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    operand: MaterialOperand,
) -> Value {
    match operand {
        MaterialOperand::Immediate(value) => builder.ins().iconst(I64, value as i64),
        MaterialOperand::Literal(material) => {
            let address = load_material_address(builder, ctx_ptr, material);
            builder.ins().bor_imm(address, LIT_FLAG as i64)
        }
    }
}

/// Encode a destination register into the operand encoding the shims decode:
/// an X-register is its raw index, a Y-register carries [`Y_REG_FLAG`]. Used for
/// the `bs_start_match` context destination (X or Y).
fn encode_register(reg: Register) -> u64 {
    match reg {
        Register::X(i) => u64::from(i),
        Register::Y(i) => Y_REG_FLAG | u64::from(i),
    }
}

/// The destination register a `bs_match` command extracts into, if any. The
/// `ensure_*`/`=:=`/`skip` commands bind nothing; the extract commands
/// (integer/binary/get_tail/utf8/16/32) each write one register.
fn bs_command_dst(cmd: &BsMatchCommand) -> Option<Register> {
    match cmd {
        BsMatchCommand::Integer { dst, .. }
        | BsMatchCommand::Binary { dst, .. }
        | BsMatchCommand::GetTail { dst, .. }
        | BsMatchCommand::Utf8 { dst, .. }
        | BsMatchCommand::Utf16 { dst, .. }
        | BsMatchCommand::Utf32 { dst, .. } => Some(*dst),
        BsMatchCommand::NeverMatches
        | BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Main compiler entry
// ---------------------------------------------------------------------------

/// S3b self-tail loop parameters threaded through `emit_instrs`: a `CallOnly` in
/// the HEAD instance (`inst_id == 0`) whose target `label` + `arity` match the head
/// is lowered as a native backedge with a per-iteration reduction check, instead of
/// being rejected. Increment 1 covers self-tail recursion only.
#[derive(Clone, Copy)]
struct SelfLoop {
    /// The head's entry label -- the backedge target (block key `(0, label)`).
    label: u32,
    /// The head's arity; the `CallOnly` must match it to be a valid self-tail.
    arity: u32,
    /// The block that stores the spent budget and returns `JITFRAME_YIELD`.
    yield_block: Block,
}

/// Recursion-mode parameters (Shape-1 non-tail recursion) threaded through
/// `emit_instrs`. Present (`Some`) only when the head participates in a local
/// recursion SCC (increment 1's depth-1 self-`Call` is the `|S|=1` special
/// case); then the region is compiled with UNWIND-to-interpreter semantics
/// instead of the leaf deopt-re-run: every potential deopt spills the live
/// activation frame and returns [`JITFRAME_UNWIND`], and each native
/// member-call charges reductions + propagates a callee unwind. See
/// `docs/perf/experiments/jit-recursion-deopt.md`.
#[derive(Clone)]
struct RecursionCtx {
    /// Every SCC member's entry label -> (its `FuncId`, its arity). A `Call`
    /// whose target is a member lowers to a native call to that member's
    /// `FuncId` (self-recursion is the singleton-map case). Batch-compiled: all
    /// members' `FuncId`s are declared before any body is defined, so a
    /// cross-member call resolves. `Arc` so each member's context shares the one
    /// map (cheap clone; the map is built once per SCC).
    members: Arc<HashMap<u32, (FuncId, u32, usize)>>,
    /// Module-level ip of the FIRST instruction in THIS member's slice, so a
    /// slice-relative index `i` maps to the module-level resume ip `base_ip + i`.
    /// Per-member (each member's slice starts at a different module ip).
    base_ip: usize,
    /// True for a multi-function tail-call cycle. These members repeatedly enter
    /// with the same fixnum accumulator shape, so guarded X operands are worth
    /// caching in the segment lattice until the next member edge flush.
    cache_guarded_x_operands: bool,
    /// True when this recursion body is an internal `tail` calling-convention
    /// function. Member `CallOnly` edges can then lower to Cranelift
    /// `return_call`, while a normal-ABI wrapper remains the public JIT entry.
    tail_return_calls: bool,
    /// Member entry labels for a fused multi-function tail cycle. When present,
    /// a member `CallOnly` to one of these labels lowers to a checked in-function
    /// jump instead of a native member call.
    fused_tail_labels: Arc<HashSet<u32>>,
    /// Member entry labels for a fused NON-tail recursion SCC. When present, a
    /// member `Call` pushes a continuation ID into `JitFrame.cont_stack` and
    /// jumps to the callee label inside this native body. `Return` pops and
    /// dispatches to the saved continuation block.
    fused_call_labels: Arc<HashSet<u32>>,
    /// Public entry labels carried by a shared fused NON-tail SCC body. Public
    /// wrappers store one label in `JitFrame.entry_label`; the shared body
    /// dispatches to that member before running the concatenated SCC graph.
    fused_entry_labels: Arc<Vec<u32>>,
    /// True for the admitted arity-1 fixnum non-tail SCC shape where the hot
    /// recursive state is carried as raw i64 block parameters and continuation
    /// payloads. Shape misses bail back to the interpreter; budget unwinds
    /// materialize the current raw state before spilling.
    typed_hot_state: bool,
}

#[derive(Clone, Copy)]
struct ContinuationSite {
    id: i64,
    block: Block,
    resume_ip: i64,
    y_len: i64,
}

#[derive(Clone, Copy)]
enum UnwindMaterialization {
    Boxed,
    RawTailArgs { arity: usize, carries_fcalls: bool },
    TypedCurrent,
}

#[derive(Clone, Copy)]
struct PendingUnwindBlock {
    block: Block,
    resume_ip: i64,
    y_len: i64,
    /// Cost charged before an instruction took this no-progress miss edge.
    /// The interpreter resumes at that instruction and owns its charge.
    replay_cost: i32,
    materialization: UnwindMaterialization,
}

#[derive(Clone, Copy)]
struct PendingNativeYieldBlock {
    block: Block,
    fallback_block: Block,
    target_label: i64,
    cont_id: i64,
    resume_ip: i64,
    y_len: i64,
}

#[derive(Clone, Copy)]
struct PendingProcessExitBlock {
    block: Block,
    resume_ip: i64,
    y_len: i64,
    step: ProcessExitStep,
}

/// One inlined caller that must be rebuilt if a nested heap reservation exits
/// the native region. Ordered outermost to innermost while emitting code; the
/// unwind path spills it in reverse order after the current activation.
#[derive(Clone, Copy)]
struct InlineUnwindFrame {
    resume_ip: usize,
    y_len: usize,
}

#[derive(Clone, Copy)]
enum ProcessExitStep {
    Continue,
    Wait,
}

/// Cross-module `CallExt`/`CallExtOnly` native-lowering context (P1/P2).
///
/// Threaded through `emit_body` -> `emit_instrs` so the `CallExt`/`CallExtOnly`
/// arms can lower a cross-module call to a `call_indirect` through the target's
/// persistent dispatch slot, guarded by the code-load epoch. `epoch0` is the
/// code-load epoch snapshotted at compile time. Empty (`Default`) for every
/// non-cross-module region: a leaf / S3a-inline / S3d-native / recursion body
/// contains no `CallExt`, so the arms never fire.
#[derive(Default)]
struct ExtCallCtx {
    raw_fixnum: HashMap<DispatchKey, ExtRawFixnumOp>,
    /// Gate-2 dispatch-slot resolution: a plain ext target's persistent
    /// dispatch slot. The `Arc` keeps each slot nameable during emission; the
    /// slot's LIFETIME guarantee comes from the `DispatchTable`, which never
    /// removes slots (see `crate::dispatch`).
    /// Slot keys in deterministic first-IR-encounter order. Generated code uses
    /// the index in this vector, never `HashMap` iteration order.
    slot_order: Vec<DispatchKey>,
    epoch0: u64,
}

impl ExtCallCtx {
    fn slot_ordinal(&self, key: &DispatchKey) -> Option<usize> {
        self.slot_order
            .iter()
            .position(|candidate| candidate == key)
    }


}

/// Byte offset of `JitFrame.fcalls`, for the S3b backedge reduction check to
/// load/store it directly from generated code (no per-iteration shim call).
/// `#[repr(C)]` makes the layout stable; `offset_of!` keeps this honest if a field
/// is ever reordered.
const FCALLS_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, fcalls) as i32;
const CONT_STACK_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_stack) as i32;
const CONT_LEN_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_len) as i32;
const CONT_CAP_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_cap) as i32;
const ENTRY_LABEL_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, entry_label) as i32;
const NATIVE_YIELD_ALLOWED_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_yield_allowed) as i32;
const NATIVE_RESUME_LABEL_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_label) as i32;
const NATIVE_RESUME_CONT_ID_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_cont_id) as i32;
const NATIVE_RESUME_X0_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_x0) as i32;
const NATIVE_RESUME_Y0_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y0) as i32;
const NATIVE_RESUME_Y_LEN_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y_len) as i32;
const NATIVE_RESUME_IP_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_ip) as i32;

/// Emit `frame.fcalls -= cost` into the CURRENT Cranelift block -- the #207
/// CFG-aware per-block reduction charge. Called once per emitted instruction
/// (into the block that executes it) so the total charged over any executed path
/// equals the interpreter's per-dispatch `StandardCost` charge on that same path.
/// A `cost == 0` op (guard / comparison / `Deallocate` / `LoopRec`) emits NO
/// arithmetic, so a guard-heavy block stays free of reduction bookkeeping. The
/// load/store is an `i32` at `FCALLS_OFFSET` (the same access the S3b backedge and
/// the former entry-charge used); `MemFlagsData::trusted()` because the frame pointer
/// is always valid for the native call's duration.
fn charge_reductions(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cost: i32,
) {
    if cost == 0 {
        return;
    }
    let fc = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
    let fc2 = builder.ins().iadd_imm(fc, i64::from(-cost));
    builder
        .ins()
        .store(MemFlagsData::trusted(), fc2, frame_ptr, FCALLS_OFFSET);
}

struct HotBudget {
    fcalls: Option<Value>,
    pending: i32,
}

impl HotBudget {
    fn new(fcalls: Option<Value>) -> Self {
        Self { fcalls, pending: 0 }
    }

    fn charge(&mut self, cost: i32) {
        if cost != 0 {
            self.pending += cost;
        }
    }

    fn value(&mut self, builder: &mut FunctionBuilder<'_>) -> Value {
        self.flush(builder);
        self.fcalls.expect("hot-state edge must carry raw fcalls")
    }

    fn set(&mut self, fcalls: Option<Value>) {
        self.fcalls = fcalls;
        self.pending = 0;
    }

    fn flush(&mut self, builder: &mut FunctionBuilder<'_>) {
        if self.pending == 0 {
            return;
        }
        let fc = self.fcalls.expect("hot-state block must carry raw fcalls");
        self.fcalls = Some(builder.ins().iadd_imm(fc, i64::from(-self.pending)));
        self.pending = 0;
    }
}

fn typed_hot_cont_len_value(
    cont_len: Option<cranelift_codegen::ir::Value>,
) -> cranelift_codegen::ir::Value {
    cont_len.expect("typed hot-state edge must carry raw continuation length")
}

fn emit_store_fcalls(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
) {
    builder
        .ins()
        .store(MemFlagsData::trusted(), fcalls, frame_ptr, FCALLS_OFFSET);
}

fn emit_store_typed_cont_len(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    builder.ins().store(
        MemFlagsData::trusted(),
        cont_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

fn pack_resume_and_len(resume_ip: i64, len: i64) -> i64 {
    debug_assert!(resume_ip >= 0);
    debug_assert!(len >= 0);
    (((resume_ip as u64) << 32) | (len as u64 & 0xffff_ffff)) as i64
}

fn process_source_ip(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(idx)
}

fn source_ip_after(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| process_source_ip(source_ips, idx) + 1)
}

fn process_y_len(y_depth: &[usize], idx: usize) -> usize {
    y_depth.get(idx).copied().unwrap_or(0)
}

fn push_process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    resume_ip: usize,
    y_len: usize,
    step: ProcessExitStep,
) -> Block {
    let block = builder.create_block();
    pending.push(PendingProcessExitBlock {
        block,
        resume_ip: resume_ip as i64,
        y_len: y_len as i64,
        step,
    });
    block
}

fn process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    idx: usize,
) -> Block {
    push_process_exit_block(
        builder,
        pending,
        process_source_ip(source_ips, idx),
        process_y_len(y_depth, idx),
        ProcessExitStep::Continue,
    )
}

fn process_label_resume(
    instrs: &[Instruction],
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    label: Label,
) -> Option<(usize, usize)> {
    instrs
        .iter()
        .position(|instr| matches!(instr, Instruction::Label { n } if *n == label.0))
        .map(|idx| {
            (
                process_source_ip(source_ips, idx),
                process_y_len(y_depth, idx),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn emit_native_recursion_yield_return(
    builder: &mut FunctionBuilder<'_>,
    _helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    target_label: i64,
    cont_id: i64,
    resume_ip: i64,
    y_len: i64,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    #[cfg(feature = "test-observability")]
    _helper_abi.record_publication(
        builder,
        JitNativePublicationKind::NativeRecursionYield,
        Some(1),
        u32::try_from(y_len).ok(),
        vec![
            JitNativeFrameField::Fcalls,
            JitNativeFrameField::ContinuationLen,
            JitNativeFrameField::NativeResumeLabel,
            JitNativeFrameField::NativeResumeContinuation,
            JitNativeFrameField::NativeResumeX0,
            JitNativeFrameField::NativeResumeY0,
            JitNativeFrameField::NativeResumeYLen,
            JitNativeFrameField::NativeResumeIp,
        ],
    );
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let label = builder.ins().iconst(I64, target_label);
    builder.ins().store(
        MemFlagsData::trusted(),
        label,
        frame_ptr,
        NATIVE_RESUME_LABEL_OFFSET,
    );
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(
        MemFlagsData::trusted(),
        id,
        frame_ptr,
        NATIVE_RESUME_CONT_ID_OFFSET,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        x0,
        frame_ptr,
        NATIVE_RESUME_X0_OFFSET,
    );
    let y0 = y0.unwrap_or_else(|| builder.ins().iconst(I64, 0));
    builder.ins().store(
        MemFlagsData::trusted(),
        y0,
        frame_ptr,
        NATIVE_RESUME_Y0_OFFSET,
    );
    let y_len = builder.ins().iconst(I64, y_len);
    builder.ins().store(
        MemFlagsData::trusted(),
        y_len,
        frame_ptr,
        NATIVE_RESUME_Y_LEN_OFFSET,
    );
    let rip = builder.ins().iconst(I64, resume_ip);
    builder.ins().store(
        MemFlagsData::trusted(),
        rip,
        frame_ptr,
        NATIVE_RESUME_IP_OFFSET,
    );
    let status = builder
        .ins()
        .iconst(I64, JITFRAME_NATIVE_RECURSION_YIELD as i64);
    builder.ins().return_(&[status]);
}

fn emit_cont_push(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_id: i64,
    overflow_block: Block,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let push_block = builder.create_block();
    builder
        .ins()
        .brif(has_space, push_block, &[], overflow_block, &[]);
    builder.seal_block(push_block);
    builder.switch_to_block(push_block);

    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, slot, 0);
    let next_len = builder.ins().iadd_imm(len, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

fn emit_typed_cont_push(
    builder: &mut FunctionBuilder<'_>,
    stack_base: cranelift_codegen::ir::Value,
    cont_id: i64,
    payload: cranelift_codegen::ir::Value,
    len: cranelift_codegen::ir::Value,
    overflow_block: Block,
    // When `len` is a length that was just POPPED off the continuation stack (a
    // sibling-call re-descend, e.g. fib's second call writing over the slot the
    // first call's continuation was read from), the slot at `[stack_base +
    // len*8]` was already proven in-bounds by the pop that read it -- writing it
    // back cannot overflow. Skip the per-push capacity check in that case (L1a
    // in-place store / L1b re-descend hoist). The check stays for a GROWTH push
    // (`len` from the entry / loop-head), which advances into a fresh slot and
    // must still bail on a too-deep native recursion.
    skip_capacity_check: bool,
) -> cranelift_codegen::ir::Value {
    let next_len = builder.ins().iadd_imm(len, 2);
    if !skip_capacity_check {
        // Bake capacity as a compile-time constant (JIT_CONT_STACK_SLOTS) to
        // avoid threading it as a live SSA value. This frees one callee-saved
        // register, shortening the function prologue for cross-member native calls.
        let has_space = builder.ins().icmp_imm(
            IntCC::UnsignedLessThanOrEqual,
            next_len,
            crate::legacy_layout::LEGACY_CONT_STACK_WORDS as i64,
        );
        let push_block = builder.create_block();
        builder
            .ins()
            .brif(has_space, push_block, &[], overflow_block, &[]);
        builder.seal_block(push_block);
        builder.switch_to_block(push_block);
    }

    let offset = builder.ins().ishl_imm(len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, id_slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), payload, payload_slot, 0);
    next_len
}

fn emit_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    emit_cont_id_dispatch(builder, id, continuations, JITFRAME_BAIL as i64);
}

#[allow(clippy::too_many_arguments)]
fn emit_typed_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    stack_base: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    return_value: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    let empty = builder.ins().icmp_imm(IntCC::Equal, cont_len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        return_value,
        0,
    );
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(cont_len, -2);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);
    emit_typed_cont_id_dispatch(
        builder,
        id,
        return_value,
        payload,
        fcalls,
        new_len,
        continuations,
    );
}

fn emit_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    default_status: i64,
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, site.block, &[], next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, default_status);
    builder.ins().return_(&[status]);
}

fn emit_typed_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    return_value: cranelift_codegen::ir::Value,
    payload: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(
            is_site,
            site.block,
            &[
                BlockArg::from(return_value),
                BlockArg::from(payload),
                BlockArg::from(fcalls),
                BlockArg::from(cont_len),
            ],
            next,
            &[],
        );
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

fn emit_fused_entry_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    entry_labels: &[u32],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
    raw_arity: Option<usize>,
    typed_fcalls: Option<cranelift_codegen::ir::Value>,
    typed_cont_len: Option<cranelift_codegen::ir::Value>,
    miss_block: Option<Block>,
) {
    let selected = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, ENTRY_LABEL_OFFSET);
    // Pre-guard X-register operands ONCE before the entry-label dispatch.
    // For an N-member SCC of arity A, this avoids (N-1)*A redundant X-register
    // loads, tag checks, and deopt branches. The guarded values are stored in
    // SSA Variables so Cranelift threads them across the dispatch blocks.
    let guard_vars: Vec<Variable> = if let Some(arity) = raw_arity {
        let miss = miss_block.expect("typed fused entry dispatch needs a miss block");
        (0..arity)
            .map(|i| {
                let val = emit_guarded_x_fixnum_value(builder, frame_ptr, miss, i);
                let var = builder.declare_var(I64);
                builder.def_var(var, val);
                var
            })
            .collect()
    } else {
        Vec::new()
    };
    for &label in entry_labels {
        let target = *label_blocks
            .get(&(inst_id, label))
            .expect("fused entry label must exist in the shared body");
        let next = builder.create_block();
        let is_entry = builder
            .ins()
            .icmp_imm(IntCC::Equal, selected, i64::from(label));
        let mut args: Vec<BlockArg> = guard_vars
            .iter()
            .map(|&var| BlockArg::from(builder.use_var(var)))
            .collect();
        if let Some(fcalls) = typed_fcalls {
            args.push(BlockArg::from(fcalls));
        }
        if let Some(cont_len) = typed_cont_len {
            args.push(BlockArg::from(cont_len));
        }
        builder.ins().brif(is_entry, target, &args, next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

fn emit_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

fn emit_typed_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -2);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let id_slot = builder.ins().iadd(stack, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        emit_materialize_typed_y_frame(
            builder, helper_abi, frame_ptr, ctx_ptr, zero, payload, site.y_len,
        );
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

#[allow(clippy::too_many_arguments)]
fn emit_materialize_typed_current_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    y_len: i64,
) {
    #[cfg(feature = "test-observability")]
    helper_abi.record_publication(
        builder,
        JitNativePublicationKind::UnwindMaterialization,
        Some(1),
        u32::try_from(y_len).ok(),
        vec![JitNativeFrameField::YLen],
    );
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, x0, 0);
    if let Some(y0) = y0 {
        emit_materialize_typed_y_frame(builder, helper_abi, frame_ptr, ctx_ptr, zero, y0, y_len);
    } else {
        let lenv = builder.ins().iconst(I64, y_len);
        builder
            .ins()
            .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_materialize_typed_y_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    y0: cranelift_codegen::ir::Value,
    y_len: i64,
) {
    let lenv = builder.ins().iconst(I64, y_len);
    builder
        .ins()
        .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    if y_len == 0 {
        return;
    }
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        y0,
        BIF_Y_SCRATCH_BASE,
    );
    emit_move_x_y_shim(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        BIF_Y_SCRATCH_BASE,
        0,
    );
    let cleanup = builder.ins().iconst(I64, 0);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        cleanup,
        BIF_Y_SCRATCH_BASE,
    );
}

/// Byte offset of `JitFrame.x_regs` (the `*mut Term` X-register slab base), for
/// the Tier-2 fixnum fast path to load an operand's tagged word inline (no shim).
/// `#[repr(C)]` on the frame + `#[repr(transparent)]` on `Term` make the resulting
/// `load.i64` at an 8-byte stride a sound read of the tagged word.
const X_REGS_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, x_regs) as i32;

/// Byte offsets of `JitFrame.y_regs` / `JitFrame.y_len`, for the Tier-2 fixnum
/// fast path's inline Y-operand load (`Y(i)` = `y_regs[y_len-1-i]`, the same
/// top-relative convention the shims and the interpreter share).
const Y_REGS_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_regs) as i32;
const Y_LEN_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_len) as i32;
const Y_CAP_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_cap) as i32;
const STACK_WORDS_OFFSET: i32 = std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, stack_words) as i32;
const FAST_STACK_LIMIT_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, fast_stack_limit) as i32;

/// Lower one function body under a pre-declared `func_id`, but do not submit
/// it to the backend yet. The object adapter validates the completed CLIF at
/// this boundary before definition; the JIT wrapper below defines it directly.
#[allow(clippy::too_many_lines)]
fn lower_body(
    jit_module: &mut impl Module,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    func_id: FuncId,
    bif_table: &BifTable,
    call_conv: Option<CallConv>,
    source_ips: Option<&[usize]>,
    process_mode: bool,
    mut diagnostics: Option<&mut DiagnosticLoweringCapture>,
) -> Result<(State, Context), JitError> {
    let diagnostic_entry_ip = source_ips.and_then(|ips| ips.first()).copied();
    let diagnostic_yield_ip = instrs.iter().enumerate().find_map(|(index, instr)| {
        matches!(
            instr,
            Instruction::CallOnly { label, arity }
                if label.0 == func_ir.entry.0 && *arity == func_ir.arity
        )
        .then(|| process_source_ip(source_ips, index))
    });
    // Per-module reverse map: a callee's entry label -> its `FunctionIr`. S3a
    // resolves a local `Call { label }` to the callee IR through this so the
    // callee's instruction slice can be spliced into the head's native region.
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();

    // Rebuild the (deterministic) main signature for this Context. The function
    // is already declared by the caller under `func_id` with this same signature.
    let main_sig = main_sig(jit_module, call_conv);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, func_id.as_u32()), main_sig);

    let mut state = State::new();
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    if let Some(capture) = diagnostics.as_mut() {
        capture.set_synthetic_source(
            &mut builder,
            SyntheticSourceKind::EntrySetup,
            diagnostic_entry_ip,
        );
    }
    let helper_abi = HelperCallAbi {
        signature: builder.import_signature(helper_sig(jit_module)),
        #[cfg(feature = "test-observability")]
        current_native: diagnostics
            .as_ref()
            .map(|capture| Rc::clone(&capture.current_native)),
    };

    // Pre-allocate the entry block. Label-target blocks are created per inline
    // instance inside `emit_instrs` (the head is instance 0), so a spliced
    // callee's labels land on their own namespaced blocks.
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    let deopt_block = builder.create_block();
    // S3b: the self-tail loop backedge branches here when its reduction budget is
    // spent, to return JITFRAME_YIELD. Loop state is already live in the X bank.
    // (Unreachable + DCE'd for a function with no self-tail backedge.)
    let yield_block = builder.create_block();

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];

    // Convenience: constants.
    if let Some(capture) = diagnostics.as_mut() {
        capture.set_synthetic_source(
            &mut builder,
            SyntheticSourceKind::Prologue,
            diagnostic_entry_ip,
        );
    }
    let zero = builder.ins().iconst(I64, 0);

    // For multi-member recursion SCCs (e.g. mutual recursion), load the
    // continuation stack base and capacity once at function entry and thread
    // them as SSA Variables. These frame fields are invariant for the
    // function's lifetime. Single-function recursion (e.g. fib) skips this:
    // the tighter body makes the extra live registers costly (measured +5%
    // cycles on fib from register pressure).
    state.use_cont_vars = rec.as_ref().is_some_and(|r| r.members.len() >= 2);
    if state.use_cont_vars {
        state.cont_stack_var = builder.declare_var(I64);
        let sv = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
        builder.def_var(state.cont_stack_var, sv);
    }

    // S3b self-tail loop descriptor: a `CallOnly` in the head (inst_id 0) whose
    // target label + arity match THIS function is a native backedge. Reductions are
    // charged PER BLOCK through the loop body (CFG-exact, `charge` below), so a
    // branchy loop body bills only its TAKEN arm each iteration, matching the
    // interpreter's per-iteration charge exactly. The backedge merely CHECKS the
    // already-decremented budget and yields or loops.
    let self_loop = SelfLoop {
        label: func_ir.entry.0,
        arity: func_ir.arity,
        yield_block,
    };

    // #207 EXACT (CFG-aware, K3): the interpreter charges `StandardCost::cost`
    // against `fcalls` for every instruction it DISPATCHES (main dispatch loop),
    // then yields when the budget is spent. A JIT'd leaf / S3a-inline / S3d-native
    // / S3e-tail region runs natively and must consume the SAME reductions on the
    // SAME executed path, or a process routing through the JIT diverges from the
    // interpreter (scheduler fairness + `process_info(reductions)`).
    //
    // The charge is emitted PER BASIC BLOCK inside `emit_instrs`: each instruction
    // decrements `frame.fcalls` by its `StandardCost` into the block that executes
    // it (`charge_reductions`). A conditional branch therefore pays ONLY the taken
    // arm -- the un-taken arm's charge lives in a block that never runs -- and an
    // S3a-inlined callee pays its spliced body, because the inline recursion emits
    // AND charges the callee's instructions. This is EXACT against the
    // interpreter, unlike the earlier static entry-sum, which over-charged a
    // branchy region by its un-taken arm and under-charged an inlined subtree by
    // the un-summed callee body. A native (S3d/S3e) or cross-module callee charges
    // its OWN body over the shared frame; the caller charges only the call
    // instruction itself (matching the interpreter's one-reduction call dispatch).
    // `execute_jit` threads `frame.fcalls` back on the OK/YIELD path; a deopt
    // discards it and the interp re-run charges its own budget, so no
    // double-charge. Every `StandardCost` is >= 0, so the charge still bounds the
    // region (the never-starve property is preserved).
    //
    // ON for EVERY mode, RECURSION INCLUDED. A SELF-TAIL LOOP (S3b) and a NON-TAIL
    // RECURSION (Shape-1 / SCC) both charge PER BLOCK through their body exactly
    // like an acyclic region: each activation / iteration decrements `frame.fcalls`
    // by the `StandardCost` of the instructions on its TAKEN path -- the self/member
    // `Call` (cost 1) or the backedge `CallOnly` (cost 1) included -- so a branchy
    // or multi-call body bills only the executed arm, matching the interpreter's
    // per-instruction charge EXACTLY. The former flat `iter_cost`-per-member-call
    // charge (the recursion analogue of the discredited whole-body loop charge)
    // over-billed a multi-call / branchy recursive body and made the JIT's reduction
    // count diverge from the interpreter's -- a `process_info(reductions)` +
    // scheduler-fairness divergence that COMPOUNDED per activation. The self/member
    // `Call` arm and the `CallOnly` backedge arm now only CHECK the
    // (already-decremented) budget and unwind/yield or continue/loop. Every
    // activation charges >= 1 (the call's own cost), so the budget still bounds the
    // native recursion depth (never-starve). `emit_instrs` inherits `charge` into
    // inlined callees (which share this decision).
    let charge = true;

    // Emit the head region (inline instance 0, no continuation: a `Return` here
    // returns from the whole native region). `emit_instrs` recursively splices
    // inlinable local callees. `next_inst_id` hands each splice a fresh instance
    // id; `bif_scratch_count` stays unique across the whole region.
    let mut next_inst_id: u32 = 1;
    let mut bif_scratch_count: usize = 0;
    emit_instrs(
        &mut builder,
        &mut state,
        &helper_abi,
        jit_module,
        module,
        &label_map,
        native_map,
        ext,
        frame_ptr,
        ctx_ptr,
        zero,
        deopt_block,
        instrs,
        source_ips,
        None,
        0,
        &mut next_inst_id,
        &mut bif_scratch_count,
        self_loop,
        rec,
        y_depth,
        bif_table,
        charge,
        process_mode,
        &[],
        diagnostics.as_deref_mut(),
    )?;

    // Deopt block.
    builder.switch_to_block(deopt_block);
    builder.seal_block(deopt_block);
    // This shared block has several predecessor sites. Its code is deopt
    // plumbing, but no one predecessor is the truthful nearest instruction.
    // The block therefore uses `(Deopt, None)` while predecessor decisions
    // retain exact `(Deopt, Some(offset))` identities.
    if let Some(capture) = diagnostics.as_mut() {
        capture.set_synthetic_source(&mut builder, SyntheticSourceKind::Deopt, None);
    } else {
        builder.set_srcloc(SourceLoc::default());
    }
    let dv = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
    builder.ins().return_(&[dv]);

    // Yield block (S3b). The per-block charge already decremented + stored
    // `frame.fcalls` (the spent budget) for this iteration's taken path before the
    // backedge branched here, so this just reports the yield. Unreachable for a
    // function without a self-tail backedge (DCE'd), but always well-formed
    // (sealed + terminated).
    builder.switch_to_block(yield_block);
    builder.seal_block(yield_block);
    if let Some(capture) = diagnostics.as_mut() {
        capture.set_synthetic_source(
            &mut builder,
            SyntheticSourceKind::Yield,
            diagnostic_yield_ip,
        );
    }
    let yv = builder.ins().iconst(I64, JITFRAME_YIELD as i64);
    builder.ins().return_(&[yv]);

    // Seal any remaining unsealed blocks (label blocks that were targets
    // of branches but never switched-to as the "current" block).
    builder.seal_all_blocks();
    builder.finalize();

    maybe_dump_clif(module, func_ir, func_id, &ctx.func);
    #[cfg(test)]
    assert_material_addresses_are_not_embedded(&ctx.func, &state.materials);
    #[cfg(test)]

    Ok((state, ctx))
}

/// Lower and define one body without finalizing the backend or fetching an
/// executable address. Batches declare every function first and call this for
/// each body before one shared finalize.
#[allow(clippy::too_many_arguments)]
fn emit_body(
    module_backend: &mut impl Module,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    func_id: FuncId,
    bif_table: &BifTable,
    call_conv: Option<CallConv>,
    source_ips: Option<&[usize]>,
    process_mode: bool,
) -> Result<State, JitError> {
    emit_body_with_diagnostics(
        module_backend,
        module,
        func_ir,
        instrs,
        native_map,
        ext,
        rec,
        y_depth,
        func_id,
        bif_table,
        call_conv,
        source_ips,
        process_mode,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_body_with_diagnostics(
    module_backend: &mut impl Module,
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    func_id: FuncId,
    bif_table: &BifTable,
    call_conv: Option<CallConv>,
    source_ips: Option<&[usize]>,
    process_mode: bool,
    diagnostics: Option<&mut DiagnosticDefinitionCapture>,
) -> Result<State, JitError> {
    let mut diagnostics = diagnostics;
    let (state, mut context) = lower_body(
        module_backend,
        module,
        func_ir,
        instrs,
        native_map,
        ext,
        rec,
        y_depth,
        func_id,
        bif_table,
        call_conv,
        source_ips,
        process_mode,
        diagnostics.as_mut().map(|capture| &mut capture.lowering),
    )?;
    define_shared_clif(module_backend, func_id, &mut context, diagnostics)?;
    Ok(state)
}

#[cfg(test)]
fn assert_material_addresses_are_not_embedded(
    function: &Function,
    materials: &MaterializationStore,
) {
    let addresses = materials.allocation_addresses_for_test();
    for block in function.layout.blocks() {
        for inst in function.layout.block_insts(block) {
            if let cranelift_codegen::ir::InstructionData::UnaryImm {
                opcode: cranelift_codegen::ir::Opcode::Iconst,
                imm,
            } = function.dfg.insts[inst]
            {
                let value = imm.bits() as usize;
                for address in &addresses {
                    assert_ne!(
                        value, *address,
                        "generated code embedded material address {value:#x} at {inst}"
                    );
                    assert_ne!(
                        value & !(LIT_FLAG as usize),
                        *address,
                        "generated code embedded flagged material address {value:#x} at {inst}"
                    );
                }
            }
        }
    }
}

const JIT_DUMP_ENV: &str = "DREAM_JIT_DUMP_DIR";
#[cfg(feature = "unsafe-jit")]
const JIT_DUMP_FALLBACK_MAX: usize = 64 * 1024;

fn jit_dump_dir() -> Option<PathBuf> {
    std::env::var_os(JIT_DUMP_ENV).map(PathBuf::from)
}

fn sanitize_dump_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "anon".to_owned()
    } else {
        out
    }
}

fn dump_base_name(module: &DreamModule, func_ir: &FunctionIr, func_id: FuncId) -> String {
    format!(
        "jit_{}_{}_{}_f{}",
        sanitize_dump_component(module.module_name().as_str()),
        sanitize_dump_component(
            module
                .atom(func_ir.name)
                .expect("a dumped function belongs to its module image")
                .as_str(),
        ),
        func_ir.arity,
        func_id.as_u32()
    )
}

fn maybe_dump_clif(module: &DreamModule, func_ir: &FunctionIr, func_id: FuncId, func: &Function) {
    let Some(dir) = jit_dump_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let base = dump_base_name(module, func_ir, func_id);
    let path = dir.join(format!("{base}.clif"));
    let text = format!(
        "; DREAM JIT CLIF dump\n; module={}\n; function={}/{}\n; func_id={}\n{}\n",
        module.module_name().as_str(),
        module
            .atom(func_ir.name)
            .expect("a dumped function belongs to its module image")
            .as_str(),
        func_ir.arity,
        func_id.as_u32(),
        func.display()
    );
    let _ = std::fs::write(path, text);
}

#[cfg(feature = "unsafe-jit")]
#[derive(Debug)]
struct JitDumpCodeInfo {
    addr: usize,
    size: usize,
    source: &'static str,
    symbol: Option<String>,
    truncated: bool,
}

/// Artifact-local value identity for one closed object definition graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeSymbolNamespace(ArtifactKeyDigest);

impl NativeSymbolNamespace {
    fn function_name(self, function: NativeFunctionIdentity) -> String {
        ArtifactFunctionSymbol::new(self.0, function).linker_name()
    }
}

/// Declare a native function with a symbol supplied by the backend adapter.
///
/// The declaration mechanism is backend-neutral. The JIT supplies a
/// process-unique name through [`declare_jit_function`]; a future object
/// adapter can supply
/// [`dreamvm_native_code::ArtifactFunctionSymbol::linker_name`] without
/// changing signature construction or definition lowering.
fn declare_native_function(
    module_backend: &mut impl Module,
    symbol_name: &str,
    linkage: Linkage,
    call_conv: Option<CallConv>,
) -> Result<FuncId, cranelift_module::ModuleError> {
    let signature = main_sig(module_backend, call_conv);
    module_backend.declare_function(symbol_name, linkage, &signature)
}

fn emit_main_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
) -> Result<(), JitError> {
    let mut ctx = lower_main_wrapper(jit_module, wrapper_id, body_id);
    define_shared_clif(jit_module, wrapper_id, &mut ctx, None)?;
    Ok(())
}

fn lower_main_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, wrapper_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let body_ctx = load_local_context(&mut builder, ctx_ptr, 0);
    let fref = jit_module.declare_func_in_func(body_id, builder.func);
    let call = builder.ins().call(fref, &[frame_ptr, body_ctx]);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();

    #[cfg(test)]

    ctx
}

fn emit_entry_label_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
    entry_label: u32,
) -> Result<(), JitError> {
    let mut ctx = lower_entry_label_wrapper(jit_module, wrapper_id, body_id, entry_label);
    define_shared_clif(jit_module, wrapper_id, &mut ctx, None)?;
    Ok(())
}

fn lower_entry_label_wrapper(
    jit_module: &mut impl Module,
    wrapper_id: FuncId,
    body_id: FuncId,
    entry_label: u32,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, wrapper_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);

    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let select_entry = builder.create_block();
    let call_body = builder.create_block();
    let current = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, ENTRY_LABEL_OFFSET);
    let initial_entry = builder.ins().icmp_imm(IntCC::Equal, current, 0);
    builder
        .ins()
        .brif(initial_entry, select_entry, &[], call_body, &[]);

    builder.switch_to_block(select_entry);
    builder.seal_block(select_entry);
    let selected = builder.ins().iconst(I64, i64::from(entry_label));
    builder.ins().store(
        MemFlagsData::trusted(),
        selected,
        frame_ptr,
        ENTRY_LABEL_OFFSET,
    );
    builder.ins().jump(call_body, &[]);

    builder.switch_to_block(call_body);
    builder.seal_block(call_body);
    let body_ctx = load_local_context(&mut builder, ctx_ptr, 0);
    let fref = jit_module.declare_func_in_func(body_id, builder.func);
    let call = builder.ins().call(fref, &[frame_ptr, body_ctx]);
    let status = builder.inst_results(call)[0];
    builder.ins().return_(&[status]);
    builder.finalize();

    ctx
}

/// Submit one fully constructed CLIF definition through the shared module seam.
///
/// Every current JIT body and wrapper, plus every static artifact definition,
/// crosses this seam. Backend adapters own configuration, relocations,
/// finalization, and output validation; those products need not have identical
/// machine bytes.
fn define_shared_clif(
    module_backend: &mut impl Module,
    func_id: FuncId,
    context: &mut Context,
    diagnostics: Option<&mut DiagnosticDefinitionCapture>,
) -> Result<(), JitError> {
    #[cfg(test)]
    capture_shared_clif(&context.func);
    let raw_function = diagnostics.as_ref().map(|_| context.func.clone());
    let alignment = diagnostics
        .as_ref()
        .map(|_| module_backend.isa().function_alignment().minimum);
    if diagnostics.is_some() {
        context.set_disasm(true);
    }
    module_backend.define_function(func_id, context)?;
    if let Some(capture) = diagnostics {
        let function = raw_function.expect("observed definition retains pre-define CLIF");
        let pending = capture_compiler_evidence(
            &function,
            context,
            capture.definition.shared().function(),
            &capture.function_names,
            capture.lowering.sources.len(),
            alignment.expect("observed definition retains ISA alignment"),
        )?;
        #[cfg(feature = "test-observability")]
        {
            capture.current_native = Some(
                capture_current_native_definition(
                    &function,
                    capture.definition.shared().function(),
                    capture.definition.product(),
                    &capture.lowering.sources,
                    &capture.lowering.decisions,
                    &capture.lowering.current_native.borrow(),
                    pending.machine_code.value().len(),
                    pending.machine_stack_slots,
                    pending.frame_to_fp_offset,
                )
                .map_err(|message| JitError::DiagnosticCapture { message })?,
            );
        }
        capture.pending_evidence = Some(pending);
    }
    module_backend.clear_context(context);
    Ok(())
}

fn capture_compiler_evidence(
    function: &Function,
    context: &Context,
    identity: NativeFunctionIdentity,
    function_names: &BTreeMap<u32, NativeFunctionIdentity>,
    source_count: usize,
    alignment: u32,
) -> Result<PendingCompilerEvidence, JitError> {
    if !function.sized_stack_slots.is_empty() || !function.dynamic_stack_slots.is_empty() {
        return Err(JitError::DiagnosticCapture {
            message: "schema 1 cannot represent CLIF stack slots".to_owned(),
        });
    }
    let compiled = context
        .compiled_code()
        .ok_or_else(|| JitError::DiagnosticCapture {
            message: "Cranelift returned no compiled code after define_function".to_owned(),
        })?;
    let (machine_stack_slots, frame_to_fp_offset) =
        if let Some(frame) = compiled.buffer.frame_layout() {
            if !frame.stackslots.is_empty() {
                return Err(JitError::DiagnosticCapture {
                    message: "schema 1 cannot represent machine stack slots".to_owned(),
                });
            }
            (frame.stackslots.iter().count(), frame.frame_to_fp_offset)
        } else {
            (0, 0)
        };

    let mut canonical = function.clone();
    canonical.name = UserFuncName::User(UserExternalName::new(
        u32::from(identity.role().code()),
        identity.entry_label(),
    ));
    let user_names: Vec<_> = canonical
        .params
        .user_named_funcs()
        .iter()
        .map(|(reference, name)| (reference, name.clone()))
        .collect();
    for (reference, name) in user_names {
        if name.namespace != 0 {
            return Err(JitError::DiagnosticCapture {
                message: format!(
                    "cannot canonicalize product-specific user name u{}:{}",
                    name.namespace, name.index
                ),
            });
        }
        let target =
            function_names
                .get(&name.index)
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: format!(
                        "no typed native identity resolves product function id {}",
                        name.index
                    ),
                })?;
        canonical.params.reset_user_func_name(
            reference,
            UserExternalName::new(u32::from(target.role().code()), target.entry_label()),
        );
    }

    let mut source_ranges = Vec::new();
    for range in compiled.buffer.get_srclocs_sorted() {
        let Some(source) = NativeSourceId::from_cranelift_bits(range.loc.bits()) else {
            continue;
        };
        if source.index() >= source_count {
            return Err(JitError::DiagnosticCapture {
                message: format!(
                    "machine source id {} is outside the definition source table",
                    source.index()
                ),
            });
        }
        if range.start < range.end {
            source_ranges.push(NativeMachineSourceRange {
                start: range.start,
                end: range.end,
                source,
            });
        }
    }

    let mut relocations = Vec::new();
    for relocation in compiled.buffer.relocs() {
        let (kind, width) = diagnostic_relocation_kind(relocation.kind)?;
        relocations.push(NativeDiagnosticRelocation {
            offset: relocation.offset,
            width,
            kind,
            backend_kind: format!("{:?}", relocation.kind),
            target: diagnostic_relocation_target(
                &relocation.target,
                function,
                identity,
                function_names,
            )?,
            addend: relocation.addend,
        });
    }

    Ok(PendingCompilerEvidence {
        raw_clif: NativeDiagnosticText::new(function.display().to_string()),
        canonical_clif: NativeDiagnosticText::new(canonical.display().to_string()),
        vcode: compiled.vcode.clone().map(NativeDiagnosticText::new),
        machine_code: NativeDiagnosticBytes::new(compiled.code_buffer().to_vec()),
        source_ranges,
        machine_stack_slots,
        frame_to_fp_offset,
        alignment,
        relocations,
    })
}

fn diagnostic_relocation_target(
    target: &FinalizedRelocTarget,
    function: &Function,
    identity: NativeFunctionIdentity,
    function_names: &BTreeMap<u32, NativeFunctionIdentity>,
) -> Result<NativeDiagnosticRelocationTarget, JitError> {
    match target {
        FinalizedRelocTarget::ExternalName(ExternalName::User(reference)) => {
            let name = function
                .params
                .user_named_funcs()
                .get(*reference)
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: format!("relocation names missing user reference {reference}"),
                })?;
            if name.namespace != 0 {
                return Err(JitError::DiagnosticCapture {
                    message: format!(
                        "relocation uses unsupported user namespace u{}:{}",
                        name.namespace, name.index
                    ),
                });
            }
            let target = function_names.get(&name.index).copied().ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: format!(
                        "relocation function id {} has no typed native identity",
                        name.index
                    ),
                }
            })?;
            Ok(NativeDiagnosticRelocationTarget::Definition(target))
        }
        FinalizedRelocTarget::ExternalName(name) => Ok(NativeDiagnosticRelocationTarget::Symbol(
            name.display(Some(&function.params)).to_string(),
        )),
        FinalizedRelocTarget::Func(0) => Ok(NativeDiagnosticRelocationTarget::Definition(identity)),
        FinalizedRelocTarget::Func(offset) => Err(JitError::DiagnosticCapture {
            message: format!(
                "diagnostic schema 1 cannot retain intra-function relocation target offset {offset}"
            ),
        }),
    }
}

fn diagnostic_relocation_kind(
    relocation: Reloc,
) -> Result<(NativeDiagnosticRelocationKind, u8), JitError> {
    match relocation {
        Reloc::Abs4 => Ok((NativeDiagnosticRelocationKind::Absolute, 4)),
        Reloc::Abs8 => Ok((NativeDiagnosticRelocationKind::Absolute, 8)),
        Reloc::X86PCRel4 | Reloc::X86SecRel => Ok((NativeDiagnosticRelocationKind::PcRelative, 4)),
        Reloc::X86CallPCRel4 | Reloc::X86CallPLTRel4 => {
            Ok((NativeDiagnosticRelocationKind::Call, 4))
        }
        Reloc::X86GOTPCRel4 => Ok((NativeDiagnosticRelocationKind::GotRelative, 4)),
        other => Err(JitError::DiagnosticCapture {
            message: format!("schema 1 has no relocation family for {other:?}"),
        }),
    }
}

#[cfg(test)]
thread_local! {
    static SHARED_CLIF_CAPTURE: std::cell::RefCell<Option<Vec<String>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
fn capture_shared_clif(function: &Function) {
    SHARED_CLIF_CAPTURE.with(|capture| {
        if let Some(definitions) = capture.borrow_mut().as_mut() {
            definitions.push(function.display().to_string());
        }
    });
}

#[cfg(test)]
fn with_shared_clif_capture<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
    SHARED_CLIF_CAPTURE.with(|capture| {
        assert!(
            capture.borrow_mut().replace(Vec::new()).is_none(),
            "CLIF capture cannot be nested"
        );
    });
    let result = run();
    let definitions = SHARED_CLIF_CAPTURE.with(|capture| {
        capture
            .borrow_mut()
            .take()
            .expect("CLIF capture must remain active")
    });
    (result, definitions)
}

/// True iff this is the narrow static BIF call shape the JIT can lower directly.
fn is_static_append_call_ext(module: &DreamModule, instr: &Instruction) -> bool {
    let Instruction::CallExt { arity, dest } = instr else {
        return false;
    };
    *arity == 2
        && dest.arity == 2
        && dest.bif_ref().is_some()
        && module
            .atom(dest.module)
            .is_some_and(|atom| atom.as_str() == "erlang")
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == "++")
}

/// True for a `call_ext` / `call_ext_only` to `erlang:error/1` or
/// `erlang:nif_error/1` -- a never-returning single-shot call-out (W3b). The
/// call can ONLY raise, so it is admitted and lowered as an unconditional jump
/// to `deopt_block`: the interpreter re-runs the faulting op (leaf: from the
/// entry args; recursion: from the unwind resume-ip) and raises the exact OTP
/// exception. The call terminates its block -- nothing after it is reachable
/// (like `raise`). This unlocks the large class of compiler-generated
/// list-comprehension / `fun` helpers whose sole cross-module call is the cold
/// `erlang:error(bad_generator)`-style error tail. A user cannot shadow the
/// `erlang` builtins, so module+function+arity uniquely identifies the pair.
fn is_never_returning_error_call(module: &DreamModule, instr: &Instruction) -> bool {
    let dest = match instr {
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest,
        _ => return false,
    };
    dest.arity == 1
        && module
            .atom(dest.module)
            .is_some_and(|atom| atom.as_str() == "erlang")
        && module
            .atom(dest.function)
            .is_some_and(|atom| matches!(atom.as_str(), "error" | "nif_error"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StaticAppendNilRhsWindow {
    src_x: usize,
    cacheable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StaticAppendNilRhsFrameWindow {
    append_src_x: usize,
    end: usize,
}

fn static_append_nil_rhs_window(
    module: &DreamModule,
    instrs: &[Instruction],
    idx: usize,
) -> Option<StaticAppendNilRhsWindow> {
    let end = idx.checked_add(4)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(_)),
        dst: Register::X(0),
    } = instrs.get(end)?
    else {
        return None;
    };

    let [
        Instruction::Move {
            src: Operand::Register(Register::X(src_x)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(rhs),
            dst: Register::X(1),
        },
        append,
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(dst_x),
        },
    ] = instrs.get(idx..end)?
    else {
        return None;
    };

    if src_x != dst_x
        || !matches!(**rhs, ModuleValue::Nil)
        || !is_static_append_call_ext(module, append)
    {
        return None;
    }

    let src_x = *src_x as usize;
    Some(StaticAppendNilRhsWindow {
        src_x,
        cacheable: append_nil_rhs_source_invariant(instrs, idx, end, src_x),
    })
}

fn static_append_nil_rhs_frame_window(
    module: &DreamModule,
    instrs: &[Instruction],
    idx: usize,
    self_loop_label: u32,
    self_loop_arity: u32,
) -> Option<StaticAppendNilRhsFrameWindow> {
    let append_idx = idx.checked_add(2)?;
    let restore_idx = idx.checked_add(6)?;
    let deallocate_idx = idx.checked_add(7)?;
    let call_idx = idx.checked_add(8)?;
    let [
        Instruction::Allocate { stack_need: 1, .. },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
    ] = instrs.get(idx..append_idx)?
    else {
        return None;
    };
    let append = static_append_nil_rhs_window(module, instrs, append_idx)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(0)),
        dst: Register::X(0),
    } = instrs.get(restore_idx)?
    else {
        return None;
    };
    let Instruction::Deallocate { n: 1 } = instrs.get(deallocate_idx)? else {
        return None;
    };
    let Instruction::CallOnly { arity, label } = instrs.get(call_idx)? else {
        return None;
    };

    (append.cacheable && *arity == self_loop_arity && label.0 == self_loop_label).then_some(
        StaticAppendNilRhsFrameWindow {
            append_src_x: append.src_x,
            end: call_idx,
        },
    )
}

fn append_nil_rhs_source_invariant(
    instrs: &[Instruction],
    window_start: usize,
    window_end: usize,
    src_x: usize,
) -> bool {
    if src_x == 0 {
        return false;
    }

    instrs.iter().enumerate().all(|(idx, instr)| {
        (idx >= window_start && idx < window_end) || !instruction_writes_x(instr, src_x)
    })
}

fn instruction_writes_x(instr: &Instruction, x: usize) -> bool {
    fn reg_is_x(reg: &Register, x: usize) -> bool {
        matches!(reg, Register::X(n) if *n as usize == x)
    }

    match instr {
        Instruction::Move { dst, .. }
        | Instruction::GcBif2 { dst, .. }
        | Instruction::GcBif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif2 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::BsStartMatch3 { dst, .. }
        | Instruction::BsStartMatch4 { dst, .. }
        | Instruction::LoopRec { dst, .. } => reg_is_x(dst, x),
        Instruction::GetRecordElements { elements, .. } => {
            elements.iter().any(|(_, dst)| reg_is_x(dst, x))
        }
        // bs_match extracts fields into the per-command destination registers.
        Instruction::BsMatch { commands, .. } => {
            !commands
                .iter()
                .any(|command| matches!(command, BsMatchCommand::NeverMatches))
                && commands
                    .iter()
                    .filter_map(bs_command_dst)
                    .any(|dst| reg_is_x(&dst, x))
        }
        Instruction::Swap { a, b } => reg_is_x(a, x) || reg_is_x(b, x),
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::NifStartBifIntercept { .. }
        | Instruction::Send => true,
        _ => false,
    }
}

fn summarize_ext_raw_fixnum(
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Option<ExtRawFixnumOp> {
    let mut raw = None;
    let mut returned = false;
    let mut reduction_cost = 0u32;

    for instr in instrs {
        if returned {
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::TestHeap { .. } => {
                    continue;
                }
                _ => return None,
            }
        }
        reduction_cost += StandardCost::cost(instr);

        match instr {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::TestHeap { .. }
            | Instruction::IsInteger { .. } => {}
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. } => {
                if raw.is_some() {
                    return None;
                }
                let op = bif_table.int_fast_op(*bif)?;
                if !matches!(op, IntFastOp::Add | IntFastOp::Sub | IntFastOp::Mul) {
                    return None;
                }
                let a_x = fixnum_x_operand(a)?;
                let b_x = fixnum_x_operand(b)?;
                let Register::X(dst_x) = dst else {
                    return None;
                };
                raw = Some(ExtRawFixnumOp {
                    op,
                    a_x,
                    b_x,
                    dst_x: *dst_x as usize,
                    reduction_cost: 0,
                });
            }
            Instruction::Return => {
                returned = true;
            }
            _ => return None,
        }
    }

    let mut raw = returned.then_some(raw).flatten()?;
    raw.reduction_cost = reduction_cost.try_into().ok()?;
    Some(raw)
}

fn fixnum_x_operand(op: &Operand) -> Option<usize> {
    match classify_fixnum_operand(op)? {
        FixnumOperand::XReg(i) => Some(i),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ListFilterRemNeZeroPlan {
    cost_pack: u64,
}

fn list_filter_rem_ne_zero_plan(
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Option<ListFilterRemNeZeroPlan> {
    if instrs.len() < 17 {
        return None;
    }

    let loop_label = match instrs.first()? {
        Instruction::Label { n } if *n == func_ir.entry.0 => *n,
        _ => return None,
    };

    let (fail_to_nil, fail_to_skip) = match (
        instrs.get(1)?,
        instrs.get(2)?,
        instrs.get(3)?,
        instrs.get(4)?,
    ) {
        (
            Instruction::IsNonemptyList {
                fail,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::GetList {
                src: Operand::Register(Register::X(0)),
                hd: Register::X(2),
                tl: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: rem_fail,
                bif,
                a: Operand::Register(Register::X(2)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(3),
                ..
            },
            Instruction::IsNeExact {
                fail: ne_fail,
                a: Operand::Register(Register::X(3)),
                b: Operand::Literal(zero),
            },
        ) if zero.as_small() == Some(0)
            && *rem_fail == *ne_fail
            && matches!(bif_table.int_fast_op(*bif), Some(IntFastOp::Rem)) =>
        {
            (*fail, *ne_fail)
        }
        _ => return None,
    };

    match (
        instrs.get(5)?,
        instrs.get(6)?,
        instrs.get(7)?,
        instrs.get(8)?,
        instrs.get(9)?,
        instrs.get(10)?,
        instrs.get(11)?,
    ) {
        (
            Instruction::Allocate { stack_need: 1, .. },
            Instruction::Move {
                src: Operand::Register(Register::X(2)),
                dst: Register::Y(0),
            },
            Instruction::Call { arity: 2, label },
            Instruction::TestHeap {
                heap_need: 2,
                live: 1,
            },
            Instruction::PutList {
                head: Operand::Register(Register::Y(0)),
                tail: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ) if label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(12)?, instrs.get(13)?) {
        (Instruction::Label { n }, Instruction::CallOnly { arity: 2, label })
            if *n == fail_to_skip.0 && label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(14)?, instrs.get(15)?, instrs.get(16)?) {
        (
            Instruction::Label { n },
            Instruction::IsNil {
                fail: _,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Return,
        ) if *n == fail_to_nil.0 => {}
        _ => return None,
    }

    Some(ListFilterRemNeZeroPlan {
        cost_pack: pack_list_filter_costs(instrs)?,
    })
}

fn pack_list_filter_costs(instrs: &[Instruction]) -> Option<u64> {
    fn sum_cost(instrs: &[Instruction]) -> Option<u16> {
        let total: u32 = instrs.iter().map(StandardCost::cost).sum();
        u16::try_from(total).ok()
    }

    let prefix = sum_cost(instrs.get(0..5)?)?;
    let kept_tail = sum_cost(instrs.get(5..12)?)?;
    let skip_tail = sum_cost(instrs.get(12..14)?)?;
    let nil = sum_cost(instrs.get(14..17)?)?;

    Some(
        u64::from(prefix)
            | (u64::from(kept_tail) << 16)
            | (u64::from(skip_tail) << 32)
            | (u64::from(nil) << 48),
    )
}

/// Declare and define the list-filter specialization without finalizing a
/// backend or asking it for an executable address.
fn emit_list_filter_rem_ne_zero(
    jit_module: &mut impl Module,
    func_id: FuncId,
    plan: ListFilterRemNeZeroPlan,
) -> Result<(), JitError> {
    let mut ctx = lower_list_filter_rem_ne_zero(jit_module, func_id, plan);
    define_shared_clif(jit_module, func_id, &mut ctx, None)?;
    Ok(())
}

fn lower_list_filter_rem_ne_zero(
    jit_module: &mut impl Module,
    func_id: FuncId,
    plan: ListFilterRemNeZeroPlan,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, func_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let helper_abi = HelperCallAbi {
        signature: builder.import_signature(helper_sig(jit_module)),
        #[cfg(feature = "test-observability")]
        current_native: None,
    };
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);
    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let list_x = builder.ins().iconst(I64, 0);
    let divisor_x = builder.ins().iconst(I64, 1);
    let cost_pack = builder.ins().iconst(I64, plan.cost_pack as i64);
    let status = emit_helper_call(
        &mut builder,
        &helper_abi,
        NativeHelper::FilterRemNeZero,
        [frame_ptr, ctx_ptr, list_x, divisor_x, cost_pack],
    );
    builder.ins().return_(&[status]);
    builder.finalize();

    ctx
}

fn has_self_tail_backedge(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    let (s, e) = function_instruction_range(module, func_ir);
    module.instructions[s..e].iter().any(|instr| {
        matches!(
            instr,
            Instruction::CallOnly { label, arity }
                if label.0 == func_ir.entry.0 && *arity == func_ir.arity
        )
    })
}

#[cfg(feature = "unsafe-jit")]
pub(super) fn static_entry_ext_callable(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    !has_self_tail_backedge(module, func_ir) && region_module_agnostic(module, func_ir)
}

fn fused_tail_cycle_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    if members.len() != 2 {
        return false;
    }

    let label_arities: HashMap<u32, u32> = members
        .iter()
        .map(|m| (m.func_ir.entry.0, m.func_ir.arity))
        .collect();
    let common_arity = members[0].func_ir.arity;
    if members.iter().any(|m| m.func_ir.arity != common_arity) {
        return false;
    }

    let mut seen_labels = HashSet::new();
    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        let mut saw_member_tail = false;
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Label { n } if !seen_labels.insert(*n) => {
                    return false;
                }
                Instruction::Call { .. } => return false,
                Instruction::CallOnly { label, arity } => {
                    if label_arities.get(&label.0).copied() != Some(*arity) {
                        return false;
                    }
                    saw_member_tail = true;
                }
                _ => {}
            }
        }
        if !saw_member_tail {
            return false;
        }
    }

    true
}

fn fused_non_tail_scc_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Call { label, .. } if member_labels.contains(&label.0) => {
                    saw_member_call = true;
                }
                Instruction::CallOnly { label, .. } if member_labels.contains(&label.0) => {
                    return false;
                }
                _ => {}
            }
        }
    }

    saw_member_call
}

fn fused_non_tail_typed_hot_admitted(
    module: &DreamModule,
    members: &[SccMember],
    bif_table: &BifTable,
) -> bool {
    if members.iter().any(|m| m.func_ir.arity != 1) {
        return false;
    }

    let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::TestHeap { .. }
                | Instruction::Return => {}
                Instruction::SelectVal { src, cases, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0)))
                        || small_int_select_cases(cases).is_none()
                    {
                        return false;
                    }
                }
                Instruction::IsInteger { src, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0))) {
                        return false;
                    }
                }
                Instruction::IsEqExact { a, b, .. }
                | Instruction::IsGe { a, b, .. }
                | Instruction::IsLt { a, b, .. } => {
                    if !typed_hot_fixnum_guard_operand(a) || !typed_hot_fixnum_guard_operand(b) {
                        return false;
                    }
                }
                Instruction::GcBif2 { bif, a, b, dst, .. }
                | Instruction::Bif2 { bif, a, b, dst, .. } => {
                    if !matches!(*dst, Register::X(0) | Register::X(1))
                        || !matches!(
                            bif_table.int_fast_op(*bif),
                            Some(IntFastOp::Add | IntFastOp::Sub)
                        )
                        || !typed_hot_arith_operand(a)
                        || !typed_hot_arith_operand(b)
                    {
                        return false;
                    }
                }
                Instruction::Allocate { stack_need, .. } if *stack_need == 1 => {}
                Instruction::Deallocate { n } if *n == 1 => {}
                Instruction::Move { src, dst } => {
                    if !typed_hot_move_admitted(src, *dst) {
                        return false;
                    }
                }
                Instruction::Call { label, arity } => {
                    if *arity != 1 || !member_labels.contains(&label.0) {
                        return false;
                    }
                    let y_len = m
                        .y_depth
                        .get(local_idx)
                        .copied()
                        .or_else(|| m.y_depth.get(local_idx + 1).copied())
                        .unwrap_or(0);
                    if y_len != 1 {
                        return false;
                    }
                    saw_member_call = true;
                }
                Instruction::FuncInfo { .. } => return false,
                _ => return false,
            }
        }
    }

    saw_member_call
}

fn typed_hot_fixnum_guard_operand(op: &Operand) -> bool {
    matches!(
        op,
        Operand::Register(Register::X(0) | Register::X(1))
            | Operand::Register(Register::Y(0))
            | Operand::Literal(_)
    ) && classify_fixnum_operand(op).is_some()
}

fn typed_hot_arith_operand(op: &Operand) -> bool {
    typed_hot_fixnum_guard_operand(op)
}

fn typed_hot_move_admitted(src: &Operand, dst: Register) -> bool {
    match (src, dst) {
        (Operand::Register(Register::X(0) | Register::X(1)), Register::X(0) | Register::X(1)) => {
            true
        }
        (Operand::Register(Register::X(0)), Register::Y(0)) => true,
        (Operand::Literal(t), Register::X(0) | Register::X(1)) => t.as_small().is_some(),
        _ => false,
    }
}

/// Return the order-independent identity of one shared fused SCC body.
///
/// `recursion_scc` intentionally puts the requested head first, so neither the
/// slice head nor traversal order is persistent identity. Admission guarantees
/// a non-empty SCC and unique entry labels; its minimum entry label therefore
/// identifies the same member set for every requested head and permutation.
fn canonical_fused_body_identity(members: &[SccMember]) -> NativeFunctionIdentity {
    let entry_label = members
        .iter()
        .map(|member| member.func_ir.entry.0)
        .min()
        .expect("shared fused SCC admission guarantees at least one member");
    NativeFunctionIdentity::new(entry_label, NativeFunctionRole::FusedBody)
}

fn fused_non_tail_entry_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    for idx in 0..members.len() {
        if idx != entry_idx {
            order.push(idx);
        }
    }

    let total_len: usize = order
        .iter()
        .map(|&idx| {
            let (s, e) = function_instruction_range(module, &members[idx].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for idx in order {
        let member = &members[idx];
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

fn fused_non_tail_shared_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let total_len: usize = members
        .iter()
        .map(|m| {
            let (s, e) = function_instruction_range(module, &m.func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for member in members {
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn static_fused_native_resume_sites(
    module: &DreamModule,
    root_entry: u32,
    retained_entries: &[u32],
    bif_table: &BifTable,
) -> Option<Arc<[LegacyRecursionSite]>> {
    let root = module
        .functions
        .iter()
        .find(|function| function.entry.0 == root_entry)?;
    let mut members = recursion_scc(module, root, bif_table)?;
    members.sort_by_key(|member| member.func_ir.entry.0);

    let mut expected = retained_entries.to_vec();
    expected.sort_unstable();
    expected.dedup();
    let actual: Vec<_> = members
        .iter()
        .map(|member| member.func_ir.entry.0)
        .collect();
    if members.len() <= 1
        || actual != expected
        || !fused_non_tail_scc_admitted(module, &members)
        || !fused_non_tail_typed_hot_admitted(module, &members, bif_table)
    {
        return None;
    }

    let member_labels: HashSet<_> = actual.into_iter().collect();
    let (instructions, source_ips, y_depth) = fused_non_tail_shared_body_inputs(module, &members);
    let sites = instructions
        .iter()
        .enumerate()
        .filter_map(|(index, instruction)| {
            let Instruction::Call { label, .. } = instruction else {
                return None;
            };
            member_labels.contains(&label.0).then(|| {
                let resume_ip = source_ips
                    .get(index + 1)
                    .copied()
                    .unwrap_or_else(|| source_ips[index] + 1);
                let y_len = y_depth
                    .get(index + 1)
                    .copied()
                    .unwrap_or_else(|| y_depth.get(index).copied().unwrap_or(0));
                LegacyRecursionSite {
                    id: 0,
                    resume_ip,
                    y_len,
                }
            })
        })
        .enumerate()
        .map(|(index, mut site)| {
            site.id = index + 1;
            site
        })
        .collect::<Vec<_>>();
    (!sites.is_empty()).then(|| Arc::from(sites))
}

fn fused_tail_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    order.extend((0..members.len()).filter(|&i| i != entry_idx));

    let total_len = order
        .iter()
        .map(|&i| {
            let (s, e) = function_instruction_range(module, &members[i].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for i in order {
        let (s, e) = function_instruction_range(module, &members[i].func_ir);
        instrs.extend(module.instructions[s..e].iter().cloned());
        source_ips.extend(s..e);
        y_depth.extend_from_slice(&members[i].y_depth);
    }

    debug_assert_eq!(instrs.len(), source_ips.len());
    debug_assert_eq!(instrs.len(), y_depth.len());
    (instrs, source_ips, y_depth)
}

/// Emit one region instance's instructions into the current Cranelift block.
///
/// Re-entrant: at a local `Call` to an inlinable callee it recurses on the
/// callee's slice (S3a inter-function inlining), so a hot head and its callees
/// compile into ONE native region entered once from the seam. `cont` is the
/// caller's post-call continuation block for an inlined body (a callee `Return`
/// jumps there); `None` marks the head (a `Return` returns from the region).
/// `inst_id` namespaces this instance's label blocks; `next_inst_id` hands each
/// splice a fresh id. See
/// `docs/perf/experiments/jit-s3-inter-function-inlining.md`.
// `bif_table` is threaded to the `GcBif2`/`Bif2` arms so the Tier-2 fixnum
// fast-path can classify a BIF via `BifTable::int_fast_op` at compile time; the
// consumer lands with the fast-path codegen (see `docs/perf/experiments/jit-tier2.md`).
#[allow(clippy::only_used_in_recursion)]
#[allow(clippy::too_many_lines)]
fn emit_instrs(
    builder: &mut FunctionBuilder<'_>,
    state: &mut State,
    helper_abi: &HelperCallAbi,
    jit_module: &mut impl Module,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    native_map: &NativeMap,
    ext: &ExtCallCtx,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    instrs: &[Instruction],
    source_ips: Option<&[usize]>,
    cont: Option<Block>,
    inst_id: u32,
    next_inst_id: &mut u32,
    bif_scratch_count: &mut usize,
    self_loop: SelfLoop,
    rec: Option<RecursionCtx>,
    y_depth: &[usize],
    bif_table: &BifTable,
    // #207 EXACT: when true, emit a per-block `frame.fcalls` decrement for each
    // instruction's `StandardCost` (CFG-aware reduction accounting). Off for S3b
    // self-tail loop bodies + recursion-mode regions (they charge via their
    // backedge / burst driver); inherited into inlined callees. See `emit_body`.
    charge: bool,
    process_mode: bool,
    inline_unwind: &[InlineUnwindFrame],
    mut diagnostics: Option<&mut DiagnosticLoweringCapture>,
) -> Result<(), JitError> {
    // Recursion-mode unwind blocks to fill after the main emission: each spills
    // the live activation frame (`shim_spill_frame` with a compile-time
    // `resume_ip` + `len`) and returns `JITFRAME_UNWIND`. Collected here (rather
    // than filled inline) so the emitter never has to switch away from the block
    // it is building. Empty (and unused) outside recursion mode.
    let mut unwind_blocks: Vec<PendingUnwindBlock> = Vec::new();
    let mut native_yield_blocks: Vec<PendingNativeYieldBlock> = Vec::new();
    let mut process_exit_blocks: Vec<PendingProcessExitBlock> = Vec::new();
    let typed_hot_state = rec.as_ref().is_some_and(|r| r.typed_hot_state);
    let typed_bail_block = typed_hot_state.then(|| builder.create_block());
    let typed_initial_fcalls = typed_hot_state.then(|| {
        builder
            .ins()
            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
    });
    let typed_initial_cont_len = typed_hot_state.then(|| {
        builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET)
    });

    // Create this instance's label-target blocks up front so forward branches
    // (fail labels, select dispatch) resolve. Namespaced by `inst_id` so a
    // callee spliced more than once gets disjoint blocks per splice.
    for instr in instrs {
        if let Instruction::Label { n } = instr {
            state
                .label_blocks
                .entry((inst_id, *n))
                .or_insert_with(|| builder.create_block());
        }
    }
    // S3b: the head's own entry-label block is the self-tail loop header. It must
    // NOT be sealed on first encounter (the Label handler below) because the
    // backedge adds a second predecessor later; `seal_all_blocks` seals it once the
    // whole region is emitted. Only the head instance (inst_id 0) can loop. Fused
    // tail-cycle member labels use the same delayed seal because member jumps can
    // add predecessors after the target label's textual block was emitted.
    let loop_header_key = (inst_id == 0).then_some((0u32, self_loop.label));
    let loop_lattice_on = inst_id == 0
        && rec.is_none()
        && lattice_eligible(module, instrs, self_loop, bif_table, ext);
    let fused_tail_label_arity = rec.as_ref().and_then(|r| {
        if r.fused_tail_labels.is_empty() {
            None
        } else {
            r.members
                .values()
                .next()
                .map(|(_, arity, _)| *arity as usize)
        }
    });
    let raw_tail_budget_state = !typed_hot_state && fused_tail_label_arity.is_some();
    let raw_tail_initial_fcalls = raw_tail_budget_state.then(|| {
        builder
            .ins()
            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
    });
    let raw_lattice_label_arity = loop_lattice_on
        .then_some(self_loop.arity as usize)
        .or(fused_tail_label_arity);
    let raw_lattice_labels = if loop_lattice_on || fused_tail_label_arity.is_some() {
        raw_lattice_branch_param_labels(instrs, &state.label_blocks, inst_id)
    } else {
        BTreeSet::new()
    };
    let mut typed_label_y_lens: HashMap<u32, usize> = HashMap::new();
    if typed_hot_state {
        for (idx, instr) in instrs.iter().enumerate() {
            let Instruction::Label { n } = instr else {
                continue;
            };
            let y_len = y_depth.get(idx).copied().unwrap_or(0);
            typed_label_y_lens.insert(*n, y_len);
            let block = state.label_blocks[&(inst_id, *n)];
            builder.append_block_param(block, I64);
            if y_len > 0 {
                builder.append_block_param(block, I64);
            }
            builder.append_block_param(block, I32);
            builder.append_block_param(block, I64);
        }
    }
    for &label in &raw_lattice_labels {
        if loop_header_key == Some((inst_id, label)) {
            continue;
        }
        if rec
            .as_ref()
            .is_some_and(|r| r.fused_tail_labels.contains(&label))
        {
            continue;
        }
        let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
            continue;
        };
        let arity = raw_lattice_label_arity.expect("raw lattice labels require an arity");
        for _ in 0..arity {
            builder.append_block_param(block, I64);
        }
        if raw_tail_budget_state {
            builder.append_block_param(block, I32);
        }
    }
    let mut continuation_sites: HashMap<usize, ContinuationSite> = HashMap::new();
    let mut continuation_dispatch: Vec<ContinuationSite> = Vec::new();
    if let Some(rec) = rec.as_ref()
        && !rec.fused_call_labels.is_empty()
    {
        for (idx, instr) in instrs.iter().enumerate() {
            let Instruction::Call { label, .. } = instr else {
                continue;
            };
            if !rec.fused_call_labels.contains(&label.0) {
                continue;
            }
            let site = ContinuationSite {
                id: (continuation_dispatch.len() + 1) as i64,
                block: builder.create_block(),
                resume_ip: rec_source_ip_after(rec, idx, source_ips) as i64,
                y_len: y_depth
                    .get(idx + 1)
                    .copied()
                    .unwrap_or_else(|| y_depth.get(idx).copied().unwrap_or(0))
                    as i64,
            };
            if typed_hot_state {
                builder.append_block_param(site.block, I64);
                builder.append_block_param(site.block, I64);
                builder.append_block_param(site.block, I32);
                builder.append_block_param(site.block, I64);
            }
            continuation_sites.insert(idx, site);
            continuation_dispatch.push(site);
        }
    }
    if typed_hot_state {
        state.native_recursion_sites = continuation_dispatch
            .iter()
            .map(|site| LegacyRecursionSite {
                id: site.id as usize,
                resume_ip: site.resume_ip as usize,
                y_len: site.y_len as usize,
            })
            .collect();
    }
    let fused_return_block = rec
        .as_ref()
        .is_some_and(|r| !r.fused_call_labels.is_empty())
        .then(|| {
            let block = builder.create_block();
            if typed_hot_state {
                builder.append_block_param(block, I64);
                builder.append_block_param(block, I32);
                builder.append_block_param(block, I64);
            }
            block
        });
    if let Some(rec) = rec.as_ref()
        && !rec.fused_tail_labels.is_empty()
    {
        let mut members: Vec<_> = rec
            .members
            .iter()
            .filter_map(|(&label, &(_, arity, _))| {
                rec.fused_tail_labels
                    .contains(&label)
                    .then_some((label, arity))
            })
            .collect();
        members.sort_unstable_by_key(|(label, _)| *label);
        for (label, arity) in members {
            let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
                continue;
            };
            for _ in 0..arity {
                builder.append_block_param(block, I64);
            }
            if raw_tail_budget_state {
                builder.append_block_param(block, I32);
            }
        }
    }
    if let Some(rec) = rec.as_ref()
        && typed_hot_state
    {
        for (&label, &(_, arity, _)) in rec.members.iter() {
            if !rec.fused_call_labels.contains(&label) {
                continue;
            }
            let Some(&block) = state.label_blocks.get(&(inst_id, label)) else {
                continue;
            };
            if typed_label_y_lens.contains_key(&label) {
                continue;
            }
            for _ in 0..arity {
                builder.append_block_param(block, I64);
            }
        }
    }

    // `block_terminated`: true when the current block has a terminator
    // (return, jump, brif). New instructions should not be added.
    let fused_entry_dispatched = if let Some(rec) = rec.as_ref()
        && inst_id == 0
        && !rec.fused_entry_labels.is_empty()
    {
        emit_fused_entry_dispatch(
            builder,
            frame_ptr,
            &rec.fused_entry_labels,
            &state.label_blocks,
            inst_id,
            if typed_hot_state {
                Some(1)
            } else {
                fused_tail_label_arity
            },
            if typed_hot_state {
                typed_initial_fcalls
            } else {
                raw_tail_initial_fcalls
            },
            typed_initial_cont_len,
            if typed_hot_state {
                typed_bail_block
            } else if raw_tail_budget_state {
                Some(deopt_block)
            } else {
                None
            },
        );
        true
    } else {
        false
    };
    let mut block_terminated = fused_entry_dispatched;

    // Tier-2 cross-op unboxed lattice: carries raw i64 accumulator values
    // across the S3b self-tail-loop backedge, across a straight-line leaf
    // arithmetic chain, or across straight-line segments inside recursion-mode
    // bodies. The self-tail mode establishes PHI params at the loop header; the
    // leaf and recursion-segment modes start empty and lazily record fast-path
    // results, flushing before calls or any slab-observing shim.
    let mut lattice = UnboxedLattice::default();
    let leaf_lattice_on =
        rec.is_none() && !loop_lattice_on && leaf_lattice_eligible(instrs, bif_table);
    let recursion_lattice_on =
        rec.is_some() && !loop_lattice_on && segment_lattice_eligible(instrs, bif_table);
    if leaf_lattice_on || recursion_lattice_on {
        lattice.active = true;
        lattice.cache_guarded_x_operands = rec
            .as_ref()
            .map(|r| r.cache_guarded_x_operands)
            .unwrap_or(false);
        LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let inline_immediate_y_frame = loop_lattice_on
        || rec
            .as_ref()
            .is_some_and(|r| !r.fused_call_labels.is_empty());
    let mut typed_budget = HotBudget::new(typed_initial_fcalls);
    let mut raw_tail_budget = HotBudget::new(raw_tail_initial_fcalls);
    let mut typed_cont_len = typed_initial_cont_len;
    // True iff `typed_cont_len` currently holds a length that was just POPPED off
    // the continuation stack (a resume site block's carried length), so the top
    // slot it addresses was already validated by the pop. A fused push using that
    // length is a sibling-call re-descend and can skip its capacity check
    // (`emit_typed_cont_push`). Reset to false whenever `typed_cont_len` is set to
    // a GROWTH length (initial / loop-head), set true on a resume-block entry.
    let mut typed_cont_len_popped = false;
    let mut skip_until = 0usize;

    for (idx, instr) in instrs.iter().enumerate() {
        if idx < skip_until {
            continue;
        }
        let diagnostic_source = (inst_id == 0)
            .then(|| process_source_ip(source_ips, idx))
            .and_then(|offset| diagnostics.as_deref().map(|capture| (capture, offset)));
        if let Some((capture, offset)) = diagnostic_source {
            capture.set_beam_source(builder, offset);
        }
        if inst_id == 0
            && let Some(capture) = diagnostics.as_deref_mut()
        {
            let offset = process_source_ip(source_ips, idx);
            capture.record_available_facts(module, instr, offset);
        }
        // Recursion mode: shadow the shared `deopt_block` with a per-instruction
        // cold UNWIND block. Any arm that would branch to `deopt_block` (a fixnum
        // guard miss, an unguarded BIF raise, a data-access shape mismatch, a
        // slab-full `allocate`, a select fall-to-deopt) instead spills THIS
        // activation's live Y frame at `resume_ip = base_ip + idx` (the faulting
        // op, which has not observably executed) and returns `JITFRAME_UNWIND`.
        // The block is filled after the main emission (see `unwind_blocks`); a
        // block no arm branches to is dead and DCE'd. Leaf mode keeps the shared
        // block (deopt re-run) untouched.
        let deopt_block = if let Some(rec) = rec.as_ref() {
            if let Some(tb) = typed_bail_block {
                tb
            } else {
                let ub = builder.create_block();
                let resume_ip = rec_source_ip(rec, idx, source_ips) as i64;
                let len = y_depth.get(idx).copied().unwrap_or(0) as i64;
                unwind_blocks.push(PendingUnwindBlock {
                    block: ub,
                    resume_ip,
                    y_len: len,
                    replay_cost: StandardCost::cost(instr) as i32,
                    materialization: UnwindMaterialization::Boxed,
                });
                ub
            }
        } else if process_mode {
            process_exit_block(builder, &mut process_exit_blocks, source_ips, y_depth, idx)
        } else {
            deopt_block
        };

        if let Some(window) = static_append_nil_rhs_frame_window(
            module,
            instrs,
            idx,
            self_loop.label,
            self_loop.arity,
        ) {
            if block_terminated {
                continue;
            }
            let src_x = window.append_src_x;
            flush_lattice_x(
                builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice, src_x,
            );
            if charge {
                let cost = instrs[idx..window.end]
                    .iter()
                    .map(StandardCost::cost)
                    .sum::<u32>() as i32;
                if typed_hot_state {
                    typed_budget.charge(cost);
                } else if raw_tail_budget_state {
                    raw_tail_budget.charge(cost);
                } else {
                    charge_reductions(builder, frame_ptr, cost);
                }
            }
            STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let src_v = builder.ins().iconst(I64, src_x as i64);
            let ret = call_helper!(
                builder,
                helper_abi,
                NativeHelper::AppendNilRhsCachedX,
                frame_ptr,
                ctx_ptr,
                src_v,
                zero,
                zero
            );
            let cont_block = builder.create_block();
            builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
            skip_until = window.end;
            block_terminated = false;
            continue;
        }

        if let Some(window) = static_append_nil_rhs_window(module, instrs, idx) {
            if block_terminated {
                continue;
            }
            let src_x = window.src_x;
            flush_lattice_x(
                builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice, src_x,
            );
            if charge {
                let cost = instrs[idx..idx + 4]
                    .iter()
                    .map(StandardCost::cost)
                    .sum::<u32>() as i32;
                if typed_hot_state {
                    typed_budget.charge(cost);
                } else if raw_tail_budget_state {
                    raw_tail_budget.charge(cost);
                } else {
                    charge_reductions(builder, frame_ptr, cost);
                }
            }
            STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let src_v = builder.ins().iconst(I64, src_x as i64);
            let append_shim = if window.cacheable {
                NativeHelper::AppendNilRhsCachedX
            } else {
                NativeHelper::AppendNilRhsX
            };
            let ret = call_helper!(
                builder,
                helper_abi,
                append_shim,
                frame_ptr,
                ctx_ptr,
                src_v,
                zero,
                zero
            );
            let cont_block = builder.create_block();
            builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
            builder.switch_to_block(cont_block);
            builder.seal_block(cont_block);
            skip_until = idx + 4;
            block_terminated = false;
            continue;
        }

        // Tier-2 lattice coherence: any instruction that reads or writes the X
        // slab through a shim (NOT through the fixnum fast path / Move lattice
        // propagation) needs the lattice flushed first, because a lattice-held
        // register has a STALE boxed occupant. The fixnum-arith / fixnum-cmp /
        // exact-fixnum-compare / Move arms manage their own lattice
        // interaction; the catch-all below covers every other instruction
        // (Return, data access, Bif1, etc.). Line / TestHeap / Label /
        // Allocate / Deallocate / CallOnly are excluded (no-ops, control flow,
        // or handled by their own arm).
        let typed_keeps_raw_state = typed_hot_state
            && matches!(
                instr,
                Instruction::Call { .. } | Instruction::Return | Instruction::IsInteger { .. }
            );
        let raw_ext_keeps_lattice = raw_ext_fixnum_for_instr(module, ext, instr).is_some();
        if lattice.active
            && !typed_keeps_raw_state
            && !raw_ext_keeps_lattice
            && !matches!(
                instr,
                Instruction::GcBif2 { .. }
                    | Instruction::Bif2 { .. }
                    | Instruction::IsEqExact { .. }
                    | Instruction::IsGe { .. }
                    | Instruction::IsLt { .. }
                    | Instruction::IsInteger { .. }
                    | Instruction::SelectVal { .. }
                    | Instruction::Move { .. }
                    | Instruction::Swap { .. }
                    | Instruction::Line { .. }
                    | Instruction::TestHeap { .. }
                    | Instruction::Label { .. }
                    | Instruction::Allocate { .. }
                    | Instruction::AllocateHeap { .. }
                    | Instruction::Deallocate { .. }
                    | Instruction::CallOnly { .. }
            )
        {
            flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
        }
        // #207 EXACT (CFG-aware): charge this instruction's `StandardCost` into the
        // block that will execute it, matching the interpreter's per-dispatch
        // charge on the taken path. A `Label` first switches to its OWN block, so
        // its charge is emitted inside the `Label` arm (into the label block, where
        // control lands); every OTHER instruction charges here, into the current
        // block, before its code -- and before any branch it emits, because the
        // interpreter charges the instruction whether or not its guard/branch is
        // taken. A whole-region deopt discards `frame.fcalls`; a recursion unwind
        // that resumes at this instruction refunds its charge in the
        // per-instruction unwind block. Skipped for dead code after a terminator
        // (`block_terminated`) and when `charge` is off. The decrement is a no-op
        // for a zero-cost guard/comparison op.
        if charge && !block_terminated && !matches!(instr, Instruction::Label { .. }) {
            let cost = StandardCost::cost(instr) as i32;
            if inst_id == 0
                && cost > 0
                && let Some(capture) = diagnostics.as_deref_mut()
            {
                capture.set_synthetic_source(
                    builder,
                    SyntheticSourceKind::Reduction,
                    Some(process_source_ip(source_ips, idx)),
                );
            }
            if typed_hot_state {
                typed_budget.charge(cost);
            } else if raw_tail_budget_state {
                raw_tail_budget.charge(cost);
            } else {
                charge_reductions(builder, frame_ptr, cost);
            }
            if inst_id == 0
                && let Some(capture) = diagnostics.as_deref()
            {
                capture.set_beam_source(builder, process_source_ip(source_ips, idx));
            }
        }
        match instr {
            // No-ops. (`Trim` is NOT here: it renumbers Y registers in the
            // interpreter, which no shim models -- `unsupported_name` rejects
            // any trimming region, so it can never reach the emitter.)
            Instruction::Line { .. } => {}

            Instruction::TestHeap { heap_need, .. } => {
                if block_terminated {
                    continue;
                }
                let failure = if rec.is_some() || process_mode {
                    HeapNeedFailure::Existing(deopt_block)
                } else {
                    HeapNeedFailure::LeafResume {
                        resume_ip: process_source_ip(source_ips, idx),
                        y_len: process_y_len(y_depth, idx),
                    }
                };
                emit_heap_need_check(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    *heap_need,
                    false,
                    failure,
                    &lattice,
                    inline_unwind,
                );
                block_terminated = false;
            }

            Instruction::Label { n } => {
                let new_block = state.label_blocks[&(inst_id, *n)];
                let is_loop_header = loop_header_key == Some((inst_id, *n));
                let is_fused_tail_target = rec
                    .as_ref()
                    .is_some_and(|r| r.fused_tail_labels.contains(n));
                let is_fused_tail_body = rec
                    .as_ref()
                    .is_some_and(|r| !r.fused_tail_labels.is_empty());
                let is_fused_call_target = rec
                    .as_ref()
                    .is_some_and(|r| r.fused_call_labels.contains(n));
                let is_fused_call_body = rec
                    .as_ref()
                    .is_some_and(|r| !r.fused_call_labels.is_empty());
                let delay_seal = is_loop_header
                    || is_fused_tail_target
                    || is_fused_tail_body
                    || is_fused_call_target
                    || is_fused_call_body;
                let fused_tail_arity = rec.as_ref().and_then(|r| {
                    is_fused_tail_target
                        .then(|| r.members.get(n).map(|(_, arity, _)| *arity as usize))
                        .flatten()
                });
                let typed_label_y_len = typed_label_y_lens.get(n).copied();
                let raw_label_arity = if typed_hot_state {
                    None
                } else if is_loop_header && loop_lattice_on {
                    Some(self_loop.arity as usize)
                } else if raw_lattice_labels.contains(n) {
                    raw_lattice_label_arity
                } else {
                    fused_tail_arity
                };
                if !block_terminated {
                    if let Some(y_len) = typed_label_y_len {
                        let mut args = Vec::with_capacity(3 + usize::from(y_len > 0));
                        args.push(BlockArg::from(typed_hot_x0_value(
                            builder,
                            frame_ptr,
                            deopt_block,
                            &lattice,
                        )));
                        if y_len > 0 {
                            args.push(BlockArg::from(typed_hot_y0_value(&lattice)));
                        }
                        args.push(BlockArg::from(typed_budget.value(builder)));
                        args.push(BlockArg::from(typed_hot_cont_len_value(typed_cont_len)));
                        builder.ins().jump(new_block, &args);
                    } else if let Some(arity) = raw_label_arity {
                        if is_loop_header && loop_lattice_on {
                            // Loop-header PHI: one i64 block param per
                            // accumulator. The entry edge guards each
                            // accumulator is fixnum; the backedge edge supplies
                            // the raw value from the lattice.
                            for _ in 0..arity {
                                builder.append_block_param(new_block, I64);
                            }
                            let mut entry_vals = Vec::with_capacity(arity);
                            for i in 0..arity {
                                entry_vals.push(emit_guarded_x_fixnum_value(
                                    builder,
                                    frame_ptr,
                                    deopt_block,
                                    i,
                                ));
                            }
                            let entry_args: Vec<BlockArg> =
                                entry_vals.into_iter().map(BlockArg::from).collect();
                            builder.ins().jump(new_block, &entry_args);
                        } else {
                            let mut args = raw_lattice_x_branch_args(
                                builder,
                                frame_ptr,
                                deopt_block,
                                arity,
                                &lattice,
                            );
                            if raw_tail_budget_state {
                                args.push(BlockArg::from(raw_tail_budget.value(builder)));
                            }
                            builder.ins().jump(new_block, &args);
                        }
                    } else {
                        builder.ins().jump(new_block, &[]);
                    }
                }
                builder.switch_to_block(new_block);
                // Defer sealing the self-tail loop header (the backedge adds a
                // second predecessor later) and fused tail-cycle labels;
                // `seal_all_blocks` seals them at the end.
                if !delay_seal {
                    builder.seal_block(new_block);
                }
                if let Some(y_len) = typed_label_y_len {
                    let params = builder.block_params(new_block);
                    typed_budget.set(Some(params[1 + usize::from(y_len > 0)]));
                    typed_cont_len = Some(params[2 + usize::from(y_len > 0)]);
                    // A label / loop-head carries a GROWTH length (the descend
                    // jump threads the just-pushed length here), not a popped one.
                    typed_cont_len_popped = false;
                }
                // #207 EXACT: charge the label's own dispatch cost into ITS block
                // (control has just landed here), so a label reached on only one arm
                // is charged only on that arm and a merge label is charged once per
                // run -- exactly as the interpreter charges the label when it reaches
                // it. Unconditional: a reached label always executes (a dead label
                // block is DCE'd along with its charge). Off in S3b / recursion.
                if charge {
                    let cost = StandardCost::cost(instr) as i32;
                    if typed_hot_state {
                        typed_budget.charge(cost);
                    } else if raw_tail_budget_state {
                        raw_tail_budget.charge(cost);
                    } else {
                        charge_reductions(builder, frame_ptr, cost);
                    }
                }
                block_terminated = false;
                // Populate the lattice from the PHI params (the raw SSA values
                // for x[0..arity] at the loop header). Subsequent fixnum-arith
                // ops read these directly, eliding load + guard + extract.
                if let Some(y_len) = typed_label_y_len {
                    lattice.active = true;
                    LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    clear_lattice_values(&mut lattice);
                    let params = builder.block_params(new_block);
                    set_lattice_x(&mut lattice, 0, params[0]);
                    if y_len > 0 {
                        set_lattice_y(&mut lattice, 0, params[1]);
                    }
                } else if let Some(arity) = raw_label_arity {
                    lattice.active = true;
                    LATTICE_ACTIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    clear_lattice_values(&mut lattice);
                    let params = builder.block_params(new_block);
                    for (i, &param) in params.iter().take(arity).enumerate() {
                        set_lattice_x(&mut lattice, i, param);
                    }
                    if raw_tail_budget_state {
                        raw_tail_budget.set(Some(params[arity]));
                    }
                }
            }

            Instruction::FuncInfo { .. }
                // Reaching FuncInfo at runtime = no clause matched. Leaf mode
                // returns DEOPT (re-run raises function_clause); recursion mode
                // UNWINDS at this ip (the reconstructed interp run raises the
                // function_clause with the faithful recursive stacktrace). A
                // FuncInfo never actually appears in a head slice (the slice ends
                // before the next prologue), so this is defensive either way.
                if !block_terminated => {
                    if rec.is_some() || process_mode {
                        builder.ins().jump(deopt_block, &[]);
                    } else {
                        let v = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
                        builder.ins().return_(&[v]);
                    }
                    block_terminated = true;
                }

            Instruction::Return
                if !block_terminated => {
                    if let Some(return_block) = fused_return_block {
                        if typed_hot_state {
                            let raw = lattice.vals.get(&0).copied().unwrap_or_else(|| {
                                emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0)
                            });
                            let fcalls = typed_budget.value(builder);
                            let cont_len = typed_hot_cont_len_value(typed_cont_len);
                            builder.ins().jump(
                                return_block,
                                &[
                                    BlockArg::from(raw),
                                    BlockArg::from(fcalls),
                                    BlockArg::from(cont_len),
                                ],
                            );
                            clear_lattice_values(&mut lattice);
                        } else {
                            builder.ins().jump(return_block, &[]);
                        }
                    } else {
                        match cont {
                            // Head region: a real return from the whole native body.
                            None => {
                                if inst_id == 0
                                    && let Some(capture) = diagnostics.as_deref_mut()
                                {
                                    let offset = process_source_ip(source_ips, idx);
                                    let epilogue = capture
                                        .synthetic(SyntheticSourceKind::Epilogue, Some(offset));
                                    capture.exit(epilogue, NativeExitKind::Return);
                                    capture.set_synthetic_source(
                                        builder,
                                        SyntheticSourceKind::Epilogue,
                                        Some(offset),
                                    );
                                }
                                if raw_tail_budget_state {
                                    let fcalls = raw_tail_budget.value(builder);
                                    emit_store_fcalls(builder, frame_ptr, fcalls);
                                }
                                let v = builder.ins().iconst(I64, JITFRAME_OK as i64);
                                builder.ins().return_(&[v]);
                            }
                            // Inlined callee (S3a): jump to the caller's post-call
                            // continuation block instead of returning natively.
                            Some(cont_block) => {
                                builder.ins().jump(cont_block, &[]);
                            }
                        }
                    }
                    block_terminated = true;
                }

            Instruction::Move { src, dst } => {
                if block_terminated {
                    continue;
                }
                if typed_hot_state
                    && let (Operand::Register(Register::X(src_x)), Register::Y(0)) = (src, *dst)
                {
                    let raw = lattice
                        .vals
                        .get(&(*src_x as usize))
                        .copied()
                        .unwrap_or_else(|| {
                            emit_guarded_x_fixnum_value(
                                builder,
                                frame_ptr,
                                deopt_block,
                                *src_x as usize,
                            )
                        });
                    let lower = lattice.x_lower_bounds.get(&(*src_x as usize)).copied();
                    set_lattice_y_with_lower(&mut lattice, 0, raw, lower);
                    block_terminated = false;
                    continue;
                }
                if inline_immediate_y_frame
                    && let (Operand::Register(Register::X(src_x)), Register::Y(dst_y)) = (src, *dst)
                {
                    let raw = lattice.vals.get(&(*src_x as usize)).copied();
                    let lower = lattice.x_lower_bounds.get(&(*src_x as usize)).copied();
                    emit_inline_move_x_y_immediate(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        *src_x as usize,
                        dst_y as usize,
                        &lattice,
                    );
                    if let Some(raw) = raw {
                        set_lattice_y_with_lower(&mut lattice, dst_y as usize, raw, lower);
                    } else {
                        remove_lattice_y(&mut lattice, dst_y as usize);
                    }
                    block_terminated = false;
                    continue;
                }
                // Lattice propagation: when the lattice is active, a Move
                // `X(s) -> X(d)` where s has a known raw SSA value, or a
                // fixnum literal -> X(d), elides the slab write (the boxed
                // value is written lazily at the backedge flush or a non-
                // lattice read). The raw SSA value is carried in the lattice so
                // the next fixnum-arith op reads it directly.
                if lattice.active {
                    if let Register::X(d) = *dst {
                        let d = d as usize;
                        let propagated = match src {
                            Operand::Register(Register::X(s)) => {
                                let s = *s as usize;
                                lattice.vals.get(&s).copied().map(|v| {
                                    let lower = lattice.x_lower_bounds.get(&s).copied();
                                    set_lattice_x_with_lower(&mut lattice, d, v, lower);
                                })
                            }
                            Operand::Register(Register::Y(s)) => {
                                let s = *s as usize;
                                lattice.y_vals.get(&s).copied().map(|v| {
                                    let lower = lattice.y_lower_bounds.get(&s).copied();
                                    set_lattice_x_with_lower(&mut lattice, d, v, lower);
                                })
                            }
                            Operand::Literal(t) => t.as_small().map(|n| {
                                let v = builder.ins().iconst(I64, n);
                                set_lattice_x_with_lower(&mut lattice, d, v, Some(n));
                            }),
                        };
                        if propagated.is_some() {
                            block_terminated = false;
                            continue;
                        }
                        // Not propagatable: flush, then emit the real Move so
                        // the slab is coherent for the shim.
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                        emit_move(
                            builder, state, module, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                        )?;
                        block_terminated = false;
                        continue;
                    }
                    if let Register::Y(d) = *dst {
                        let d = d as usize;
                        if let Operand::Register(Register::X(s)) = src
                            && let Some(&raw) = lattice.vals.get(&(*s as usize))
                        {
                            let lower = lattice.x_lower_bounds.get(&(*s as usize)).copied();
                            emit_inline_move_x_y_immediate(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                *s as usize,
                                d,
                                &lattice,
                            );
                            set_lattice_y_with_lower(&mut lattice, d, raw, lower);
                            block_terminated = false;
                            continue;
                        }
                        if let Operand::Register(Register::Y(s)) = src
                            && let Some(&raw) = lattice.y_vals.get(&(*s as usize))
                        {
                            let lower = lattice.y_lower_bounds.get(&(*s as usize)).copied();
                            set_lattice_y_with_lower(&mut lattice, d, raw, lower);
                            block_terminated = false;
                            continue;
                        }
                        if let Operand::Literal(t) = src
                            && let Some(n) = t.as_small()
                        {
                            let raw = builder.ins().iconst(I64, n);
                            set_lattice_y_with_lower(&mut lattice, d, raw, Some(n));
                            emit_move(
                                builder, state, module, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                            )?;
                            block_terminated = false;
                            continue;
                        }
                    }
                    // dst is Y with a non-raw source: only an X source is read
                    // from the X slab, and only that source slot must be
                    // coherent. Do not flush unrelated raw X facts.
                    if let Operand::Register(Register::X(s)) = src {
                        flush_lattice_x(
                            builder,
                            helper_abi,
                            frame_ptr,
                            ctx_ptr,
                            zero,
                            &lattice,
                            *s as usize,
                        );
                    }
                }
                emit_move(
                    builder, state, module, helper_abi, frame_ptr, ctx_ptr, zero, src, *dst,
                )?;
            }

            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                if block_terminated {
                    continue;
                }
                let heap_need = match instr {
                    Instruction::Allocate { .. } => 0,
                    Instruction::AllocateHeap { heap_need, .. } => *heap_need,
                    _ => unreachable!(),
                };
                let combined_need = heap_need
                    .saturating_add(u32::from(*stack_need))
                    .saturating_add(1);
                let failure = if rec.is_some() || process_mode {
                    HeapNeedFailure::Existing(deopt_block)
                } else {
                    HeapNeedFailure::LeafResume {
                        resume_ip: process_source_ip(source_ips, idx),
                        y_len: process_y_len(y_depth, idx),
                    }
                };
                emit_heap_need_check(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    combined_need,
                    typed_hot_state && heap_need == 0 && *stack_need == 1,
                    failure,
                    &lattice,
                    inline_unwind,
                );
                if typed_hot_state && *stack_need == 1 {
                    block_terminated = false;
                    continue;
                }
                if lattice.active {
                    clear_lattice_y(&mut lattice);
                }
                if inline_immediate_y_frame && *stack_need == 1 {
                    emit_inline_allocate_one(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        &lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                let n = builder.ins().iconst(I64, *stack_need as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Allocate,
                    frame_ptr,
                    ctx_ptr,
                    n,
                    zero,
                    zero
                );
                // If allocate returns nonzero: deopt. Keep the lattice live on
                // the success path: `shim_allocate` only touches the Y stack and
                // does not observe X. The deopt path flushes first because the
                // interpreter resumes at the allocate instruction and expects
                // prior X writes to be present in the slab.
                let cont = builder.create_block();
                if lattice.active {
                    let fail = builder.create_block();
                    builder.ins().brif(ret, fail, &[], cont, &[]);
                    builder.seal_block(fail);
                    builder.switch_to_block(fail);
                    store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, &lattice);
                    builder.ins().jump(deopt_block, &[]);
                } else {
                    builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                }
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::Deallocate { n } => {
                if block_terminated {
                    continue;
                }
                if typed_hot_state && *n == 1 {
                    adjust_native_stack_words(builder, frame_ptr, -2);
                    clear_lattice_y(&mut lattice);
                    block_terminated = false;
                    continue;
                }
                if inline_immediate_y_frame && *n == 1 {
                    emit_inline_deallocate_one(builder, helper_abi, frame_ptr, ctx_ptr, zero);
                    clear_lattice_y(&mut lattice);
                    block_terminated = false;
                    continue;
                }
                let nv = builder.ins().iconst(I64, *n as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Deallocate,
                    frame_ptr,
                    ctx_ptr,
                    nv,
                    zero,
                    zero
                );
                clear_lattice_y(&mut lattice);
            }

            Instruction::InitYregs { regs } => {
                if block_terminated {
                    continue;
                }
                let nil_ptr = state.pin_literal(Term::nil());
                let np = load_material_address(builder, ctx_ptr, nil_ptr);
                for &yi in regs {
                    let d = builder.ins().iconst(I64, yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveLiteralY,
                        frame_ptr,
                        ctx_ptr,
                        np,
                        d,
                        zero
                    );
                }
            }

            Instruction::GcBif2 {
                fail,
                bif,
                a,
                b,
                dst,
                ..
            }
            | Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum fast path: `erlang:+`/`erlang:-`/`erlang:*` with
                // an X-register destination become inline fixnum-guarded native
                // `iadd`/`isub`/`imul` + an inline fixnum store fast path,
                // skipping the `shim_bif2` BIF dispatch. A guard miss deopts the
                // whole region (a non-fixnum operand is a specialization miss,
                // not a BEAM guard failure); `Mul` also deopts when the product
                // overflows i64 (the interp builds the bignum). Div/Rem stay on
                // the generic path (they raise on a 0 divisor). When the unboxed
                // lattice is active (self-tail loop body), the result is kept
                // raw across the op boundary instead of being re-boxed.
                if let Register::X(dst_x) = dst
                    && let Some(op) = bif_table.int_fast_op(*bif)
                    && matches!(
                        op,
                        IntFastOp::Add
                            | IntFastOp::Sub
                            | IntFastOp::Mul
                            | IntFastOp::Band
                            | IntFastOp::Bor
                            | IntFastOp::Bxor
                    )
                    && let (Some(fa), Some(fb)) =
                        (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let runtime_guard = [&fa, &fb].into_iter().any(|operand| match operand {
                        FixnumOperand::XReg(index) => !lattice.vals.contains_key(index),
                        FixnumOperand::YReg(index) => !lattice.y_vals.contains_key(index),
                        FixnumOperand::LitValue(_) => false,
                    });
                    let overflow_guard = match op {
                        IntFastOp::Add => lattice.active,
                        IntFastOp::Sub => {
                            lattice.active && !sub_literal_cannot_overflow(&lattice, &fa, &fb)
                        }
                        IntFastOp::Mul => true,
                        _ => false,
                    };
                    let mut diagnostic_machine_sources = None;
                    if inst_id == 0
                        && let Some(capture) = diagnostics.as_deref_mut()
                    {
                        let offset = process_source_ip(source_ips, idx);
                        let guard = capture.synthetic(SyntheticSourceKind::Guard, Some(offset));
                        if runtime_guard {
                            capture.guard(guard, NativeGuardKind::SmallInteger);
                        }
                        if overflow_guard {
                            capture.guard(guard, NativeGuardKind::Overflow);
                        }
                        if runtime_guard || overflow_guard {
                            let deopt = capture.synthetic(SyntheticSourceKind::Deopt, Some(offset));
                            capture.exit(deopt, NativeExitKind::Deopt);
                            diagnostic_machine_sources = Some(DiagnosticMachineSources {
                                guard: SourceLoc::new(guard.cranelift_bits()),
                                deopt: SourceLoc::new(deopt.cranelift_bits()),
                                beam: SourceLoc::new(capture.beam(offset).cranelift_bits()),
                            });
                        }
                    }
                    emit_fixnum_arith(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        op,
                        &fa,
                        &fb,
                        *dst_x as usize,
                        &mut lattice,
                        diagnostic_machine_sources,
                    );
                    block_terminated = false;
                    continue;
                }
                if let Register::X(dst_x) = dst
                    && let Some(op) = bif_table.int_fast_op(*bif)
                    && let Some(cc) = fixnum_cmp_cc(op)
                    && let (Some(fa), Some(fb)) =
                        (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    emit_fixnum_cmp_bool(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        cc,
                        &fa,
                        &fb,
                        *dst_x as usize,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                // Generic BIF path: the operands are read from the X slab by
                // `shim_bif2`, so any lattice-held value must be flushed first
                // (its slab occupant is stale).
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let (ai, bi) = materialize_two(
                    state, module, builder, helper_abi, frame_ptr, ctx_ptr, zero, a, b,
                )?;
                let bif_v = builder.ins().iconst(I64, bif.0 as i64);
                let ab_packed = builder.ins().iconst(I64, ((ai as i64) << 16) | (bi as i64));
                // Allocate a per-call-site scratch slot (A.10 fix): consecutive
                // Bif2/GcBif2 instructions with Y destinations each get a distinct
                // slot so they cannot alias each other's intermediate X-register value.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                // Pack guarded flag into bits 16+ of dst.
                // guarded = fail.0 != 0 (fail label of 0 means unguarded/always-raises).
                let guarded_bit: i64 = if fail.0 != 0 { 1 << 16 } else { 0 };
                let dst_v = builder.ins().iconst(I64, (di as i64) | guarded_bit);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Bif2,
                    frame_ptr,
                    ctx_ptr,
                    bif_v,
                    ab_packed,
                    dst_v
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, *yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::GcBif1 {
                fail, bif, a, dst, ..
            }
            | Instruction::Bif1 { fail, bif, a, dst } => {
                if block_terminated {
                    continue;
                }
                let ai = materialize_one(
                    state, module, builder, helper_abi, frame_ptr, ctx_ptr, zero, a,
                )?;
                let bif_v = builder.ins().iconst(I64, bif.0 as i64);
                let av = builder.ins().iconst(I64, ai as i64);
                // Allocate a per-call-site scratch slot (A.10 fix): same counter
                // as Bif2 to keep all BIF-with-Y-dst operations from sharing a slot.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let guarded_bit: i64 = if fail.0 != 0 { 1 << 16 } else { 0 };
                let dst_v = builder.ins().iconst(I64, (di as i64) | guarded_bit);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::Bif1,
                    frame_ptr,
                    ctx_ptr,
                    bif_v,
                    av,
                    dst_v
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, *yi as i64);
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::IsEqExact { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 exact integer equality: two classifiable integer
                // operands compare as raw signed i64 values. A non-fixnum slab
                // operand is a specialization miss, so deopt rather than
                // branching to the fail label; exact equality over atoms, floats,
                // and heap terms stays on the interpreter path. This lets
                // self-tail loop headers like `N =:= 0` keep the raw lattice
                // values live instead of flushing every iteration.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::Equal,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, module, a)?;
                let be = encode_cmp_operand(state, module, b)?;
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsEqExact,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: equal (continue), ret==0: branch to fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsGe { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum comparison fast path (increment 2): both operands
                // fixnum -> inline signed `icmp` + branch, skipping `shim_is_ge`.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::SignedGreaterThanOrEqual,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, module, a)?;
                let be = encode_cmp_operand(state, module, b)?;
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsGe,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsLt { fail, a, b } => {
                if block_terminated {
                    continue;
                }
                // Tier-2 fixnum comparison fast path (increment 2): both operands
                // fixnum -> inline signed `icmp` + branch, skipping `shim_is_lt`.
                if let (Some(fa), Some(fb)) =
                    (classify_fixnum_operand(a), classify_fixnum_operand(b))
                {
                    let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                    let fail_args = if typed_hot_state {
                        typed_hot_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &typed_label_y_lens,
                            &lattice,
                            &mut typed_budget,
                            typed_cont_len,
                        )
                    } else if let Some(arity) = raw_lattice_label_arity {
                        raw_lattice_label_branch_args(
                            builder,
                            frame_ptr,
                            deopt_block,
                            *fail,
                            &raw_lattice_labels,
                            arity,
                            &lattice,
                            if raw_tail_budget_state {
                                Some(&mut raw_tail_budget)
                            } else {
                                None
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    emit_fixnum_cmp(
                        builder,
                        frame_ptr,
                        deopt_block,
                        fail_block,
                        &fail_args,
                        IntCC::SignedLessThan,
                        &fa,
                        &fb,
                        &mut lattice,
                    );
                    block_terminated = false;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ae = encode_cmp_operand(state, module, a)?;
                let be = encode_cmp_operand(state, module, b)?;
                let av = emit_material_operand(builder, ctx_ptr, ae);
                let bv = emit_material_operand(builder, ctx_ptr, be);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsLt,
                    frame_ptr,
                    ctx_ptr,
                    av,
                    bv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::IsInteger { fail, src } => {
                if block_terminated {
                    continue;
                }
                let source_offset = process_source_ip(source_ips, idx);
                // Type-chunk consumer (plumbing Step 2a): when the compiler
                // proved `src` is an integer, the whole runtime test is
                // statically true -- elide it exactly like the
                // `Operand::Literal(t) if t.is_integer()` arm below, generalising
                // that compile-time elision to a proven fact. The side table
                // carries only version-TRUSTED facts (gated at lowering), so a
                // present fact is safe to trust; a wrong fact would be a wrong
                // VALUE, never an unsafe access. The lattice is untouched (a
                // no-op guard neither reads nor perturbs the raw-value tracking,
                // matching the lattice fast-path `continue`s just below).
                if module
                    .operand_type_facts
                    .get(source_offset, OperandRole::Src)
                    .is_some_and(|f| f.proves_integer())
                {
                    if inst_id == 0
                        && let Some(capture) = diagnostics.as_deref_mut()
                    {
                        capture.consume_fact(source_offset, OperandRole::Src);
                    }
                    block_terminated = false;
                    continue;
                }
                if lattice.active {
                    match classify_fixnum_operand(src) {
                        Some(FixnumOperand::XReg(i)) if lattice.vals.contains_key(&i) => {
                            block_terminated = false;
                            continue;
                        }
                        Some(FixnumOperand::YReg(i)) if lattice.y_vals.contains_key(&i) => {
                            block_terminated = false;
                            continue;
                        }
                        Some(FixnumOperand::LitValue(_)) => {
                            block_terminated = false;
                            continue;
                        }
                        _ => {}
                    }
                    flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                }
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                match src {
                    Operand::Register(Register::X(x)) => {
                        // Inline fixnum fast path: 3 instructions (load tag +
                        // compare) vs a full C-ABI shim call. The overwhelming
                        // common case (fixnum) takes the fast path; BigInt and
                        // other boxed integers fall back to the shim.
                        let x_base = builder.ins().load(
                            I64,
                            MemFlagsData::trusted(),
                            frame_ptr,
                            X_REGS_OFFSET,
                        );
                        let word = builder.ins().load(
                            I64,
                            MemFlagsData::trusted(),
                            x_base,
                            (*x as usize * 8) as i32,
                        );
                        let tag = builder.ins().band_imm(word, TAG_MASK as i64);
                        let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
                        let pass_block = builder.create_block();
                        let shim_block = builder.create_block();
                        builder.ins().brif(is_fix, pass_block, &[], shim_block, &[]);
                        // Shim fallback: handles BigInt and any other integer
                        // representation that is not a raw fixnum tag.
                        builder.switch_to_block(shim_block);
                        builder.seal_block(shim_block);
                        let e = encode_cmp_operand(state, module, src)?;
                        let v_enc = emit_material_operand(builder, ctx_ptr, e);
                        let ret = call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::IsInteger,
                            frame_ptr,
                            ctx_ptr,
                            v_enc,
                            zero,
                            zero
                        );
                        builder.ins().brif(ret, pass_block, &[], fail_block, &[]);
                        builder.switch_to_block(pass_block);
                        builder.seal_block(pass_block);
                        block_terminated = false;
                    }
                    Operand::Literal(t) => {
                        // Compile-time known type: skip the runtime check.
                        if matches!(**t, ModuleValue::Small(_)) {
                            block_terminated = false;
                        } else {
                            builder.ins().jump(fail_block, &[]);
                            block_terminated = true;
                        }
                    }
                    _ => {
                        // Y-register or other: original shim path.
                        let e = encode_cmp_operand(state, module, src)?;
                        let v_enc = emit_material_operand(builder, ctx_ptr, e);
                        let ret = call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::IsInteger,
                            frame_ptr,
                            ctx_ptr,
                            v_enc,
                            zero,
                            zero
                        );
                        let cont = builder.create_block();
                        builder.ins().brif(ret, cont, &[], fail_block, &[]);
                        builder.seal_block(cont);
                        builder.switch_to_block(cont);
                        block_terminated = false;
                    }
                }
            }

            Instruction::IsAtom { fail, src } => {
                if block_terminated {
                    continue;
                }
                let e = encode_cmp_operand(state, module, src)?;
                let v = emit_material_operand(builder, ctx_ptr, e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsAtom,
                    frame_ptr,
                    ctx_ptr,
                    v,
                    zero,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // Additional single-operand type-test predicates. Same shape and
            // codegen as IsInteger / IsAtom: encode the source operand, call
            // the matching predicate shim (which mirrors the interpreter's
            // `dispatch::guards::is_*` semantics exactly -- BEAM-identical), and
            // branch to the fail label when the shim returns 0. The src is
            // encoded with `encode_process_operand` (X / Y / literal); all
            // shims decode it via `decode_operand`, which handles every case.
            // W3b admits `is_tuple` on a Y operand (a Y-saved tuple guard-tested
            // after a call -- the `keywalk` shape); the rest still deopt a
            // Y-register src in the pre-scan, so for those `src` is only ever
            // X / literal, where `encode_process_operand` is byte-identical to
            // the prior `encode_cmp_operand`.
            Instruction::IsPid { fail, src }
            | Instruction::IsList { fail, src }
            | Instruction::IsNil { fail, src }
            | Instruction::IsNonemptyList { fail, src }
            | Instruction::IsTuple { fail, src }
            | Instruction::IsMap { fail, src }
            | Instruction::IsFloat { fail, src }
            | Instruction::IsNumber { fail, src }
            | Instruction::IsBinary { fail, src }
            | Instruction::IsReference { fail, src }
            | Instruction::IsPort { fail, src }
            | Instruction::IsFunction { fail, src }
            | Instruction::IsBoolean { fail, src }
            | Instruction::IsBitstring { fail, src } => {
                if block_terminated {
                    continue;
                }
                let helper = match instr {
                    Instruction::IsPid { .. } => NativeHelper::IsPid,
                    Instruction::IsList { .. } => NativeHelper::IsList,
                    Instruction::IsNil { .. } => NativeHelper::IsNil,
                    Instruction::IsNonemptyList { .. } => NativeHelper::IsNonemptyList,
                    Instruction::IsTuple { .. } => NativeHelper::IsTuple,
                    Instruction::IsMap { .. } => NativeHelper::IsMap,
                    Instruction::IsFloat { .. } => NativeHelper::IsFloat,
                    Instruction::IsNumber { .. } => NativeHelper::IsNumber,
                    Instruction::IsBinary { .. } => NativeHelper::IsBinary,
                    Instruction::IsReference { .. } => NativeHelper::IsReference,
                    Instruction::IsPort { .. } => NativeHelper::IsPort,
                    Instruction::IsFunction { .. } => NativeHelper::IsFunction,
                    Instruction::IsBoolean { .. } => NativeHelper::IsBoolean,
                    Instruction::IsBitstring { .. } => NativeHelper::IsBitstring,
                    // The outer pattern restricts `instr` to exactly the
                    // type-test variants above; no other case is reachable.
                    _ => unreachable!("type-test arm reached with non-type-test instruction"),
                };
                let e = encode_process_operand(state, module, src)?;
                let v = emit_material_operand(builder, ctx_ptr, e);
                let ret = call_helper!(
                    builder, helper_abi, helper, frame_ptr, ctx_ptr, v, zero, zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: predicate holds (continue), ret==0: branch to fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_function2 {fail, src, arity}` -- a fun of EXACTLY `arity` args.
            // Two-operand: both `src` and the literal-`Int` `arity` ride the
            // standard operand encoding and are decoded in `shim_is_function2`.
            // The pre-scan deopts a Y-register src/arity (encode_cmp_operand
            // handles only X-reg + literal), so here both are X/literal.
            Instruction::IsFunction2 { fail, src, arity } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let ar_e = encode_cmp_operand(state, module, arity)?;
                let av = emit_material_operand(builder, ctx_ptr, ar_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsFunction2,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `test_arity {fail, src, arity}` -- src is a tuple of EXACTLY
            // `arity` elements (a view-only length check; no element access ->
            // no GC safepoint). `arity` is the instruction's literal `u32` field,
            // passed straight as the shim's third argument. W3b admits a
            // Y-register src (the `keywalk` shape's post-call `test_arity {y}`);
            // `encode_process_operand` routes X / Y / literal, and
            // `shim_test_arity` decodes all three via `decode_operand`.
            Instruction::TestArity { fail, src, arity } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_process_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let av = builder.ins().iconst(I64, *arity as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::TestArity,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // Read-only data access (S1a): read one element out of a tuple/cons
            // into an X-register. Alloc-free -> no GC safepoint. On a shape
            // mismatch the shim returns 1 and we branch to deopt_block: the
            // runtime re-runs the leaf function in the interpreter from the
            // original args, raising the faithful badmatch/badarg. Y src/dst are
            // deopted by the pre-scan, so dst is always an X-register here.
            Instruction::GetTupleElement { src, index, dst } => {
                if block_terminated {
                    continue;
                }
                // W3: a Y-register src decodes directly (`encode_process_operand`
                // -> the shim's `decode_operand` reads a Y slot); a Y-register dst
                // is written into a per-call-site scratch X slot, then copied to
                // its Y slot via `shim_move_x_y` -- the identical shim-spill
                // mechanic get_list/put_list already ship, applied to the tuple
                // read.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let src_e = encode_process_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let iv = builder.ins().iconst(I64, *index as i64);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetTupleElement,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    iv,
                    dv
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, i64::from(*yi));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            Instruction::GetHd { src, dst } | Instruction::GetTl { src, dst } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let helper = match instr {
                    Instruction::GetHd { .. } => NativeHelper::GetHd,
                    Instruction::GetTl { .. } => NativeHelper::GetTl,
                    _ => unreachable!("outer pattern restricts to GetHd/GetTl"),
                };
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder, helper_abi, helper, frame_ptr, ctx_ptr, sv, dv, zero
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::GetList { src, hd, tl } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                // Pack (hd << 32) | tl into one argument slot; each 32-bit field
                // carries a Y-destination flag in its top bit (recursion mode's
                // saved-head cons pattern writes the head to a Y slot). The leaf
                // path only reaches here with X destinations, so the flag is
                // clear there and the shim takes the X-write arm.
                let packed =
                    ((encode_get_list_dst(*hd) as u64) << 32) | (encode_get_list_dst(*tl) as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetList,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    pv,
                    zero
                );
                let cont = builder.create_block();
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_map_elements {fail, src, [(key, dst)]}` -- ALL-OR-NOTHING
            // multi-key map read. The (key, dst) pairs are retained FLAT
            // (`[key_enc, dst_idx, ...]`); the shim resolves all keys (across both
            // map reps), writes all on success (ret 0 -> continue) or branches to
            // fail on any miss / non-map (ret 1). View-only -> no GC safepoint.
            // Y src / key / dst deopted by the pre-scan.
            // `has_map_fields {fail, src, [key]}` -- a guard: src is a map with
            // EVERY key present (continue) else fail. View-only -> no GC
            // safepoint. Keys project to a runtime `&[u64]` slice. Y src/key deopted.
            Instruction::HasMapFields { fail, src, keys } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let encs: Vec<MaterialOperand> =
                    keys.iter()
                        .map(|key| encode_cmp_operand(state, module, key))
                        .collect::<Result<Vec<_>, JitError>>()?;
                let count = keys.len() as u64;
                let kptr = state.pin_encodings(encs);
                let kpv = load_material_address(builder, ctx_ptr, kptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::HasMapFields,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    kpv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: all keys present (continue); ret==0: miss/non-map -> fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            Instruction::GetMapElements { fail, src, pairs } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(pairs.len() * 2);
                for (key_op, dst) in pairs {
                    let ke = encode_cmp_operand(state, module, key_op)?;
                    let di = match dst {
                        Register::X(i) => *i as u64,
                        Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                    };
                    flat.push(ke);
                    flat.push(MaterialOperand::immediate(di));
                }
                let count = pairs.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetMapElements,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    pv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==0: all keys found (continue); ret==1: miss/non-map -> fail.
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // --- Native-record READ / type-test opcodes (OTP 29 typed records).
            // Each calls a shim that reads the record instance via the interp's own
            // `dreamvm-term` accessors (mirrors `op_is_*` / `op_get_record_*`); all
            // are view-only (a dst write only on clean success) -> no GC safepoint.
            // `put_record` (opcode 189, construction) allocates and stays on the
            // interpreter DEOPT path (`unsupported_name` -> "PutRecord-alloc").
            //
            // `is_any_native_record {fail, src}` -- guard: src is a native record.
            Instruction::IsAnyNativeRecord { fail, src } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsAnyNativeRecord,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    zero,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==1: is a record (continue); ret==0: not a record -> fail.
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_native_record {fail, rec, module, name}` -- guard: rec is the
            // native record `name` defined in `module`. module/name ride the
            // literal-operand encoding (material-backed atom `Term`s), decoded in the shim.
            Instruction::IsNativeRecord {
                fail,
                rec,
                module: rec_module,
                name,
            } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, module, rec)?;
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let mod_e = encode_cmp_operand(state, module, rec_module)?;
                let mv = emit_material_operand(builder, ctx_ptr, mod_e);
                let name_e = encode_cmp_operand(state, module, name)?;
                let nv = emit_material_operand(builder, ctx_ptr, name_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsNativeRecord,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    mv,
                    nv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_record_elements {fail, rec, [(field, dst)]}` -- ALL-OR-NOTHING
            // multi-field read. Field atoms + dst indices are retained FLAT
            // (`[field_enc, dst_idx, ...]`); ret 0 -> all written (continue),
            // ret 1 -> non-record / missing field -> branch to fail (no writes).
            // Same shape as `get_map_elements`.
            Instruction::GetRecordElements {
                fail,
                rec,
                elements,
            } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, module, rec)?;
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(elements.len() * 2);
                for (field_op, dst) in elements {
                    let fe = encode_cmp_operand(state, module, field_op)?;
                    let di = match dst {
                        Register::X(i) => *i as u64,
                        Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                    };
                    flat.push(fe);
                    flat.push(MaterialOperand::immediate(di));
                }
                let count = elements.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let cv = builder.ins().iconst(I64, count as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetRecordElements,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    pv,
                    cv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret==0: all fields found (continue); ret==1: miss/non-record -> fail.
                builder.ins().brif(ret, fail_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_record_accessible {fail, rec, scope}` -- guard: rec's fields are
            // accessible in `scope` (external -> exported; wildcard -> exported or
            // same-module). scope is an atom literal; the shim reads the current
            // module name from `JitFrame.module`.
            Instruction::IsRecordAccessible { fail, rec, scope } => {
                if block_terminated {
                    continue;
                }
                let rec_e = encode_cmp_operand(state, module, rec)?;
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let scope_e = encode_cmp_operand(state, module, scope)?;
                let scv = emit_material_operand(builder, ctx_ptr, scope_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsRecordAccessible,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    scv,
                    zero
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `get_record_field {fail, rec, id, field, dst}` -- single-field read.
            // id + field are retained FLAT as `[id_enc, field_enc]`; ret 0 -> dst written
            // (continue), ret 1 -> non-record / id-mismatch / missing field ->
            // DEOPT (the interpreter re-runs and raises badrecord/badfield or
            // branches to `fail`). Pure up to the single success write, so the
            // whole-region re-run is sound -- same deopt-on-failure discipline as
            // `get_tuple_element`. `fail` is handled by the interpreter on re-run,
            // so the codegen ignores it and deopts uniformly on any failure.
            Instruction::GetRecordField {
                fail: _,
                rec,
                id,
                field,
                dst,
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let rec_e = encode_cmp_operand(state, module, rec)?;
                let rv = emit_material_operand(builder, ctx_ptr, rec_e);
                let id_e = encode_cmp_operand(state, module, id)?;
                let field_e = encode_cmp_operand(state, module, field)?;
                let idf_ptr = state.pin_encodings(vec![id_e, field_e]);
                let iv = load_material_address(builder, ctx_ptr, idf_ptr);
                let dv = builder.ins().iconst(I64, di as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::GetRecordField,
                    frame_ptr,
                    ctx_ptr,
                    rv,
                    iv,
                    dv
                );
                let cont = builder.create_block();
                // ret==1: any failure -> deopt; ret==0: dst written -> continue.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `put_list {head, tail, dst}` -- allocate `[head | tail]` into the
            // arena (S1b). SAFE without a stack map: DREAM's GC is slot-boundary
            // only, so this allocation is identical to the interpreter's -- it
            // bumps the same slot-collected arena. Always succeeds, so no branch.
            // Y operands deopted by the pre-scan.
            Instruction::PutList { head, tail, dst } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                // `encode_process_operand` handles a Y-register source (the
                // saved-head cons pattern, e.g. sieve's final
                // `put_list {y,0},{x,0},{x,0}`); it is identical to
                // `encode_cmp_operand` for X and literal operands, and the shim's
                // `decode_operand` already reads Y via the Y flag.
                let he = encode_process_operand(state, module, head)?;
                let te = encode_process_operand(state, module, tail)?;
                let hv = emit_material_operand(builder, ctx_ptr, he);
                let tv = emit_material_operand(builder, ctx_ptr, te);
                let dv = builder.ins().iconst(I64, di as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutList,
                    frame_ptr,
                    ctx_ptr,
                    hv,
                    tv,
                    dv
                );
            }

            // `put_tuple {dst, elements}` -- allocate a tuple (S1b). The element
            // operand encodings project to a runtime `&[u64]` slice (one per element);
            // the shim decodes each + builds the tuple. `packed = (count << 32) |
            // dst`. Always succeeds (no branch). Y operands deopted by the pre-scan.
            Instruction::PutTuple { dst, elements } => {
                if block_terminated {
                    continue;
                }
                // W3: a Y-register element decodes directly (always encode via
                // `encode_process_operand`, which handles X/Y/literal -- the shim's
                // `decode_operand` reads a Y slot); a Y-register dst is built into a
                // scratch X slot then copied to its Y slot via `shim_move_x_y`. The
                // elements are read before the dst write, so a `put_tuple {y0},
                // [y0, ..]` (build into the same Y it reads) is correct.
                let scratch = BIF_Y_SCRATCH_BASE + (*bif_scratch_count % BIF_Y_SCRATCH_SLOTS);
                *bif_scratch_count += 1;
                let di = x_or_scratch(*dst, scratch);
                let encs: Vec<MaterialOperand> = elements
                    .iter()
                    .map(|e| encode_process_operand(state, module, e))
                    .collect::<Result<Vec<_>, JitError>>()?;
                let count = encs.len() as u64;
                let eptr = state.pin_encodings(encs);
                let epv = load_material_address(builder, ctx_ptr, eptr);
                let packed = (count << 32) | (di as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutTuple,
                    frame_ptr,
                    ctx_ptr,
                    epv,
                    pv,
                    zero
                );
                if let Register::Y(yi) = dst {
                    let s = builder.ins().iconst(I64, scratch as i64);
                    let d = builder.ins().iconst(I64, i64::from(*yi));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::MoveXY,
                        frame_ptr,
                        ctx_ptr,
                        s,
                        d,
                        zero
                    );
                }
            }

            // bs_start_match3 / bs_start_match4: either seed a fresh match
            // context or perform the allocation-free resume move retained by
            // the source opcode. `shim_bs_start_match` returns 0 on success, 1
            // when a fresh-start source is not a bitstring.
            // The lattice is flushed first so the fail path (e.g. the fall-through
            // function clause) reads live accumulator values from the slab.
            Instruction::BsStartMatch3 { mode, src, dst, .. }
            | Instruction::BsStartMatch4 { mode, src, dst, .. } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let src_enc = encode_process_operand(state, module, src)?;
                let dst_enc = encode_register(*dst);
                let src_v = emit_material_operand(builder, ctx_ptr, src_enc);
                let dst_v = builder.ins().iconst(I64, dst_enc as i64);
                let is_resume = matches!(mode, BsStartMode::Resume);
                let mode_v = builder.ins().iconst(I64, i64::from(is_resume));
                let offset = process_source_ip(source_ips, idx);
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    capture.helper(capture.beam(offset), NativeHelper::BsStartMatch);
                    if !is_resume {
                        let guard = capture.synthetic(SyntheticSourceKind::Guard, Some(offset));
                        capture.guard(guard, NativeGuardKind::Type);
                    }
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsStartMatch,
                    frame_ptr,
                    ctx_ptr,
                    src_v,
                    dst_v,
                    mode_v
                );
                if is_resume {
                    if inst_id == 0
                        && let Some(capture) = diagnostics.as_deref()
                    {
                        capture.set_beam_source(builder, offset);
                    }
                    continue;
                }
                let fail = match mode {
                    BsStartMode::Branch(fail) => *fail,
                    BsStartMode::NoFail => Label::NO_FAIL,
                    BsStartMode::Resume => unreachable!("resume handled above"),
                };
                let fail_block = label_or_deopt(&*state, fail, inst_id, deopt_block);
                let cont = builder.create_block();
                // ret == 0: context seeded; else take the source failure mode.
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    capture.set_synthetic_source(builder, SyntheticSourceKind::Guard, Some(offset));
                }
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref()
                {
                    capture.set_beam_source(builder, offset);
                }
                block_terminated = false;
            }

            // bs_match: advance the match context in `ctx` through the retained
            // command list. `shim_bs_match` returns 0 (matched -> continue), 1
            // (a command mismatched -> branch to fail), or 2 (the register held
            // no match context, a bytecode-invariant violation -> deopt; sets
            // JITFRAME_DEOPT). The lattice is flushed first (as for bs_start_match).
            Instruction::BsMatch {
                fail,
                ctx,
                commands,
            } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ctx_enc = encode_process_operand(state, module, ctx)?;
                let (cmds_ptr, cmds_len) = state.pin_bs_commands(commands.clone());
                let ctx_v = emit_material_operand(builder, ctx_ptr, ctx_enc);
                let offset = process_source_ip(source_ips, idx);
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    capture.materialization(
                        offset,
                        ArtifactMaterialKind::BitSyntaxCommands,
                        cmds_ptr.ordinal(),
                    )?;
                    capture.helper(capture.beam(offset), NativeHelper::BsMatch);
                    let guard = capture.synthetic(SyntheticSourceKind::Guard, Some(offset));
                    capture.guard(guard, NativeGuardKind::Bounds);
                    capture.guard(guard, NativeGuardKind::Shape);
                    let deopt = capture.synthetic(SyntheticSourceKind::Deopt, Some(offset));
                    capture.exit(deopt, NativeExitKind::Deopt);
                    capture.set_synthetic_source(
                        builder,
                        SyntheticSourceKind::Material,
                        Some(offset),
                    );
                }
                let cptr_v = load_material_address(builder, ctx_ptr, cmds_ptr);
                let clen_v = builder.ins().iconst(I64, cmds_len as i64);
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref()
                {
                    capture.set_beam_source(builder, offset);
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsMatch,
                    frame_ptr,
                    ctx_ptr,
                    ctx_v,
                    cptr_v,
                    clen_v
                );
                // ret == 2: invariant violation -> deopt (status already set).
                let after_err = builder.create_block();
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    capture.set_synthetic_source(builder, SyntheticSourceKind::Deopt, Some(offset));
                }
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);
                // ret == 0: matched -> continue; ret == 1: mismatch -> fail label.
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    capture.set_synthetic_source(builder, SyntheticSourceKind::Guard, Some(offset));
                }
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                if inst_id == 0
                    && let Some(capture) = diagnostics.as_deref()
                {
                    capture.set_beam_source(builder, offset);
                }
                block_terminated = false;
            }

            // bs_get_binary2: the standalone register-sized / all-remaining
            // sub-binary extract (`Chunk:Len/binary`, the length-prefixed shape).
            // `shim_bs_get_binary2` advances the context in `ms` and commits the
            // sub-binary to `dst`, mirroring the interpreter's `get_binary2`.
            // Returns 0 (matched -> continue), 1 (shortfall or invalid
            // match-side field size -> fail label), 2 (not a context ->
            // deopt).
            Instruction::BsGetBinary2 {
                fail,
                ms,
                size,
                size_all,
                unit,
                dst,
                ..
            } => {
                if block_terminated {
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let ms_enc = encode_process_operand(state, module, ms)?;
                let size_enc = encode_process_operand(state, module, size)?;
                let dst_enc = encode_register(*dst);
                let packed = dst_enc | (u64::from(*unit) << 32) | (u64::from(*size_all) << 48);
                let ms_v = emit_material_operand(builder, ctx_ptr, ms_enc);
                let sz_v = emit_material_operand(builder, ctx_ptr, size_enc);
                let pk_v = builder.ins().iconst(I64, packed as i64);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::BsGetBinary2,
                    frame_ptr,
                    ctx_ptr,
                    ms_v,
                    sz_v,
                    pk_v
                );
                // ret == 2: invariant violation -> deopt (status already set).
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);
                // ret == 0: matched -> continue; ret == 1: fail label.
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                let is_ok = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_ok, cont, &[], fail_block, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::LoopRec { fail, dst } => {
                if block_terminated {
                    continue;
                }
                let Register::X(dst_x) = dst else {
                    unreachable!("process pre-scan deopts LoopRec Y dst")
                };
                let dst_v = builder.ins().iconst(I64, i64::from(*dst_x));
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessLoopRecPeek,
                    frame_ptr,
                    ctx_ptr,
                    dst_v,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                let is_empty = builder.ins().icmp_imm(IntCC::Equal, ret, 0);
                builder.ins().brif(is_empty, fail_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::LoopRecEnd { start } => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessLoopRecEnd,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                charge_reductions(builder, frame_ptr, 1);
                let fc = builder
                    .ins()
                    .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
                let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                let Some((resume_ip, resume_y_len)) =
                    process_label_resume(instrs, source_ips, y_depth, *start)
                else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let spent_block = push_process_exit_block(
                    builder,
                    &mut process_exit_blocks,
                    resume_ip,
                    resume_y_len,
                    ProcessExitStep::Continue,
                );
                let loop_block = label_or_deopt(&*state, *start, inst_id, deopt_block);
                builder.ins().brif(spent, spent_block, &[], loop_block, &[]);
                block_terminated = true;
            }

            Instruction::RemoveMessage => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessRemoveMessage,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let cont = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::Send => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessSend,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let cont = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], cont, &[]);
                builder.switch_to_block(cont);
                builder.seal_block(cont);
                block_terminated = false;
            }

            Instruction::Wait { start } => {
                if block_terminated {
                    continue;
                }
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::ProcessWaitDrain,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    zero,
                    zero
                );
                let after_err = builder.create_block();
                let is_err = builder.ins().icmp_imm(IntCC::Equal, ret, 2);
                builder.ins().brif(is_err, deopt_block, &[], after_err, &[]);
                builder.switch_to_block(after_err);
                builder.seal_block(after_err);

                let Some((resume_ip, _)) =
                    process_label_resume(instrs, source_ips, y_depth, *start)
                else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let wait_block = push_process_exit_block(
                    builder,
                    &mut process_exit_blocks,
                    resume_ip,
                    process_y_len(y_depth, idx),
                    ProcessExitStep::Wait,
                );
                builder.ins().jump(wait_block, &[]);
                block_terminated = true;
            }

            // `put_map_assoc` / `put_map_exact {fail, src, dst, [(key, val)]}` --
            // build a new map from `src` (S1b-class allocating). The JIT handles
            // ONLY the small `Map` rep (sorted-Vec merge); `HamtMap` (off-heap
            // C1.6 insert discipline), a non-map src, and (for exact) a missing
            // key all DEOPT to the interpreter (ret 1 -> deopt_block; put_map_* is
            // pure, so the re-run is sound). The (key, val) pairs are retained FLAT.
            Instruction::PutMapAssoc {
                src, dst, pairs, ..
            }
            | Instruction::PutMapExact {
                src, dst, pairs, ..
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(pairs.len() * 2);
                for (key_op, val_op) in pairs {
                    flat.push(encode_cmp_operand(state, module, key_op)?);
                    flat.push(encode_cmp_operand(state, module, val_op)?);
                }
                let count = pairs.len() as u64;
                let pptr = state.pin_encodings(flat);
                let pv = load_material_address(builder, ctx_ptr, pptr);
                let packed = (count << 32) | (di as u64);
                let pkv = builder.ins().iconst(I64, packed as i64);
                let helper = match instr {
                    Instruction::PutMapAssoc { .. } => NativeHelper::PutMapAssoc,
                    Instruction::PutMapExact { .. } => NativeHelper::PutMapExact,
                    _ => unreachable!("outer pattern restricts to PutMap{{Assoc,Exact}}"),
                };
                let ret =
                    call_helper!(builder, helper_abi, helper, frame_ptr, ctx_ptr, sv, pv, pkv);
                let cont = builder.create_block();
                // ret==0: handled (small Map); ret==1: HamtMap/non-map/miss -> deopt.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `put_record {fail, id, src, dst, updates}` (OTP 29 record
            // construction) -- allocate a native record and write it to `dst`
            // (S1b-class allocating, GC-safe for the same slot-boundary reason as
            // `put_tuple`). The shim reuses the interpreter's OWN construction core
            // (`build_created_record` / `build_updated_record`), constructing when
            // the definition resolves from the executing module and the build
            // succeeds; it DEOPTS (ret 1) on a foreign external id, an
            // unknown/non-exported/malformed definition, a badfield/novalue, or a
            // non-record update src -- the interpreter re-runs and reproduces the
            // exact result or `badrecord`/`badfield`/`novalue`. Pure up to the
            // single success write, so the whole-region re-run is sound (same as
            // `get_record_field`). `id`/`src` are retained FLAT as `[id_enc, src_enc]`;
            // the `(field, value)` updates are retained FLAT; `packed = (count << 32) |
            // dst`. Y operands deopted by the pre-scan.
            Instruction::PutRecord {
                id,
                src,
                dst,
                updates,
                ..
            } => {
                if block_terminated {
                    continue;
                }
                let di = match dst {
                    Register::X(i) => *i,
                    Register::Y(_) => unreachable!("pre-scan deopts Y dst"),
                };
                let id_e = encode_cmp_operand(state, module, id)?;
                let src_e = encode_cmp_operand(state, module, src)?;
                let idsrc_ptr = state.pin_encodings(vec![id_e, src_e]);
                let mut flat: Vec<MaterialOperand> = Vec::with_capacity(updates.len() * 2);
                for (field_op, val_op) in updates {
                    flat.push(encode_cmp_operand(state, module, field_op)?);
                    flat.push(encode_cmp_operand(state, module, val_op)?);
                }
                let count = updates.len() as u64;
                let ups_ptr = state.pin_encodings(flat);
                let upv = load_material_address(builder, ctx_ptr, ups_ptr);
                let packed = (count << 32) | (di as u64);
                let pv = builder.ins().iconst(I64, packed as i64);
                let isv = load_material_address(builder, ctx_ptr, idsrc_ptr);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::PutRecord,
                    frame_ptr,
                    ctx_ptr,
                    upv,
                    pv,
                    isv
                );
                let cont = builder.create_block();
                // ret==0: record built + written; ret==1: any failure -> deopt.
                builder.ins().brif(ret, deopt_block, &[], cont, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `is_tagged_tuple {fail, src, arity, tag}` -- a tuple of `arity`
            // whose element 0 is the atom `tag` (a guard; branches to fail on
            // mismatch). View-only -> no GC safepoint. The tag atom rides the
            // literal-operand encoding (a material-backed `Term`). Y src deopted by the
            // pre-scan.
            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let av = builder.ins().iconst(I64, *arity as i64);
                let tag = module
                    .atom(*tag)
                    .expect("tagged-tuple atom locus belongs to the module image")
                    .clone();
                let tag_e = MaterialOperand::literal(state.pin_literal(Term::atom(tag)));
                let tv = emit_material_operand(builder, ctx_ptr, tag_e);
                let ret = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::IsTaggedTuple,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    av,
                    tv
                );
                let fail_block = label_or_deopt(&*state, *fail, inst_id, deopt_block);
                let cont = builder.create_block();
                builder.ins().brif(ret, cont, &[], fail_block, &[]);
                builder.seal_block(cont);
                builder.switch_to_block(cont);
                block_terminated = false;
            }

            // `select_tuple_arity {src, fail, [(arity, label)]}` -- a multi-way
            // branch on a tuple's arity. Mirrors `SelectVal`: the case arities
            // are retained as `Term::int(arity)` so the shared `(Term, u32)`
            // material/decode machinery applies; the shim returns the matching label
            // (or `fail`), then the same dispatch chain branches on it. View-only
            // (reads the tuple arity, no element access) -> no GC safepoint.
            Instruction::SelectTupleArity { src, fail, cases } => {
                if block_terminated {
                    continue;
                }
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let case_pairs: Vec<(Term, u32)> = cases
                    .iter()
                    .map(|(a, l)| (Term::int(*a as i64), l.0))
                    .collect();
                let cases_len = cases.len();
                let cptr = state.pin_cases(case_pairs);
                let cpv = load_material_address(builder, ctx_ptr, cptr);
                let fail_n = fail.0 as u64;
                let packed = ((cases_len as u64) << 32) | fail_n;
                let pv = builder.ins().iconst(I64, packed as i64);
                let target = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::SelectTupleArity,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    cpv,
                    pv
                );

                // Dispatch on the returned label number (same chain as SelectVal).
                let mut lbls: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
                lbls.push(fail.0);
                lbls.sort();
                lbls.dedup();
                for &lbl_n in &lbls {
                    let check = builder.ins().iconst(I64, lbl_n as i64);
                    let eq = builder.ins().icmp(IntCC::Equal, target, check);
                    let tgt_block = if lbl_n == 0 {
                        deopt_block
                    } else {
                        *state
                            .label_blocks
                            .get(&(inst_id, lbl_n))
                            .unwrap_or(&deopt_block)
                    };
                    let next = builder.create_block();
                    builder.ins().brif(eq, tgt_block, &[], next, &[]);
                    builder.seal_block(next);
                    builder.switch_to_block(next);
                    block_terminated = false;
                }
                if !block_terminated {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                }
            }

            Instruction::SelectVal { src, fail, cases } => {
                if block_terminated {
                    continue;
                }
                if let Some(select_cases) = small_int_select_cases(cases)
                    && let Some(src) = classify_fixnum_operand(src)
                {
                    emit_small_int_select_val(
                        builder,
                        frame_ptr,
                        deopt_block,
                        &*state,
                        inst_id,
                        fail,
                        &select_cases,
                        &src,
                        &lattice,
                        typed_hot_state.then_some(&typed_label_y_lens),
                        &mut typed_budget,
                        typed_cont_len,
                    );
                    block_terminated = true;
                    continue;
                }
                flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                let src_e = encode_cmp_operand(state, module, src)?;
                let sv = emit_material_operand(builder, ctx_ptr, src_e);
                let has_module_image = cases
                    .iter()
                    .any(|(value, _)| matches!(value, ModuleValue::Image(_)));
                let cases_len = cases.len();
                let cptr = if has_module_image {
                    state.pin_module_cases(
                        module,
                        cases
                            .iter()
                            .map(|(value, label)| (*value, label.0))
                            .collect(),
                    )?
                } else {
                    let case_pairs: Vec<(Term, u32)> = cases
                        .iter()
                        .map(|(value, label)| Ok((inline_module_value(module, value)?, label.0)))
                        .collect::<Result<Vec<_>, JitError>>()?;
                    state.pin_cases(case_pairs)
                };
                let cpv = load_material_address(builder, ctx_ptr, cptr);
                let fail_n = fail.0 as u64;
                let packed = ((cases_len as u64) << 32) | fail_n;
                let pv = builder.ins().iconst(I64, packed as i64);
                let target = call_helper!(
                    builder,
                    helper_abi,
                    NativeHelper::SelectVal,
                    frame_ptr,
                    ctx_ptr,
                    sv,
                    cpv,
                    pv
                );

                // Dispatch on the returned label number.
                // Collect all possible target labels.
                let mut lbls: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
                lbls.push(fail.0);
                lbls.sort();
                lbls.dedup();

                for &lbl_n in &lbls {
                    let check = builder.ins().iconst(I64, lbl_n as i64);
                    let eq = builder.ins().icmp(IntCC::Equal, target, check);
                    let tgt_block = if lbl_n == 0 {
                        deopt_block
                    } else {
                        *state
                            .label_blocks
                            .get(&(inst_id, lbl_n))
                            .unwrap_or(&deopt_block)
                    };
                    let next = builder.create_block();
                    builder.ins().brif(eq, tgt_block, &[], next, &[]);
                    builder.seal_block(next);
                    builder.switch_to_block(next);
                    block_terminated = false;
                }
                // Unreachable fallthrough: jump to deopt.
                if !block_terminated {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                }
            }

            Instruction::Swap { a, b } => {
                if block_terminated {
                    continue;
                }
                match (a, b) {
                    (Register::X(ai), Register::X(bi)) => {
                        if lattice.active {
                            let ai = *ai as usize;
                            let bi = *bi as usize;
                            if let (Some(&av), Some(&bv)) =
                                (lattice.vals.get(&ai), lattice.vals.get(&bi))
                            {
                                let a_lower = lattice.x_lower_bounds.get(&ai).copied();
                                let b_lower = lattice.x_lower_bounds.get(&bi).copied();
                                set_lattice_x_with_lower(&mut lattice, ai, bv, b_lower);
                                set_lattice_x_with_lower(&mut lattice, bi, av, a_lower);
                                block_terminated = false;
                                continue;
                            }
                            flush_lattice(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                &mut lattice,
                            );
                        }
                        let av = builder.ins().iconst(I64, *ai as i64);
                        let bv = builder.ins().iconst(I64, *bi as i64);
                        let tmp = builder.ins().iconst(I64, 1019i64);
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            av,
                            tmp,
                            zero
                        );
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            bv,
                            av,
                            zero
                        );
                        call_helper!(
                            builder,
                            helper_abi,
                            NativeHelper::MoveXX,
                            frame_ptr,
                            ctx_ptr,
                            tmp,
                            bv,
                            zero
                        );
                    }
                    _ => {
                        // W3: a swap where at least one operand is a Y-register.
                        // Route uniformly through two scratch X slots (1019/1020):
                        // copy each operand into a scratch, then write each scratch
                        // to the OTHER operand. Covers X<->Y, Y<->X, and Y<->Y with
                        // the existing move shims (there is no move_y_y, so Y->Y
                        // goes via a scratch anyway). Flush the lattice first: a Y
                        // operand is never lattice-held, but the X operand of an
                        // X<->Y swap might be, and the shims read the slab.
                        if lattice.active {
                            flush_lattice(
                                builder,
                                helper_abi,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                &mut lattice,
                            );
                        }
                        const SWAP_T_A: i64 = 1019;
                        const SWAP_T_B: i64 = 1020;
                        // Step 1/2: copy each operand into its scratch X slot.
                        for (reg, scratch) in [(a, SWAP_T_A), (b, SWAP_T_B)] {
                            let (shim, src) = match reg {
                                Register::X(i) => (NativeHelper::MoveXX, i64::from(*i)),
                                Register::Y(i) => (NativeHelper::MoveYX, i64::from(*i)),
                            };
                            let sv = builder.ins().iconst(I64, src);
                            let dv = builder.ins().iconst(I64, scratch);
                            call_helper!(
                                builder, helper_abi, shim, frame_ptr, ctx_ptr, sv, dv, zero
                            );
                        }
                        // Step 3/4: write each scratch to the OTHER operand.
                        for (scratch, reg) in [(SWAP_T_B, a), (SWAP_T_A, b)] {
                            let (shim, dst) = match reg {
                                Register::X(i) => (NativeHelper::MoveXX, i64::from(*i)),
                                Register::Y(i) => (NativeHelper::MoveXY, i64::from(*i)),
                            };
                            let sv = builder.ins().iconst(I64, scratch);
                            let dv = builder.ins().iconst(I64, dst);
                            call_helper!(
                                builder, helper_abi, shim, frame_ptr, ctx_ptr, sv, dv, zero
                            );
                        }
                        block_terminated = false;
                    }
                }
            }

            // `call {arity, label}` -- a non-tail local call. Two lowerings:
            //
            // S3d NATIVE CALL (label in `native_map`): emit a real Cranelift
            // `call` to the callee's already-compiled native entry, threading
            // this function's `frame_ptr`/`ctx_ptr` so the callee runs over the
            // SAME `JitFrame` (shared X bank + Y-stack) -- register-transparent,
            // no arg marshalling. The callee returns a status; on nonzero we
            // PROPAGATE the exact status up (`return_(status)`), so the OUTERMOST
            // `execute_jit` handles it: DEOPT re-runs the outermost from saved
            // args (sound because the whole tree is pure), EXCEPTION is reclaimed
            // there (no `exception_ptr` leak). The seam frame setup is paid once
            // at the outermost entry, not per call -- the caller-fold win.
            //
            // S3a INLINE (otherwise): splice the callee body into this region
            // (register-transparent, reads args from X, writes X0). The pre-scan
            // proved every inlined callee is JIT-able; the `None` arm is
            // defensive (deopt rather than emit a bad call).
            Instruction::Call { label, arity } => {
                if block_terminated {
                    continue;
                }
                // `arity` is consumed only by the recursion-mode `debug_assert`
                // below (compiled out in release); bind it off so the leaf path
                // does not warn.
                let _ = arity;
                // RECURSION MODE member-call (Shape-1 / SCC). Admission
                // guarantees every `Call` here targets an SCC member (the head
                // itself for `|S|=1` self-recursion, or a partner for mutual
                // recursion). The body's per-block charge already billed this
                // activation; if the budget is spent, UNWIND at this call
                // (`resume_ip = call_ip`, so the interp re-executes the call,
                // re-entering the JIT with a fresh burst or yielding). Otherwise
                // native-call the member (shared frame --
                // args are already staged in X); a non-OK callee status is a
                // propagated unwind, so spill THIS activation's frame at
                // `resume_ip = call_ip + 1` (continue past the call once the
                // callee's result returns) and return `JITFRAME_UNWIND`.
                if let Some(rec) = rec.as_ref() {
                    // NON-MEMBER native call-out (e.g. sieve's list-comprehension
                    // helper). `plan_recursion_call_outs` guarantees the callee is
                    // SINGLE-SHOT: it returns `JITFRAME_OK` with its result in X0,
                    // `JITFRAME_UNWIND` after spilling its own resume-inside
                    // activation at a failed heap reservation, or a deopt having
                    // made NO observable progress. Budget exhaustion (the
                    // interpreter yields at the call boundary) and a callee deopt
                    // UNWIND at THIS call's ip via the shadowed per-instruction
                    // `deopt_block` (which spills THIS activation's Y frame at
                    // `resume_ip = call_ip` + drains the continuation stack), so
                    // the interpreter re-executes the whole call -- identical to
                    // any other recursion-mode guard-failure deopt, hence
                    // reduction- and result-correct.
                    //
                    // A callee `JITFRAME_UNWIND` is DIFFERENT: the callee already
                    // spilled a frame that resumes INSIDE its body, so it WILL
                    // complete via that frame and return its result to X0. This
                    // activation must therefore continue PAST the call (the
                    // member-call propagation pattern below). Re-executing the
                    // call at its own ip would re-enter the callee with the
                    // callee's RESULT already in X0 -- the dialyzer
                    // `erl_types:t_atom/1` double-wrap miscompile
                    // (`{c,atom,[alias],unknown}` fed back into `t_atom`).
                    if !rec.members.contains_key(&label.0) {
                        let callee = native_map.get(&label.0).expect(
                            "a non-member recursion call must be planned as a native call-out",
                        );
                        let fc = builder.ins().load(
                            I32,
                            MemFlagsData::trusted(),
                            frame_ptr,
                            FCALLS_OFFSET,
                        );
                        let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                        let spent_blk = builder.create_block();
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: rec_source_ip(rec, idx, source_ips) as i64,
                            y_len: y_depth.get(idx).copied().unwrap_or(0) as i64,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                        let do_call = builder.create_block();
                        builder.ins().brif(spent, spent_blk, &[], do_call, &[]);
                        builder.seal_block(do_call);
                        builder.switch_to_block(do_call);
                        // Native call over the shared frame (args already in X).
                        let callee_ctx =
                            load_local_context(builder, ctx_ptr, callee.context_ordinal);
                        let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                        let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                        let status = builder.inst_results(call)[0];
                        let non_ok = builder.create_block();
                        let cont_block = builder.create_block();
                        // status != OK -> classify below; OK -> continue.
                        builder.ins().brif(status, non_ok, &[], cont_block, &[]);
                        builder.seal_block(non_ok);
                        builder.switch_to_block(non_ok);
                        // UNWIND -> spill OUR frame continuing past the call
                        // (the callee resumes and returns through its own
                        // spilled frame); anything else -> no-progress deopt,
                        // re-execute the call from the interpreter.
                        let prop_blk = builder.create_block();
                        let prop_ip = rec_source_ip_after(rec, idx, source_ips) as i64;
                        let prop_len = y_depth
                            .get(idx + 1)
                            .copied()
                            .unwrap_or_else(|| y_depth.get(idx).copied().unwrap_or(0))
                            as i64;
                        unwind_blocks.push(PendingUnwindBlock {
                            block: prop_blk,
                            resume_ip: prop_ip,
                            y_len: prop_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                        let is_unwind = builder.ins().icmp_imm(
                            IntCC::Equal,
                            status,
                            i64::from(JITFRAME_UNWIND),
                        );
                        builder
                            .ins()
                            .brif(is_unwind, prop_blk, &[], deopt_block, &[]);
                        builder.seal_block(cont_block);
                        builder.switch_to_block(cont_block);
                        block_terminated = false;
                        continue;
                    }
                    let (member_fid, member_arity, member_ctx_ordinal) = *rec
                        .members
                        .get(&label.0)
                        .expect("recursion admission admits only SCC-member calls");
                    debug_assert!(
                        *arity == member_arity,
                        "a member call's arity must match the member's arity"
                    );
                    // CFG-exact reduction accounting (mirrors the S3b backedge). The
                    // per-block charge at the top of the loop already decremented
                    // `frame.fcalls` for every instruction on THIS activation's taken
                    // path -- this `Call` included (`StandardCost::cost(Call) == 1`) --
                    // so the budget now reflects the activation's exact interpreter
                    // cost. Here we merely CHECK it: budget spent (`fcalls <= 0`) ->
                    // UNWIND at this call (`resume_ip = call_ip`, so the interpreter
                    // re-executes the call, re-entering the JIT with a fresh burst or
                    // yielding). The interpreter yields the SAME way -- it charges the
                    // instruction then yields at `fcalls <= 0`, resuming at (and
                    // re-charging) that instruction -- so the native run and the
                    // interpreter consume identical reductions, boundary included.
                    // The former flat `iter_cost`-per-call charge over-billed a
                    // multi-call / branchy body, diverging the JIT's reduction count
                    // from the interpreter's; every activation still charges >= 1 (the
                    // call's own cost), so the budget bounds the recursion depth.
                    let typed_fused_call =
                        typed_hot_state && rec.fused_call_labels.contains(&label.0);
                    let fused_site = rec.fused_call_labels.contains(&label.0).then(|| {
                        continuation_sites
                            .get(&idx)
                            .copied()
                            .expect("fused call pre-scan must allocate a continuation")
                    });
                    let typed_arg = typed_fused_call.then(|| {
                        lattice.vals.get(&0).copied().unwrap_or_else(|| {
                            emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0)
                        })
                    });
                    let typed_payload = typed_fused_call.then(|| {
                        *lattice
                            .y_vals
                            .get(&0)
                            .expect("typed fused call must have saved Y0 payload")
                    });
                    let fc = if typed_fused_call {
                        typed_budget.value(builder)
                    } else {
                        builder
                            .ins()
                            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
                    };
                    let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                    // Budget-spent unwind: spill at the call ip (re-execute it).
                    let spent_blk = builder.create_block();
                    let spent_ip = rec_source_ip(rec, idx, source_ips) as i64;
                    let spent_len = y_depth.get(idx).copied().unwrap_or(0) as i64;
                    let native_spent_blk = typed_fused_call.then(|| {
                        let block = builder.create_block();
                        builder.append_block_param(block, I64);
                        if spent_len > 0 {
                            builder.append_block_param(block, I64);
                        }
                        builder.append_block_param(block, I32);
                        builder.append_block_param(block, I64);
                        let site = fused_site.expect("typed fused call must have continuation");
                        native_yield_blocks.push(PendingNativeYieldBlock {
                            block,
                            fallback_block: spent_blk,
                            target_label: i64::from(label.0),
                            cont_id: site.id,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                        });
                        block
                    });
                    if typed_fused_call {
                        builder.append_block_param(spent_blk, I64);
                        if spent_len > 0 {
                            builder.append_block_param(spent_blk, I64);
                        }
                        builder.append_block_param(spent_blk, I32);
                        builder.append_block_param(spent_blk, I64);
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::TypedCurrent,
                        });
                    } else {
                        unwind_blocks.push(PendingUnwindBlock {
                            block: spent_blk,
                            resume_ip: spent_ip,
                            y_len: spent_len,
                            replay_cost: 0,
                            materialization: UnwindMaterialization::Boxed,
                        });
                    }
                    let do_call = builder.create_block();
                    let spent_args: Vec<BlockArg> = if typed_fused_call {
                        let mut args = vec![BlockArg::from(
                            typed_arg.expect("typed fused call must have raw arg"),
                        )];
                        if spent_len > 0 {
                            args.push(BlockArg::from(
                                typed_payload.expect("typed fused call must have raw payload"),
                            ));
                        }
                        args.push(BlockArg::from(typed_budget.value(builder)));
                        args.push(BlockArg::from(typed_hot_cont_len_value(typed_cont_len)));
                        args
                    } else {
                        Vec::new()
                    };
                    let spent_target = native_spent_blk.unwrap_or(spent_blk);
                    builder
                        .ins()
                        .brif(spent, spent_target, &spent_args, do_call, &[]);
                    builder.seal_block(do_call);
                    builder.switch_to_block(do_call);
                    if rec.fused_call_labels.contains(&label.0) {
                        let site = fused_site.expect("fused call must have continuation");
                        if typed_fused_call {
                            let arg = typed_arg.expect("typed fused call must have raw arg");
                            let payload =
                                typed_payload.expect("typed fused call must have raw payload");
                            let payload_lower = lattice.y_lower_bounds.get(&0).copied();
                            let stack_base = if state.use_cont_vars {
                                builder.use_var(state.cont_stack_var)
                            } else {
                                builder.ins().load(
                                    I64,
                                    MemFlagsData::trusted(),
                                    frame_ptr,
                                    CONT_STACK_OFFSET,
                                )
                            };
                            let pushed_cont_len = emit_typed_cont_push(
                                builder,
                                stack_base,
                                site.id,
                                payload,
                                typed_hot_cont_len_value(typed_cont_len),
                                typed_bail_block.expect("typed fused calls must have a bail block"),
                                typed_cont_len_popped,
                            );
                            let target = *state
                                .label_blocks
                                .get(&(inst_id, label.0))
                                .expect("fused call target label must be in this body");
                            let target_fcalls = typed_budget.value(builder);
                            builder.ins().jump(
                                target,
                                &[
                                    BlockArg::from(arg),
                                    BlockArg::from(target_fcalls),
                                    BlockArg::from(pushed_cont_len),
                                ],
                            );
                            builder.switch_to_block(site.block);
                            clear_lattice_values(&mut lattice);
                            lattice.active = true;
                            let params = builder.block_params(site.block);
                            set_lattice_x(&mut lattice, 0, params[0]);
                            set_lattice_y_with_lower(&mut lattice, 0, params[1], payload_lower);
                            typed_budget.set(Some(params[2]));
                            typed_cont_len = Some(params[3]);
                            // params[3] is the length the pop-dispatch carried into
                            // this resume block: the top slot was just read (in
                            // bounds), so the sibling re-descend that reuses it can
                            // skip its capacity check.
                            typed_cont_len_popped = true;
                            block_terminated = false;
                            continue;
                        }
                        emit_cont_push(builder, frame_ptr, site.id, spent_blk);
                        let target = *state
                            .label_blocks
                            .get(&(inst_id, label.0))
                            .expect("fused call target label must be in this body");
                        builder.ins().jump(target, &[]);
                        builder.switch_to_block(site.block);
                        block_terminated = false;
                        continue;
                    }
                    // Native call to the member over the shared frame.
                    let member_ctx = load_local_context(builder, ctx_ptr, member_ctx_ordinal);
                    let fref = jit_module.declare_func_in_func(member_fid, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, member_ctx]);
                    let status = builder.inst_results(call)[0];
                    // Callee unwound (status != OK): spill OUR frame, continuing
                    // past the call when the eventual return threads back through.
                    let prop_blk = builder.create_block();
                    let prop_ip = rec_source_ip_after(rec, idx, source_ips) as i64;
                    let prop_len =
                        y_depth.get(idx + 1).copied().unwrap_or(spent_len as usize) as i64;
                    unwind_blocks.push(PendingUnwindBlock {
                        block: prop_blk,
                        resume_ip: prop_ip,
                        y_len: prop_len,
                        replay_cost: 0,
                        materialization: UnwindMaterialization::Boxed,
                    });
                    let cont_block = builder.create_block();
                    builder.ins().brif(status, prop_blk, &[], cont_block, &[]);
                    builder.seal_block(cont_block);
                    builder.switch_to_block(cont_block);
                    block_terminated = false;
                    continue;
                }
                if let Some(callee) = native_map.get(&label.0) {
                    let callee_ctx = load_local_context(builder, ctx_ptr, callee.context_ordinal);
                    let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                    let status = builder.inst_results(call)[0];
                    let fail = builder.create_block();
                    let cont_block = builder.create_block();
                    // A callee heap shortfall already spilled its own activation.
                    // Add this caller (and any inline ancestors) before returning
                    // UNWIND. Other non-OK statuses retain their whole-region
                    // semantics and propagate unchanged.
                    builder.ins().brif(status, fail, &[], cont_block, &[]);
                    builder.switch_to_block(fail);
                    builder.seal_block(fail);
                    let is_unwind =
                        builder
                            .ins()
                            .icmp_imm(IntCC::Equal, status, i64::from(JITFRAME_UNWIND));
                    let unwind = builder.create_block();
                    let propagate = builder.create_block();
                    builder.ins().brif(is_unwind, unwind, &[], propagate, &[]);
                    builder.switch_to_block(unwind);
                    builder.seal_block(unwind);
                    emit_leaf_unwind_frames(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        InlineUnwindFrame {
                            resume_ip: source_ip_after(source_ips, idx),
                            y_len: process_y_len(y_depth, idx),
                        },
                        inline_unwind,
                    );
                    let unwind_status = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
                    builder.ins().return_(&[unwind_status]);
                    builder.switch_to_block(propagate);
                    builder.seal_block(propagate);
                    builder.ins().return_(&[status]);
                    builder.switch_to_block(cont_block);
                    builder.seal_block(cont_block);
                    block_terminated = false;
                } else {
                    match label_map.get(&label.0).copied() {
                        Some(callee_ir) => {
                            let (s, e) = function_instruction_range(module, callee_ir);
                            let callee_slice = &module.instructions[s..e];
                            // Fresh continuation block (post-call fallthrough) + a
                            // fresh inline-instance id for the callee's blocks.
                            let cont_block = builder.create_block();
                            let callee_id = *next_inst_id;
                            *next_inst_id += 1;
                            let callee_source_ips: Vec<usize> = (s..e).collect();
                            let callee_y_depth = leaf_y_depth(module, callee_slice)
                                .map_err(|name| JitError::UnsupportedOpcode { name })?;
                            let mut callee_unwind = inline_unwind.to_vec();
                            callee_unwind.push(InlineUnwindFrame {
                                resume_ip: source_ip_after(source_ips, idx),
                                y_len: process_y_len(y_depth, idx),
                            });
                            emit_instrs(
                                builder,
                                state,
                                helper_abi,
                                jit_module,
                                module,
                                label_map,
                                native_map,
                                ext,
                                frame_ptr,
                                ctx_ptr,
                                zero,
                                deopt_block,
                                callee_slice,
                                Some(&callee_source_ips),
                                Some(cont_block),
                                callee_id,
                                next_inst_id,
                                bif_scratch_count,
                                self_loop,
                                // Inlining happens only in the leaf / S3a path
                                // (recursion mode admits no inline callees).
                                None,
                                &callee_y_depth,
                                bif_table,
                                // Inherit the region's charging decision: the
                                // spliced callee body is charged per-block iff the
                                // head is (an acyclic region). A self-loop head that
                                // inlines a callee keeps S3b's per-iteration
                                // `iter_cost` (charge off), untouched by #207.
                                charge,
                                false,
                                &callee_unwind,
                                None,
                            )?;
                            builder.switch_to_block(cont_block);
                            builder.seal_block(cont_block);
                            block_terminated = false;
                        }
                        None => {
                            builder.ins().jump(deopt_block, &[]);
                            block_terminated = true;
                        }
                    }
                }
            }

            // A local tail call (`call_only`). Two lowerings:
            //
            // NATIVE TAIL CALL (target in `native_map`, planned by
            // `plan_tail_targets`): emit a real Cranelift `call` to the target's
            // native entry over the SAME shared `JitFrame` (args already staged in
            // X, register-transparent) and RETURN its status directly. A tail call
            // has no continuation, so every status flows straight to our caller:
            // on OK the callee wrote the tail result to X0 (which IS our return
            // value) and OK propagates; a non-OK status (a Tier-2 deopt, an
            // unguarded raise) propagates to the OUTERMOST `execute_jit`, which
            // re-runs the outermost function from its saved args in the
            // interpreter -- sound because the whole tail tree is pure + acyclic
            // (`plan_tail_targets` / `native_callable`). Same ABI as the non-tail
            // S3d native call; the only difference is unconditional return.
            //
            // S3b SELF-TAIL BACKEDGE (otherwise): the pre-scan admits a `CallOnly`
            // that is the head calling itself with a matching arity and an empty Y
            // frame, so this instruction IS the loop backedge. The tail call has
            // already written the next iteration's args into x[0..arity]; charge
            // the per-iteration reduction cost, yield if the budget is spent, else
            // branch back to the loop header (the head's entry-label block) which
            // re-reads the updated X regs.
            Instruction::CallOnly { label, arity } => {
                if block_terminated {
                    continue;
                }
                if inst_id == 0
                    && label.0 == self_loop.label
                    && *arity == self_loop.arity
                    && rec.is_none()
                    && let Some(capture) = diagnostics.as_deref_mut()
                {
                    let offset = process_source_ip(source_ips, idx);
                    let source = capture.synthetic(SyntheticSourceKind::Yield, Some(offset));
                    capture.exit(source, NativeExitKind::Yield);
                }
                // RECURSION MODE member tail-call (Shape-1 / SCC tail cycle).
                // Admission guarantees a `CallOnly` in a recursion member
                // targets a fellow SCC member (the tail-cycle increment: mutual
                // / cyclic TAIL recursion, e.g. `p` tail-calls `q`, `q`
                // tail-calls `p`). The body's per-block charge already billed
                // this activation's taken path -- this `CallOnly` included
                // (`StandardCost::cost(CallOnly) == 1`) -- so here we merely
                // CHECK the budget: spent -> UNWIND at this tail-call ip
                // (`resume_ip = callonly_ip`, `len = 0`: a tail call has an
                // empty live Y frame, so the spill is frame-less); the
                // interpreter re-executes the `call_only`, re-entering the JIT
                // with a fresh burst or yielding. Otherwise native-tail-call the
                // member over the shared frame and RETURN its status directly:
                // a tail call has no continuation, so OK (X0 holds the tail
                // result, which IS this function's result) and a non-OK UNWIND
                // both propagate straight up. The caller has no Y frame
                // (`y_open == 0`, admission-fenced) and no continuation to
                // record, so a callee unwind is FORWARDED without spilling --
                // only the innermost budget-spent site produces a spill record.
                // The burst clamp (`recursive` -> `min(fcalls, BURST)`) bounds
                // the native machine-stack depth: each native tail call charges
                // >= 1, so depth <= burst.
                if let Some(rec) = rec.as_ref() {
                    let (member_fid, member_arity, member_ctx_ordinal) = *rec
                        .members
                        .get(&label.0)
                        .expect("recursion admission admits only SCC-member CallOnly");
                    debug_assert!(
                        *arity == member_arity,
                        "a member tail call's arity must match the member's arity"
                    );
                    let fused_tail = rec.fused_tail_labels.contains(&label.0);
                    let mut fused_jump_values = Vec::new();
                    if fused_tail {
                        let arity = member_arity as usize;
                        fused_jump_values.reserve(arity);
                        for i in 0..arity {
                            if let Some(&v) = lattice.vals.get(&i) {
                                fused_jump_values.push(v);
                            } else {
                                fused_jump_values.push(emit_guarded_x_fixnum_value(
                                    builder,
                                    frame_ptr,
                                    deopt_block,
                                    i,
                                ));
                            }
                        }
                        clear_lattice_x(&mut lattice);
                    } else if lattice.active {
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    }
                    let fc = if fused_tail && raw_tail_budget_state {
                        raw_tail_budget.value(builder)
                    } else {
                        builder
                            .ins()
                            .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET)
                    };
                    let spent = builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, fc, 0);
                    // Budget-spent unwind: spill length 0 (y_open == 0 at a tail
                    // call); resume at the callonly ip so the interp re-executes
                    // the tail call.
                    let spent_blk = builder.create_block();
                    let spent_ip = rec_source_ip(rec, idx, source_ips) as i64;
                    unwind_blocks.push(PendingUnwindBlock {
                        block: spent_blk,
                        resume_ip: spent_ip,
                        y_len: 0,
                        replay_cost: 0,
                        materialization: if fused_tail {
                            for _ in 0..member_arity {
                                builder.append_block_param(spent_blk, I64);
                            }
                            if raw_tail_budget_state {
                                builder.append_block_param(spent_blk, I32);
                            }
                            UnwindMaterialization::RawTailArgs {
                                arity: member_arity as usize,
                                carries_fcalls: raw_tail_budget_state,
                            }
                        } else {
                            UnwindMaterialization::Boxed
                        },
                    });
                    let do_call = builder.create_block();
                    let spent_args = if fused_tail {
                        let mut args = fused_jump_values
                            .iter()
                            .copied()
                            .map(BlockArg::from)
                            .collect::<Vec<_>>();
                        if raw_tail_budget_state {
                            args.push(BlockArg::from(fc));
                        }
                        args
                    } else {
                        Vec::new()
                    };
                    builder
                        .ins()
                        .brif(spent, spent_blk, &spent_args, do_call, &[]);
                    builder.seal_block(do_call);
                    builder.switch_to_block(do_call);
                    if fused_tail {
                        let target = *state
                            .label_blocks
                            .get(&(inst_id, label.0))
                            .expect("fused tail target label must be in this body");
                        let mut target_args: Vec<BlockArg> =
                            fused_jump_values.into_iter().map(BlockArg::from).collect();
                        if raw_tail_budget_state {
                            target_args.push(BlockArg::from(fc));
                        }
                        builder.ins().jump(target, &target_args);
                        block_terminated = true;
                        continue;
                    }
                    let fref = jit_module.declare_func_in_func(member_fid, builder.func);
                    let member_ctx = load_local_context(builder, ctx_ptr, member_ctx_ordinal);
                    if rec.tail_return_calls {
                        // Hidden tail-cycle bodies use Cranelift's `tail`
                        // convention, so this edge can discard the current
                        // machine frame instead of growing one native frame per
                        // member hop.
                        builder.ins().return_call(fref, &[frame_ptr, member_ctx]);
                    } else {
                        // Native tail call to the member over the shared frame;
                        // the callee has written the tail result to X0 on OK, or
                        // returns UNWIND on a propagated unwind. Either way,
                        // return the status directly (no continuation, no
                        // own-frame spill).
                        let call = builder.ins().call(fref, &[frame_ptr, member_ctx]);
                        let status = builder.inst_results(call)[0];
                        builder.ins().return_(&[status]);
                    }
                    block_terminated = true;
                    continue;
                }
                if let Some(callee) = native_map.get(&label.0) {
                    // Flush the lattice before a non-self-tail native tail call
                    // (S3e). The callee reads its args from the X slab, but a
                    // lattice-propagating Move earlier in the body may have left
                    // a stale boxed occupant in the slot the callee reads. (The
                    // self-tail backedge below handles its own flush + PHI-arg
                    // passing, so it is excluded from the catch-all; this path
                    // is the gap.)
                    if lattice.active {
                        flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    }
                    let callee_ctx = load_local_context(builder, ctx_ptr, callee.context_ordinal);
                    let fref = jit_module.declare_func_in_func(callee.func_id, builder.func);
                    let call = builder.ins().call(fref, &[frame_ptr, callee_ctx]);
                    let status = builder.inst_results(call)[0];
                    builder.ins().return_(&[status]);
                    block_terminated = true;
                    continue;
                }
                debug_assert!(
                    inst_id == 0 && label.0 == self_loop.label && *arity == self_loop.arity,
                    "emit_instrs reached a CallOnly that is neither a native tail \
                     target nor the admitted self-tail backedge"
                );
                // S3b self-tail backedge -- CFG-exact reduction accounting. The
                // per-block charge at the top of this loop already decremented
                // `frame.fcalls` for every instruction on THIS iteration's taken
                // path, this `CallOnly` included (`StandardCost::cost(CallOnly) ==
                // 1`), so the budget now reflects the iteration's exact cost (only
                // the taken arm of a branchy body). Here we merely CHECK it: budget
                // spent (`fcalls <= 0`) -> yield; else branch back to the loop
                // header, which re-reads the updated X regs for the next iteration.
                // The backedge's own cost is >= 1, so every iteration makes budget
                // progress (never-starve). No `iter_cost` decrement -- that flat
                // whole-body charge over-billed the un-taken arm each iteration.
                //
                // When the unboxed lattice is active, the backedge ALSO: (a) flushes
                // each accumulator's raw lattice value to the X slab via the
                // inline fixnum store fast path (yield coherence: on a
                // budget-yield the loop state must be live in the boxed X bank
                // for the interpreter resume), and (b) passes the raw values as
                // PHI back-edge args so the next iteration reads them directly
                // (no load + guard + extract). An accumulator not in the lattice
                // (flushed mid-body by a non-lattice op and not re-written) is
                // loaded + guarded from the slab; a non-fixnum (e.g. bignum
                // overflow since the last flush) deopts to the interpreter.
                let header = state.label_blocks[&(0, self_loop.label)];
                let mut backedge_args: Vec<cranelift_codegen::ir::Value> = Vec::new();
                if lattice.active {
                    let arity = self_loop.arity as usize;
                    backedge_args.reserve(arity);
                    for i in 0..arity {
                        if let Some(&v) = lattice.vals.get(&i) {
                            backedge_args.push(v);
                            emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, i);
                        } else {
                            let x_base = builder.ins().load(
                                I64,
                                MemFlagsData::trusted(),
                                frame_ptr,
                                X_REGS_OFFSET,
                            );
                            let word = builder.ins().load(
                                I64,
                                MemFlagsData::trusted(),
                                x_base,
                                (i * 8) as i32,
                            );
                            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
                            let is_fix =
                                builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
                            let ok = builder.create_block();
                            builder.ins().brif(is_fix, ok, &[], deopt_block, &[]);
                            builder.seal_block(ok);
                            builder.switch_to_block(ok);
                            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
                            backedge_args.push(val);
                        }
                    }
                    clear_lattice_x(&mut lattice);
                }
                let fc = builder
                    .ins()
                    .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
                let zero32 = builder.ins().iconst(I32, 0);
                let spent = builder.ins().icmp(IntCC::SignedLessThanOrEqual, fc, zero32);
                let allowed = builder.ins().load(
                    I32,
                    MemFlagsData::trusted(),
                    frame_ptr,
                    NATIVE_YIELD_ALLOWED_OFFSET,
                );
                let allowed = builder.ins().icmp_imm(IntCC::NotEqual, allowed, 0);
                let should_yield = builder.ins().band(spent, allowed);
                let backedge_block_args: Vec<BlockArg> =
                    backedge_args.iter().map(|&v| v.into()).collect();
                builder.ins().brif(
                    should_yield,
                    self_loop.yield_block,
                    &[],
                    header,
                    &backedge_block_args,
                );
                block_terminated = true;
            }

            // `call_ext {arity, dest}` -- a non-tail CROSS-MODULE call (P1/P2).
            //
            // `dest` resolves through its persistent dispatch slot in `ext.slots`
            // (every plain ext target gets one; a not-yet-compiled callee routes
            // through the interpreter trampoline). Two stages of codegen:
            //
            //   1. EPOCH GUARD (P1): the caller BAKES the callee's SLOT ADDRESS
            //      into its machine code, so a hot code reload between compile and
            //      call would make its contents STALE. Inline an `atomic_load` of
            //      the global `code_load_epoch` (SeqCst, see `emit_ext_epoch_guard`)
            //      and compare to the compile-time snapshot `ext.epoch0`; if it
            //      MOVED, DEOPT -- the interpreter re-run re-resolves `dest` through
            //      the live `module_table` (OTP late-binding), so a reload is NEVER
            //      served a stale native entry. The load pairs with the reload's
            //      Release bump: observing the new epoch implies the new code is
            //      visible. This closes the concurrent mid-flight reload window the
            //      whole-cache P0 clear cannot (P0 only fires at the next hook entry).
            //
            //   2. SLOT CALL (P2): load the slot's entry word and `call_indirect`
            //      over the SHARED `frame_ptr`/`ctx_ptr` (args already staged in
            //      x[0..arity], register-transparent). A non-OK status PROPAGATES
            //      up (`return_(status)`) to the outermost `execute_jit`, which --
            //      because this function has ext calls -- RE-RUNS the whole region
            //      in the interpreter WITH the process's `module_table` (the
            //      `has_ext_calls` reinterpret path), sound because the region is
            //      pure. A heap UNWIND is first translated to DEOPT because its
            //      resume IP belongs to the callee module.
            Instruction::CallExt { arity: _, dest } => {
                if block_terminated {
                    continue;
                }
                // W3b: a never-returning erlang:error/1 / nif_error/1 call-out can
                // only raise. Jump to the deopt/unwind block (no lattice flush --
                // same convention as the fixnum-guard-miss deopt): the interpreter
                // re-runs the faulting op and raises the exact OTP exception. The
                // block is terminated (the call never returns).
                if is_never_returning_error_call(module, instr) {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                }
                if is_static_append_call_ext(module, instr) {
                    flush_lattice(builder, helper_abi, frame_ptr, ctx_ptr, zero, &mut lattice);
                    STATIC_BIF_CALLEXT_LOWERINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let ret = call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::AppendCallExt,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        zero,
                        zero
                    );
                    let cont_block = builder.create_block();
                    builder.ins().brif(ret, deopt_block, &[], cont_block, &[]);
                    builder.switch_to_block(cont_block);
                    builder.seal_block(cont_block);
                    block_terminated = false;
                    continue;
                }
                let key = dispatch_key_for_ext(module, dest)?;
                if let Some(raw) = ext.raw_fixnum.get(&key).copied() {
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    if charge {
                        charge_reductions(builder, frame_ptr, raw.reduction_cost);
                    }
                    emit_fixnum_arith(
                        builder,
                        helper_abi,
                        frame_ptr,
                        ctx_ptr,
                        zero,
                        deopt_block,
                        raw.op,
                        &FixnumOperand::XReg(raw.a_x),
                        &FixnumOperand::XReg(raw.b_x),
                        raw.dst_x,
                        &mut lattice,
                        None,
                    );
                    block_terminated = false;
                    continue;
                }
                let call = if let Some(ordinal) = ext.slot_ordinal(&key) {
                    // SLOT DISPATCH: atomically load one pointer to the callee's
                    // immutable then load BOTH its entry and exact
                    // code context. The target is either a compiled native pair
                    // or the interpreter-trampoline pair (which returns
                    // JITFRAME_DEOPT). The epoch guard stays per-site: it bounds
                    // a reload's observation window, and sync/clear keeps slot
                    // contents at the caller's generation whenever it passes.
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    let sig_ref = builder.import_signature(main_sig(jit_module, None));
                    let slot_addr = emit_ext_slot_addr(builder, ctx_ptr, ordinal);
                    let target_addr = builder
                        .ins()
                        .iadd_imm(slot_addr, i64::from(DISPATCH_SLOT_TARGET_OFFSET));
                    let target =
                        builder
                            .ins()
                            .atomic_load(I64, MemFlagsData::trusted(), target_addr);
                    let entry = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_ENTRY_OFFSET,
                    );
                    let callee_ctx = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_CODE_CTX_OFFSET,
                    );
                    builder
                        .ins()
                        .call_indirect(sig_ref, entry, &[frame_ptr, callee_ctx])
                } else {
                    // Admission guarantees membership; the `None` arm is defensive.
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let status = builder.inst_results(call)[0];
                emit_ext_unwind_deopt_guard(builder, status);
                let fail = builder.create_block();
                let cont_block = builder.create_block();
                builder.ins().brif(status, fail, &[], cont_block, &[]);
                builder.switch_to_block(fail);
                builder.seal_block(fail);
                builder.ins().return_(&[status]);
                builder.switch_to_block(cont_block);
                builder.seal_block(cont_block);
                block_terminated = false;
            }

            // `call_ext_only {arity, dest}` -- a CROSS-MODULE TAIL call (P1/P2).
            // Same epoch guard + shared-frame native call as `CallExt`, but a tail
            // call has no continuation: the callee has already written the tail
            // result to X0 (== our return value), so its status is returned
            // DIRECTLY (OK propagates the result; a non-OK deopt/exception
            // propagates to the outermost interpreter re-run). As above, a heap
            // UNWIND becomes DEOPT before it crosses the module boundary.
            Instruction::CallExtOnly { arity: _, dest } => {
                if block_terminated {
                    continue;
                }
                // W3b: a never-returning erlang:error/1 / nif_error/1 tail call-out
                // -- jump to the deopt/unwind block (interpreter re-runs + raises).
                if is_never_returning_error_call(module, instr) {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                }
                let key = dispatch_key_for_ext(module, dest)?;
                let call = if let Some(ordinal) = ext.slot_ordinal(&key) {
                    // SLOT DISPATCH (tail form) -- see the `CallExt` arm.
                    emit_ext_epoch_guard(builder, ctx_ptr, ext.epoch0, deopt_block);
                    let sig_ref = builder.import_signature(main_sig(jit_module, None));
                    let slot_addr = emit_ext_slot_addr(builder, ctx_ptr, ordinal);
                    let target_addr = builder
                        .ins()
                        .iadd_imm(slot_addr, i64::from(DISPATCH_SLOT_TARGET_OFFSET));
                    let target =
                        builder
                            .ins()
                            .atomic_load(I64, MemFlagsData::trusted(), target_addr);
                    let entry = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_ENTRY_OFFSET,
                    );
                    let callee_ctx = builder.ins().load(
                        I64,
                        MemFlagsData::trusted(),
                        target,
                        NATIVE_TARGET_CODE_CTX_OFFSET,
                    );
                    builder
                        .ins()
                        .call_indirect(sig_ref, entry, &[frame_ptr, callee_ctx])
                } else {
                    builder.ins().jump(deopt_block, &[]);
                    block_terminated = true;
                    continue;
                };
                let status = builder.inst_results(call)[0];
                emit_ext_unwind_deopt_guard(builder, status);
                builder.ins().return_(&[status]);
                block_terminated = true;
            }

            // All unsupported opcodes were caught in the pre-scan.
            _ => {}
        }
    }

    // Fallthrough at end of function. Leaf mode deopts (re-run). Recursion mode
    // takes a defensive `JITFRAME_BAIL` -- a well-formed function always leaves
    // via `Return` / unwind, so this is reached only if the static analysis was
    // wrong; the hook then marks the function interpreter_only (breaking any
    // re-entry) and re-runs from the saved args.
    if !block_terminated {
        if rec.is_some() {
            let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
            builder.ins().return_(&[bv]);
        } else if process_mode {
            let idx = instrs.len().saturating_sub(1);
            let exit =
                process_exit_block(builder, &mut process_exit_blocks, source_ips, y_depth, idx);
            builder.ins().jump(exit, &[]);
        } else {
            builder.ins().jump(deopt_block, &[]);
        }
    }

    if let Some(return_block) = fused_return_block {
        builder.switch_to_block(return_block);
        if typed_hot_state {
            let params = builder.block_params(return_block);
            let return_value = params[0];
            let fcalls = params[1];
            let cont_len = params[2];
            let stack_base = if state.use_cont_vars {
                builder.use_var(state.cont_stack_var)
            } else {
                builder
                    .ins()
                    .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET)
            };
            emit_typed_cont_pop_dispatch(
                builder,
                helper_abi,
                frame_ptr,
                stack_base,
                ctx_ptr,
                zero,
                &continuation_dispatch,
                return_value,
                fcalls,
                cont_len,
            );
        } else {
            emit_cont_pop_dispatch(builder, frame_ptr, &continuation_dispatch);
        }
    }

    let fused_drain_block = rec
        .as_ref()
        .is_some_and(|r| !r.fused_call_labels.is_empty())
        .then(|| builder.create_block());
    let fused_unwind_block = fused_drain_block.map(|_| {
        let block = builder.create_block();
        builder.append_block_param(block, I64);
        builder.append_block_param(block, I64);
        block
    });

    // Recursion mode: fill every per-instruction / self-call unwind block. In
    // ordinary recursion each block spills the current activation directly. In
    // fused non-tail recursion, many sites need the same spill-plus-continuation
    // drain sequence; route them through one shared cold block so the generated
    // hot body does not carry a duplicate drain loop at every miss edge.
    if let Some(tb) = typed_bail_block {
        builder.switch_to_block(tb);
        let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
        builder.ins().return_(&[bv]);
    }

    for pending in native_yield_blocks {
        builder.switch_to_block(pending.block);
        let params = builder.block_params(pending.block);
        let x0 = params[0];
        let y0 = (pending.y_len > 0).then_some(params[1]);
        let fcalls = params[1 + usize::from(pending.y_len > 0)];
        let cont_len = params[2 + usize::from(pending.y_len > 0)];
        let allowed = builder.ins().load(
            I32,
            MemFlagsData::trusted(),
            frame_ptr,
            NATIVE_YIELD_ALLOWED_OFFSET,
        );
        let allowed = builder.ins().icmp_imm(IntCC::NotEqual, allowed, 0);
        let do_native = builder.create_block();
        let mut fallback_args = vec![BlockArg::from(x0)];
        if let Some(y0) = y0 {
            fallback_args.push(BlockArg::from(y0));
        }
        fallback_args.push(BlockArg::from(fcalls));
        fallback_args.push(BlockArg::from(cont_len));
        builder.ins().brif(
            allowed,
            do_native,
            &[],
            pending.fallback_block,
            &fallback_args,
        );

        builder.switch_to_block(do_native);
        builder.seal_block(do_native);
        emit_native_recursion_yield_return(
            builder,
            helper_abi,
            frame_ptr,
            pending.target_label,
            pending.cont_id,
            pending.resume_ip,
            pending.y_len,
            x0,
            y0,
            fcalls,
            cont_len,
        );
    }

    for pending in unwind_blocks {
        builder.switch_to_block(pending.block);
        if pending.replay_cost != 0 {
            let fcalls = builder
                .ins()
                .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
            let fcalls = builder
                .ins()
                .iadd_imm(fcalls, i64::from(pending.replay_cost));
            emit_store_fcalls(builder, frame_ptr, fcalls);
        }
        match pending.materialization {
            UnwindMaterialization::Boxed => {}
            UnwindMaterialization::RawTailArgs {
                arity,
                carries_fcalls,
            } => {
                let params = builder.block_params(pending.block).to_vec();
                if carries_fcalls {
                    let fcalls = params[arity];
                    emit_store_fcalls(builder, frame_ptr, fcalls);
                }
                if arity <= 2 && fused_unwind_block.is_none() {
                    let raw0 = params.first().copied().unwrap_or(zero);
                    let raw1 = if arity > 1 { params[1] } else { zero };
                    let packed = builder
                        .ins()
                        .iconst(I64, pack_resume_and_len(pending.resume_ip, arity as i64));
                    let status = call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::RawTailUnwind,
                        frame_ptr,
                        ctx_ptr,
                        raw0,
                        raw1,
                        packed
                    );
                    builder.ins().return_(&[status]);
                    continue;
                }
                #[cfg(feature = "test-observability")]
                helper_abi.record_publication(
                    builder,
                    JitNativePublicationKind::UnwindMaterialization,
                    u32::try_from(arity).ok(),
                    Some(0),
                    Vec::new(),
                );
                for (idx, raw) in params.into_iter().take(arity).enumerate() {
                    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, raw, idx);
                }
            }
            UnwindMaterialization::TypedCurrent => {
                let params = builder.block_params(pending.block);
                let x0 = params[0];
                let y0 = (pending.y_len > 0).then_some(params[1]);
                let fcalls = params[1 + usize::from(pending.y_len > 0)];
                let cont_len = params[2 + usize::from(pending.y_len > 0)];
                emit_store_fcalls(builder, frame_ptr, fcalls);
                emit_store_typed_cont_len(builder, frame_ptr, cont_len);
                if let Some(drain) = fused_drain_block {
                    let y0 = y0.unwrap_or(zero);
                    let packed = builder
                        .ins()
                        .iconst(I64, pack_resume_and_len(pending.resume_ip, pending.y_len));
                    call_helper!(
                        builder,
                        helper_abi,
                        NativeHelper::TypedCurrentSpill,
                        frame_ptr,
                        ctx_ptr,
                        x0,
                        y0,
                        packed
                    );
                    builder.ins().jump(drain, &[]);
                    continue;
                }
                emit_materialize_typed_current_frame(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    x0,
                    y0,
                    pending.y_len,
                );
            }
        }
        let rip = builder.ins().iconst(I64, pending.resume_ip);
        let lenv = builder.ins().iconst(I64, pending.y_len);
        if let Some(shared) = fused_unwind_block {
            builder
                .ins()
                .jump(shared, &[BlockArg::from(rip), BlockArg::from(lenv)]);
            continue;
        }
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            lenv,
            zero
        );
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
    }

    if let Some(shared) = fused_unwind_block {
        builder.switch_to_block(shared);
        let params = builder.block_params(shared);
        let rip = params[0];
        let lenv = params[1];
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            lenv,
            zero
        );
        let drain = fused_drain_block.expect("fused unwind block requires a drain block");
        builder.ins().jump(drain, &[]);
    }

    if let Some(drain) = fused_drain_block {
        builder.switch_to_block(drain);
        if typed_hot_state {
            emit_typed_unwind_continuation_drain(
                builder,
                helper_abi,
                frame_ptr,
                ctx_ptr,
                zero,
                &continuation_dispatch,
            );
        } else {
            emit_unwind_continuation_drain(
                builder,
                helper_abi,
                frame_ptr,
                ctx_ptr,
                zero,
                &continuation_dispatch,
            );
        }
    }

    for pending in process_exit_blocks {
        builder.switch_to_block(pending.block);
        let packed = builder
            .ins()
            .iconst(I64, pack_resume_and_len(pending.resume_ip, pending.y_len));
        let shim = match pending.step {
            ProcessExitStep::Continue => NativeHelper::ProcessExitContinue,
            ProcessExitStep::Wait => NativeHelper::ProcessExitWait,
        };
        let status = call_helper!(
            builder, helper_abi, shim, frame_ptr, ctx_ptr, packed, zero, zero
        );
        builder.ins().return_(&[status]);
    }

    Ok(())
}

/// Whole-region S3a inline predicate. Walks `slice` (a head or callee body) and
/// returns `Ok(())` iff every op is either JIT-able at Tier 1 or a local `Call`
/// whose callee is itself inlinable (recursively). A callee is inlinable when it
/// (a) resolves to a local `FunctionIr`, (b) is not already on the inline stack
/// (cycle guard -- self/mutual recursion never inlines), and (c) keeps the
/// running total inlined IR-instruction count under `budget`. Any failure
/// rejects the WHOLE region (the head stays interpreter-only -- no partial
/// regions in S3a). `CallExt` and every other unsupported op are rejected via
/// `unsupported_name`, so cross-module calls defer to a later sub-chunk.
/// See `docs/perf/experiments/jit-s3-inter-function-inlining.md`.
///
/// `CallOnly` (a local tail call) handling has three cases, in order:
///  1. The self-tail loop backedge (head calling itself, empty Y) -- accepted;
///     `emit_instrs` lowers it as a native reduction-yielding loop (S3b).
///  2. A `native`-set member -- the caller PLANNED this tail target as a native
///     JIT->JIT tail call (`plan_tail_targets`), so `emit_instrs` lowers it to a
///     native call whose status is returned directly. Accepted here without
///     recursing (the target is compiled as its own function).
///  3. `tailcall_recurse == true` (the `native_callable` transitive-validation
///     context only) -- recurse into the tail target's body with the cycle guard
///     to prove it is pure + JIT-able + ACYCLIC, exactly as a non-tail `Call` is
///     validated. This is what lets a tail-call CHAIN (`f` tail-calls `g`, `g`
///     tail-calls `h`) form: each link is validated transitively. The cycle
///     guard rejects mutual/self tail recursion (would native-recurse unbounded
///     and never yield), so those stay on the deopt path.
///
/// Otherwise the tail call is rejected (`Err("CallOnly")`) and the whole region
/// stays interpreter-only.
#[allow(clippy::too_many_arguments)]
fn region_inlinable(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    inline_stack: &mut Vec<(ModuleAtomIndex, u32)>,
    budget: &mut usize,
    native: &HashSet<u32>,
    tailcall_recurse: bool,
    ext_caller: bool,
    bif_table: &BifTable,
) -> Result<(), &'static str> {
    // Running Y-stack depth (Allocate/Deallocate balance) in THIS instance's
    // linear scan. Used only to prove the Y-stack is empty at a self-tail backedge
    // (S3b): the region-local scratch Y is not preserved across a yield.
    let mut y_open: usize = 0;
    for instr in slice {
        if let Instruction::Call { label, .. } = instr {
            // S3d: a `native`-marked callee is reached by a native JIT->JIT call,
            // NOT inlined -- it is a separate compiled function (validated + built
            // by `compile_function`), so it is a leaf w.r.t. THIS function's
            // inline tree: do not recurse into it and do not charge the budget.
            if native.contains(&label.0) {
                continue;
            }
            let callee = label_map
                .get(&label.0)
                .copied()
                .ok_or("Call-unresolved-callee")?;
            if inline_stack
                .iter()
                .any(|(n, a)| *n == callee.name && *a == callee.arity)
            {
                return Err("Call-recursive-inline");
            }
            let (s, e) = function_instruction_range(module, callee);
            let callee_slice = &module.instructions[s..e];
            if callee_slice.len() > *budget {
                return Err("Call-inline-budget");
            }
            *budget -= callee_slice.len();
            inline_stack.push((callee.name, callee.arity));
            let res = region_inlinable(
                module,
                label_map,
                callee_slice,
                inline_stack,
                budget,
                native,
                tailcall_recurse,
                ext_caller,
                bif_table,
            );
            inline_stack.pop();
            res?;
        } else if let Instruction::CallOnly { label, arity } = instr {
            // S3b: a tail call to THIS head function is a native LOOP backedge, not
            // a recursive inline. Accept only at the head level (inline depth 1),
            // for a matching target + arity, and only when the Y-stack is provably
            // empty here (no open frame) -- the region-local scratch Y is not
            // preserved across a yield, so a loop-carried Y frame would be lost.
            //
            // NON-CASE (verified by BEAM disassembly): `y_open != 0` at a self-tail
            // `CallOnly` cannot occur in valid BEAM. A tail call ALWAYS cleans its
            // frame -- either there is none (`call_only`, e.g. a pure X-register
            // accumulator loop) or `call_last N Label Dealloc` deallocates the frame
            // and THEN tail-calls, which DREAM lowers to `Deallocate(N) + CallOnly`,
            // driving `y_open` back to 0 before this point (the `Deallocate` arm
            // below). So a genuine Y-frame loop (`allocate` ... `call helper` ...
            // `call_last`) passes too. A live frame at a tail call would leak, which
            // the BEAM compiler never emits. The fence is therefore defensive and is
            // never observed to reject a real self-tail loop; a "loop-carried Y"
            // increment would only matter for backward-`Jump` loops (a live frame
            // across a within-function back-edge), which the JIT rejects wholesale
            // via the unsupported-`Jump` check -- a separate, larger feature.
            let is_self_tail = inline_stack.len() == 1
                && *arity == inline_stack[0].1
                && label_map
                    .get(&label.0)
                    .is_some_and(|c| c.name == inline_stack[0].0 && c.arity == inline_stack[0].1)
                && y_open == 0;
            if is_self_tail {
                // The self-tail backedge; `emit_instrs` lowers it (S3b loop).
            } else if native.contains(&label.0) {
                // A PLANNED native tail-call target (`plan_tail_targets`): it is
                // compiled as its own function; `emit_instrs` lowers this
                // `CallOnly` to a native call whose status is returned directly.
                // Do not recurse (the target's tree was validated at plan time).
            } else if tailcall_recurse {
                // `native_callable` transitive validation: prove the tail target
                // is pure + JIT-able + acyclic by recursing, exactly like a
                // non-tail `Call`. The cycle guard rejects mutual/self tail
                // recursion (unbounded native recursion, no reduction yield).
                let callee = label_map
                    .get(&label.0)
                    .copied()
                    .ok_or("CallOnly-unresolved-callee")?;
                if callee.arity != *arity {
                    return Err("CallOnly-arity-mismatch");
                }
                if inline_stack
                    .iter()
                    .any(|(n, a)| *n == callee.name && *a == callee.arity)
                {
                    return Err("CallOnly-recursive-tail");
                }
                let (s, e) = function_instruction_range(module, callee);
                let callee_slice = &module.instructions[s..e];
                inline_stack.push((callee.name, callee.arity));
                let res = region_inlinable(
                    module,
                    label_map,
                    callee_slice,
                    inline_stack,
                    budget,
                    native,
                    tailcall_recurse,
                    ext_caller,
                    bif_table,
                );
                inline_stack.pop();
                res?;
            } else {
                return Err("CallOnly");
            }
        } else if is_static_append_call_ext(module, instr) {
            // Static `erlang:++/2` is a BIF call_ext shape, not a user-module
            // cross-module call. The emitter lowers it through the dedicated
            // append shim and deopts on error to preserve canonical CallExt
            // exception frames.
        } else if matches!(
            instr,
            Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
        ) {
            // A cross-module call. In EXT-CALLER mode a HEAD-LEVEL cross-module
            // `CallExt`/`CallExtOnly` is lowered via the epoch-guarded ext path
            // (its target was resolved by `plan_ext_caller` to a dispatch slot in
            // `ext.slots`), so here it is a leaf boundary: not inlined, not
            // charged. This is what admits a head that MIXES a same-module
            // `Call`/`CallOnly` with a cross-module call. Deeper in an inlined
            // callee's tree (`inline_stack.len() > 1`) there is NO ext context for
            // the nested target, so it rejects -- keeping the mixed scope to
            // head-level ext + ext-FREE local trees (nested ext stays on deopt).
            // Outside ext-caller mode every cross-module call rejects (today's
            // behaviour), routed through `unsupported_name` for the exact name.
            if !(ext_caller && inline_stack.len() == 1) {
                return Err(unsupported_name(module, instr, bif_table).unwrap_or("CallExt"));
            }
        } else if let Instruction::Allocate { stack_need, .. }
        | Instruction::AllocateHeap { stack_need, .. } = instr
        {
            y_open += *stack_need as usize;
        } else if let Instruction::Deallocate { n } = instr {
            y_open = y_open.saturating_sub(*n as usize);
        } else if let Some(name) = unsupported_name(module, instr, bif_table) {
            return Err(name);
        }
    }
    Ok(())
}

/// The S3d native-call plan for one function's compiled body: the set of callee
/// entry labels reached by a native JIT->JIT call rather than inlined. v1 policy
/// (kept deliberately simple -- the bench drives any refinement): native-call a
/// local callee iff it is called >=2 times in this function's OWN slice (the
/// caller-fold: pay the seam entry once, then cheap native calls). All other
/// calls follow the S3a inline path. A native target must additionally be
/// native-callable (pure + acyclic transitively -- checked by
/// [`native_callable`]); if a >=2-call callee is NOT native-callable the whole
/// region does not form. Returns `Err` if a native target is impure/recursive.
fn plan_native_targets(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    self_mfa: (&ModuleAtomIndex, u32),
    policy: NativeLoweringPolicy,
    bif_table: &BifTable,
) -> Result<HashSet<u32>, &'static str> {
    // Budget-bump A/B baseline: force every callee onto the S3a inline path so
    // the lab can measure inline-N-copies vs the native call on the same module.
    if policy.force_inline_only {
        return Ok(HashSet::new());
    }
    // The first rejected repeated callee becomes the source entry's typed
    // rejection provenance, so visit candidates in canonical label order.
    let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
    for instr in slice {
        if let Instruction::Call { label, .. } = instr {
            *counts.entry(label.0).or_insert(0) += 1;
        }
    }
    let mut native: HashSet<u32> = HashSet::new();
    for (label_n, count) in counts {
        if count < 2 {
            continue;
        }
        let callee = label_map
            .get(&label_n)
            .copied()
            .ok_or("Call-unresolved-callee")?;
        // A native target must be pure + acyclic transitively (the ratified
        // soundness invariant for re-run-from-outermost). The self mfa seeds the
        // cycle guard so a callee that reaches back to THIS function is rejected.
        native_callable(module, label_map, callee, self_mfa, bif_table)?;
        native.insert(label_n);
    }
    Ok(native)
}

/// The native TAIL-call plan for one function's compiled body: the set of local
/// `CallOnly` target labels that lower to a native JIT->JIT tail call (a `call`
/// to the target's native entry whose status is returned directly) rather than
/// deopting the whole function to the interpreter.
///
/// A `CallOnly` target is admitted iff it is (a) a resolvable local function of
/// matching arity, (b) NOT the function itself (a self tail call is the S3b loop
/// backedge, lowered separately -- never a native tail call), and (c)
/// native-callable: pure + JIT-able + ACYCLIC over the whole transitive
/// `Call`/`CallOnly` tree (`native_callable`, which now recurses tail edges).
/// Acyclicity is the load-bearing fairness/soundness guard: a tail-call cycle
/// (mutual or self tail recursion) would native-recurse unbounded and never
/// charge/yield reductions, so it is rejected and stays on the deopt path -- as
/// does a target whose tree reaches an unsupported/impure op or a non-tail
/// recursion SCC. A non-admitted `CallOnly` is simply left out of the set; the
/// caller's `region_inlinable` pre-scan then rejects it, keeping the whole
/// function interpreter-only (the correct fallback).
///
/// Soundness of the direct return: the whole transitive tree is pure, so a
/// callee status other than OK (a Tier-2 deopt, an unguarded raise) propagates
/// to the OUTERMOST `execute_jit`, which re-runs the outermost function from its
/// saved args in the interpreter -- reproducing the exact result/exception. On
/// OK the callee has already written the tail result to X0, which is exactly the
/// caller's own return value, so returning the callee's OK status is correct.
fn plan_tail_targets(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    slice: &[Instruction],
    self_mfa: (&ModuleAtomIndex, u32),
    self_entry: u32,
    policy: NativeLoweringPolicy,
    bif_table: &BifTable,
) -> HashSet<u32> {
    // Budget-bump A/B baseline parity: when the lab forces max-inline, a general
    // tail call has no continuation to inline into, so there is nothing to force
    // -- but honour the knob by planning no native tail calls (the function then
    // deopts, matching the pre-tail-call baseline).
    if policy.force_inline_only {
        return HashSet::new();
    }
    let mut tails: HashSet<u32> = HashSet::new();
    for instr in slice {
        if let Instruction::CallOnly { label, arity } = instr {
            // Self tail call -> S3b loop backedge, handled by `is_self_tail`.
            if label.0 == self_entry {
                continue;
            }
            let Some(callee) = label_map.get(&label.0).copied() else {
                continue;
            };
            if callee.arity != *arity {
                continue;
            }
            if native_callable(module, label_map, callee, self_mfa, bif_table).is_ok() {
                tails.insert(label.0);
            }
        }
    }
    tails
}

/// True (`Ok`) iff `callee` and its whole transitive callee tree are pure +
/// JIT-able + acyclic -- the requirement for a native JIT->JIT call target. Uses
/// [`region_inlinable`] with an UNBOUNDED budget (a native callee may be any
/// size) and no nested native set: the check only cares that the tree is
/// JIT-compilable at all (the callee's own compile decides inline-vs-native for
/// its sub-callees). `ancestor` seeds the cycle guard so mutual native recursion
/// (A native-calls B, B native-calls A) is rejected.
fn native_callable(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    callee: &FunctionIr,
    ancestor: (&ModuleAtomIndex, u32),
    bif_table: &BifTable,
) -> Result<(), &'static str> {
    let (s, e) = function_instruction_range(module, callee);
    let callee_slice = &module.instructions[s..e];
    let mut stack = vec![(*ancestor.0, ancestor.1), (callee.name, callee.arity)];
    let mut budget = usize::MAX;
    let empty = HashSet::new();
    // `tailcall_recurse = true`: a native-call target's transitive tree may
    // contain local tail calls (`CallOnly`); validate them by recursion with the
    // cycle guard so a tail-call CHAIN is admissible and a tail cycle is rejected.
    // `ext_caller = false`: a native-call target's tree must be ext-FREE (a nested
    // cross-module call has no ext context over a foreign frame), so a `CallExt`
    // anywhere in the tree rejects it as a native target -- keeping the mixed
    // admission scoped to head-level ext calls only.
    region_inlinable(
        module,
        label_map,
        callee_slice,
        &mut stack,
        &mut budget,
        &empty,
        true,
        false,
        bif_table,
    )
}

// ---------------------------------------------------------------------------
// Cross-module CallExt caller admission (P1/P2)
// ---------------------------------------------------------------------------

/// True iff `instr` is a native-record opcode whose shim reads
/// `JitFrame.module` (or, conservatively, any native-record op). Such an op is
/// module-dependent, so a function containing one is NOT safe to native-call
/// over a foreign caller's shared frame (the record would resolve against the
/// CALLER's module). Excludes the whole family for robustness.
fn is_native_record_op(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::PutRecord { .. }
    )
}

fn raw_ext_fixnum_for_instr<'a>(
    module: &DreamModule,
    ext: &'a ExtCallCtx,
    instr: &Instruction,
) -> Option<&'a ExtRawFixnumOp> {
    let Instruction::CallExt { dest, .. } = instr else {
        return None;
    };
    let key = dispatch_key_for_ext(module, dest).ok()?;
    ext.raw_fixnum.get(&key)
}

/// True iff `func_ir` and its whole transitive SAME-MODULE `Call`/`CallOnly`
/// tree are MODULE-AGNOSTIC: no native-record opcode (which reads
/// `JitFrame.module`) and no cross-module `CallExt`/`CallExtOnly`. A
/// module-agnostic function runs correctly over ANY caller's shared frame -- the
/// P2 requirement for being a native cross-module `CallExt` target (combined with
/// non-recursive + no ext calls, checked by the caller). A cycle in the tree
/// short-circuits to `true` for that edge: a recursive function is never
/// `ext_callable` anyway (its `recursive` flag gates it), so the walk only needs
/// to terminate.
fn region_module_agnostic(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let mut stack: Vec<(ModuleAtomIndex, u32)> = Vec::new();
    module_agnostic_walk(module, &label_map, func_ir, &mut stack)
}

fn module_agnostic_walk(
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    func_ir: &FunctionIr,
    stack: &mut Vec<(ModuleAtomIndex, u32)>,
) -> bool {
    if stack
        .iter()
        .any(|(n, a)| *n == func_ir.name && *a == func_ir.arity)
    {
        return true; // cycle edge: terminate (recursive => not ext_callable regardless)
    }
    stack.push((func_ir.name, func_ir.arity));
    let (s, e) = function_instruction_range(module, func_ir);
    let mut ok = true;
    for instr in &module.instructions[s..e] {
        if is_native_record_op(instr)
            || (!is_static_append_call_ext(module, instr)
                && matches!(
                    instr,
                    Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                ))
        {
            ok = false;
            break;
        }
        if let Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } = instr
            && let Some(callee) = label_map.get(&label.0).copied()
            && !module_agnostic_walk(module, label_map, callee, stack)
        {
            ok = false;
            break;
        }
    }
    stack.pop();
    ok
}

// ---------------------------------------------------------------------------
// Recursion mode (Shape-1 non-tail self-recursion) admission
// ---------------------------------------------------------------------------

/// A validated member of a recursion SCC: its IR plus the per-instruction
/// Y-depth (spill lengths) that recursion admission produced for it.
struct SccMember {
    func_ir: FunctionIr,
    y_depth: Vec<usize>,
    cache_guarded_x_operands: bool,
}

/// Maximum SCC size admitted to recursion mode. Real mutual recursion is 2-3
/// functions; a giant SCC (unlikely, and expensive to batch-compile) stays
/// interpreted.
const RECURSION_SCC_MAX: usize = 8;

/// Recursion-mode admission, unified across increment 1 (self-recursion),
/// increment 2 (mutual recursion), and tail-call cycles (mutual/cyclic TAIL
/// recursion). If the head participates in a closed local recursion SCC -- a
/// set `S` of same-module functions reachable from the head over NON-tail `Call`
/// and/or TAIL `CallOnly` edges, closed under those edges, `|S| <=
/// RECURSION_SCC_MAX`, with the head ON an admitted cycle -- return the ordered
/// members (head first), each admitted (`recursion_admit`) and Y-depth-analysed.
/// Otherwise `None` (the caller runs the non-recursion inline/native/leaf path).
/// A depth-1 self-`Call` is the `|S|=1` case -- ONE code path, no self-only
/// special-casing.
///
/// Requiring the head to be on a cycle is what keeps a plain acyclic helper call
/// (`h -> g`, `g` a leaf) OUT of recursion mode: that is better served by the
/// inline/native path, which need not pay the burst/unwind machinery.
///
/// CYCLE ADMISSION (the tail-call-cycle increment). Two cycle shapes admit:
///   * a NON-TAIL cycle: any `Call` edge back to the head (a self-`Call` is the
///     length-1 case; a partner `Call` is mutual non-tail recursion), or
///   * a MULTI-FUNCTION TAIL cycle: a `CallOnly` edge back to the head from a
///     DIFFERENT member (e.g. `p` tail-calls `q`, `q` tail-calls `p`).
///
/// A pure SELF-tail loop (the head tail-calling ITSELF, `|S|==1`) is NOT
/// admitted here: it is the S3b native reduction-yielding loop (lowered as a
/// tight backedge in `compile_one`), not the burst/unwind recursion path. The
/// self-tail edge sets neither flag below, so a head whose only cycle is a
/// self-`CallOnly` falls through to `compile_one`'s S3b handling. A self-`Call`
/// (non-tail) DOES admit (increment 1); a head mixing a self-`Call` with a
/// self-`CallOnly` admits via the `Call` edge and the `CallOnly` lowers as a
/// recursion-mode member tail call (correct, just not the tightest loop).
/// Within the forward-reachable set `order` (built by `recursion_scc`'s BFS from
/// the head), return the entry labels of the functions from which `head_label`
/// is reachable BACK over local `Call`/`CallOnly` edges. Intersected with `order`
/// this is the head's strongly-connected component -- the members mutually
/// recursive with the head. Any cycle through the head stays inside `order`, so
/// reverse edges are computed over `order` alone.
fn scc_members_reaching_head(
    head_label: u32,
    order: &[&FunctionIr],
    module: &DreamModule,
) -> HashSet<u32> {
    let in_order: HashSet<u32> = order.iter().map(|f| f.entry.0).collect();
    // reverse[callee] = callers of `callee` that are themselves in `order`.
    let mut reverse: HashMap<u32, Vec<u32>> = HashMap::new();
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let tgt = match instr {
                Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
                _ => continue,
            };
            if in_order.contains(&tgt) {
                reverse.entry(tgt).or_default().push(f.entry.0);
            }
        }
    }
    let mut reached: HashSet<u32> = HashSet::new();
    reached.insert(head_label);
    let mut stack = vec![head_label];
    while let Some(n) = stack.pop() {
        if let Some(preds) = reverse.get(&n) {
            for &p in preds {
                if reached.insert(p) {
                    stack.push(p);
                }
            }
        }
    }
    reached
}

fn recursion_scc(
    module: &DreamModule,
    head: &FunctionIr,
    bif_table: &BifTable,
) -> Option<Vec<SccMember>> {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();

    // BFS the local call graph over NON-tail `Call` AND tail `CallOnly` edges
    // from the head. `order` is discovery order (head first); `in_set` dedups by
    // entry label. A `Call`/`CallOnly` target that does not resolve to a local
    // function, or whose arity disagrees with the resolved function, is malformed
    // for a clean SCC -> bail (the non-recursion path handles it).
    // `head_on_cycle_call` is set by any `Call` edge back to the head (self or
    // mutual non-tail recursion). `head_on_tail_cycle_multi` is set by a
    // `CallOnly` edge back to the head from a DIFFERENT member (a multi-function
    // tail cycle); a self-tail edge sets NEITHER (S3b owns it).
    let mut in_set: HashSet<u32> = HashSet::new();
    in_set.insert(head.entry.0);
    let mut order: Vec<&FunctionIr> = vec![head];
    let mut queue: std::collections::VecDeque<&FunctionIr> = std::collections::VecDeque::new();
    queue.push_back(head);
    let mut head_on_cycle_call = false;
    let mut head_on_tail_cycle_multi = false;

    while let Some(f) = queue.pop_front() {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let (label, arity, is_tail) = match instr {
                Instruction::Call { label, arity } => (label, arity, false),
                Instruction::CallOnly { label, arity } => (label, arity, true),
                _ => continue,
            };
            let callee = label_map.get(&label.0)?;
            if callee.arity != *arity {
                return None;
            }
            if label.0 == head.entry.0 {
                if is_tail {
                    // A self-tail edge (head -> head via CallOnly) is S3b's
                    // territory; only a DIFFERENT member's tail edge to the head
                    // opens an admitted multi-function tail cycle.
                    if f.entry.0 != head.entry.0 {
                        head_on_tail_cycle_multi = true;
                    }
                } else {
                    head_on_cycle_call = true;
                }
            }
            if in_set.insert(label.0) {
                if in_set.len() > RECURSION_SCC_MAX {
                    return None;
                }
                order.push(callee);
                queue.push_back(callee);
            }
        }
    }

    if !(head_on_cycle_call || head_on_tail_cycle_multi) {
        return None;
    }

    // Restrict `order` (everything forward-reachable from the head) to the head's
    // TRUE SCC: keep only functions from which the head is reachable BACK, i.e.
    // mutually recursive with it. A one-way callee -- e.g. sieve's
    // list-comprehension helper `-sieve/1-lc$^0/1-0-/2`, which sieve calls but
    // which never calls sieve -- is NOT a recursion member; it lowers as a
    // non-member native call-out (planned in `compile_scc`). Without this,
    // a one-way callee's own opcodes (the helper's cold `call_ext_only
    // erlang:error/1`) would reject the whole SCC. The head is trivially in its
    // own SCC; a pure self-recursion stays the singleton, mutual recursion keeps
    // both partners.
    let reaches_head = scc_members_reaching_head(head.entry.0, &order, module);
    let order: Vec<&FunctionIr> = order
        .into_iter()
        .filter(|f| reaches_head.contains(&f.entry.0))
        .collect();

    // The member `(entry-label, arity)` set, for per-member call-target checks.
    // Both `Call` and `CallOnly` targets are members; `recursion_admit` admits a
    // member `CallOnly` (tail call) as well as a member `Call` (non-tail).
    let members: HashSet<(u32, u32)> = order.iter().map(|f| (f.entry.0, f.arity)).collect();

    let cache_guarded_x_operands = head_on_tail_cycle_multi;

    // Admit every member (Tier set + verified Y-depth). Any rejection fails the
    // WHOLE SCC (sound: the interpreter is always a correct executor).
    let mut result = Vec::with_capacity(order.len());
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        let y_depth =
            recursion_admit(module, &module.instructions[s..e], &members, bif_table).ok()?;
        result.push(SccMember {
            func_ir: (*f).clone(),
            y_depth,
            cache_guarded_x_operands,
        });
    }
    Some(result)
}

/// The in-slice label targets an instruction may branch to (fail labels + select
/// cases), for the recursion-mode Y-depth join verification. Deopt-only ops
/// (`get_tuple_element`, `put_map_*`, ...) branch to the shadow unwind block, not
/// an in-slice label, so they contribute no target here. `NO_FAIL` (label 0) is
/// filtered by the caller.
fn branch_target_labels(instr: &Instruction) -> Vec<u32> {
    match instr {
        Instruction::GcBif2 { fail, .. }
        | Instruction::Bif2 { fail, .. }
        | Instruction::GcBif1 { fail, .. }
        | Instruction::Bif1 { fail, .. }
        | Instruction::IsEqExact { fail, .. }
        | Instruction::IsGe { fail, .. }
        | Instruction::IsLt { fail, .. }
        | Instruction::IsInteger { fail, .. }
        | Instruction::IsAtom { fail, .. }
        | Instruction::IsPid { fail, .. }
        | Instruction::IsList { fail, .. }
        | Instruction::IsNil { fail, .. }
        | Instruction::IsNonemptyList { fail, .. }
        | Instruction::IsTuple { fail, .. }
        | Instruction::IsMap { fail, .. }
        | Instruction::IsFloat { fail, .. }
        | Instruction::IsNumber { fail, .. }
        | Instruction::IsBinary { fail, .. }
        | Instruction::IsReference { fail, .. }
        | Instruction::IsPort { fail, .. }
        | Instruction::IsFunction { fail, .. }
        | Instruction::IsBoolean { fail, .. }
        | Instruction::IsBitstring { fail, .. }
        | Instruction::IsFunction2 { fail, .. }
        | Instruction::TestArity { fail, .. }
        | Instruction::IsTaggedTuple { fail, .. }
        | Instruction::HasMapFields { fail, .. }
        | Instruction::GetMapElements { fail, .. }
        | Instruction::IsAnyNativeRecord { fail, .. }
        | Instruction::IsNativeRecord { fail, .. }
        | Instruction::GetRecordElements { fail, .. }
        | Instruction::IsRecordAccessible { fail, .. }
        | Instruction::GetRecordField { fail, .. }
        | Instruction::BsMatch { fail, .. }
        | Instruction::BsGetBinary2 { fail, .. } => vec![fail.0],
        Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(fail),
            ..
        }
        | Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(fail),
            ..
        } => vec![fail.0],
        Instruction::SelectVal { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        Instruction::SelectTupleArity { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        _ => Vec::new(),
    }
}

/// True if `instr`'s recursion-mode codegen TERMINATES the current basic block
/// (so the textual fall-through is unreachable). Mirrors what `emit_instrs`
/// emits: `Return` returns, `select_*` and the native-record guards jump away,
/// `func_info` unwinds. (`func_info` never appears in a head slice -- the slice
/// ends before the next function's prologue -- but is handled for safety.)
fn recursion_terminates_block(module: &DreamModule, instr: &Instruction) -> bool {
    // W3b: a never-returning erlang:error/1 / nif_error/1 call-out jumps to the
    // unwind block and never falls through, so the textual fall-through is
    // unreachable (like `raise`). Marking it a terminator keeps the depth-join
    // check from spuriously rejecting the (dead) code after a base-clause error
    // tail.
    if is_never_returning_error_call(module, instr) {
        return true;
    }
    matches!(
        instr,
        Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::SelectVal { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
    )
}

/// Compute the pre-instruction Y-frame depth for an acyclic leaf/inlining
/// body. Heap-reservation unwinds need this per-activation length because every
/// inlined function shares one native Y-stack. Treating the total native stack
/// length as the current frame would merge callers and callees into one BEAM
/// activation when the interpreter reconstructs the call stack.
fn leaf_y_depth(module: &DreamModule, instrs: &[Instruction]) -> Result<Vec<usize>, &'static str> {
    let mut depth = vec![0usize; instrs.len()];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open = 0usize;
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            match label_depth.get(n) {
                Some(&expected) => {
                    if reachable && y_open != expected {
                        return Err("leaf-y-depth-join");
                    }
                    y_open = expected;
                }
                None => {
                    label_depth.insert(*n, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;
        match instr {
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            _ => {}
        }

        for target in branch_target_labels(instr) {
            if target == 0 {
                continue;
            }
            match label_depth.get(&target) {
                Some(&expected) if expected != y_open => {
                    return Err("leaf-y-depth-branch");
                }
                Some(_) => {}
                None => {
                    label_depth.insert(target, y_open);
                }
            }
        }

        reachable = !recursion_terminates_block(module, instr);
    }

    Ok(depth)
}

/// Admit ONE recursion-SCC member and produce its per-instruction PRE-execution
/// Y-depth (the number of live Y slots), used as the compile-time spill length
/// at every unwind site. `members` is the `(entry-label, arity)` set of the whole
/// SCC (a self-recursion is the singleton case). Rejects (falling the whole SCC
/// back to the interpreter, which is always sound) if: a `Call` targets a
/// non-member; a `CallOnly` targets a non-member, or has a non-empty live Y frame
/// at the call (a defensive fence -- valid BEAM tail calls always clean their
/// frame); a `Trim` appears (its Y-depth effect is not modelled by the JIT's
/// no-op lowering); any op outside the Tier-1/Tier-2 support set appears; or the
/// Y-depth cannot be statically verified consistent at a control-flow join. A
/// `CallOnly` to a fellow member IS admitted (the tail-call-cycle increment): it
/// lowers as a budget-checked native tail call that unwinds on budget exhaustion
/// (spill length 0 at the call site -- the Y frame is empty there).
fn recursion_admit(
    module: &DreamModule,
    instrs: &[Instruction],
    members: &HashSet<(u32, u32)>,
    bif_table: &BifTable,
) -> Result<Vec<usize>, &'static str> {
    let n = instrs.len();
    let mut depth = vec![0usize; n];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open: usize = 0;
    // Whether the current point is reachable by fall-through (false right after a
    // block terminator, until the next label re-establishes reachability).
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n: ln } = instr {
            // Adopt (or verify) the depth established by branches into this label.
            match label_depth.get(ln) {
                Some(&d) => {
                    if reachable && y_open != d {
                        return Err("recursion-y-depth-join");
                    }
                    y_open = d;
                }
                None => {
                    label_depth.insert(*ln, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;

        match instr {
            Instruction::Call { .. } => {
                // A `Call` to a fellow SCC member lowers as a native member call
                // / fused CPS push. A NON-member `Call` (e.g. sieve's
                // list-comprehension helper) lowers as a native single-shot
                // call-out, provided `compile_scc` can plan the callee to a
                // single-shot native function; if it cannot, the whole SCC falls
                // back to the interpreter via the leaf path (see
                // `plan_recursion_call_outs`). Neither changes the Y-frame depth,
                // so admission does not distinguish them here.
            }
            Instruction::CallOnly { label, arity } => {
                // A tail call to a fellow SCC member lowers as a recursion-mode
                // native tail call (budget-checked, unwind-propagating). A tail
                // call to a NON-member rejects the whole SCC.
                if !members.contains(&(label.0, *arity)) {
                    return Err("recursion-call-only-nonmember");
                }
                // Defensive fence mirroring the S3b self-tail invariant: a
                // `CallOnly` in valid BEAM always has an empty live Y frame
                // (`call_only` has no frame, or `call_last N L D` lowers to
                // `Deallocate(N) + CallOnly`, driving `y_open` to 0 first). The
                // spill length at a tail-call unwind site is this instruction's
                // `y_depth` (= `y_open`); a non-zero value would lose the frame
                // on a mid-cycle yield, so reject defensively (the interpreter
                // is always a correct executor).
                if y_open != 0 {
                    return Err("recursion-call-only-y-open");
                }
            }
            Instruction::Trim { .. } => return Err("recursion-trim"),
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            other => {
                if let Some(name) = unsupported_name(module, other, bif_table) {
                    return Err(name);
                }
                for tgt in branch_target_labels(other) {
                    if tgt == 0 {
                        continue;
                    }
                    match label_depth.get(&tgt) {
                        Some(&d) => {
                            if d != y_open {
                                return Err("recursion-y-depth-branch");
                            }
                        }
                        None => {
                            label_depth.insert(tgt, y_open);
                        }
                    }
                }
            }
        }

        reachable = !recursion_terminates_block(module, instr);
    }

    Ok(depth)
}

fn process_branch_target_labels(instr: &Instruction) -> Vec<u32> {
    let mut labels = branch_target_labels(instr);
    match instr {
        Instruction::LoopRec { fail, .. } => labels.push(fail.0),
        Instruction::LoopRecEnd { start } | Instruction::Wait { start } => labels.push(start.0),
        _ => {}
    }
    labels
}

fn process_terminates_block(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::CallOnly { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::Wait { .. }
            | Instruction::SelectVal { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
    )
}

fn process_unsupported_name(
    module: &DreamModule,
    func_ir: &FunctionIr,
    instr: &Instruction,
    bif_table: &BifTable,
    y_open: usize,
) -> Option<&'static str> {
    match instr {
        Instruction::LoopRec { dst, .. } => {
            if reg_is_y(*dst) {
                Some("process-LoopRec-YReg")
            } else {
                None
            }
        }
        Instruction::LoopRecEnd { .. }
        | Instruction::RemoveMessage
        | Instruction::Send
        | Instruction::Wait { .. } => None,
        // W3: the shared lowering builds a Y-register dst via a scratch X slot +
        // shim_move_x_y, valid in process mode too (the process X bank covers the
        // scratch slots), so a Y-dst put_tuple no longer forces the interpreter.
        Instruction::PutTuple { .. } => None,
        Instruction::CallOnly { label, arity } => {
            if label.0 == func_ir.entry.0 && *arity == func_ir.arity && y_open == 0 {
                None
            } else {
                Some("process-CallOnly")
            }
        }
        Instruction::WaitTimeout { .. } => Some("process-WaitTimeout"),
        Instruction::Timeout => Some("process-Timeout"),
        other => unsupported_name(module, other, bif_table),
    }
}

fn process_region_admit(
    module: &DreamModule,
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Result<Vec<usize>, &'static str> {
    let n = instrs.len();
    let mut depth = vec![0usize; n];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open: usize = 0;
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n: ln } = instr {
            match label_depth.get(ln) {
                Some(&d) => {
                    if reachable && y_open != d {
                        return Err("process-y-depth-join");
                    }
                    y_open = d;
                }
                None => {
                    label_depth.insert(*ln, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;

        if let Some(name) = process_unsupported_name(module, func_ir, instr, bif_table, y_open) {
            return Err(name);
        }

        match instr {
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            _ => {}
        }

        for tgt in process_branch_target_labels(instr) {
            if tgt == 0 {
                continue;
            }
            match label_depth.get(&tgt) {
                Some(&d) => {
                    if d != y_open {
                        return Err("process-y-depth-branch");
                    }
                }
                None => {
                    label_depth.insert(tgt, y_open);
                }
            }
        }

        reachable = !process_terminates_block(instr);
    }

    Ok(depth)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// One imported helper-call signature shared by every call in an emitted body.
struct HelperCallAbi {
    signature: SigRef,
    #[cfg(feature = "test-observability")]
    current_native: Option<Rc<RefCell<CurrentNativeLoweringObservation>>>,
}

#[cfg(feature = "test-observability")]
impl HelperCallAbi {
    fn current_source(builder: &FunctionBuilder<'_>) -> Option<NativeSourceId> {
        NativeSourceId::from_cranelift_bits(builder.srcloc().bits())
    }

    fn record_publication(
        &self,
        builder: &FunctionBuilder<'_>,
        kind: JitNativePublicationKind,
        x_words: Option<u32>,
        y_words: Option<u32>,
        frame_fields: Vec<JitNativeFrameField>,
    ) {
        let Some(observation) = self.current_native.as_ref() else {
            return;
        };
        observation
            .borrow_mut()
            .record_publication(PendingNativePublicationSite {
                source: Self::current_source(builder),
                kind,
                x_words,
                y_words,
                frame_fields,
            });
    }
}

/// Call a stable runtime-helper ordinal and return its i64 result.
macro_rules! call_helper {
    ($builder:expr, $abi:expr, $id:expr, $a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr) => {{ emit_helper_call($builder, $abi, $id, [$a0, $a1, $a2, $a3, $a4]) }};
}
use call_helper;

fn emit_helper_call(
    builder: &mut FunctionBuilder<'_>,
    abi: &HelperCallAbi,
    helper: NativeHelper,
    args: [Value; 5],
) -> Value {
    #[cfg(feature = "test-observability")]
    if let Some(observation) = abi.current_native.as_ref() {
        let source = HelperCallAbi::current_source(builder);
        observation.borrow_mut().record_helper(source, helper);
        let packed_low =
            |value| clif_iconst(builder.func, value).map(|packed| (packed & 0xffff_ffff) as u32);
        let publication = match helper {
            NativeHelper::SpillFrame => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: Some(0),
                y_words: clif_iconst(builder.func, args[3])
                    .and_then(|words| u32::try_from(words).ok()),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::TypedCurrentSpill => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: Some(1),
                y_words: packed_low(args[4]),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::RawTailUnwind => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: packed_low(args[4]),
                y_words: Some(0),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::ProcessExitContinue | NativeHelper::ProcessExitWait => {
                Some(PendingNativePublicationSite {
                    source,
                    kind: JitNativePublicationKind::ProcessExit,
                    x_words: Some(0),
                    y_words: packed_low(args[2]),
                    frame_fields: vec![
                        JitNativeFrameField::ProcessResumeIp,
                        JitNativeFrameField::ProcessStepTag,
                        JitNativeFrameField::YLen,
                        JitNativeFrameField::StackWords,
                        JitNativeFrameField::UnwindBuffer,
                    ],
                })
            }
            _ => None,
        };
        if let Some(publication) = publication {
            observation.borrow_mut().record_publication(publication);
        }
    }
    let runtime = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        args[1],
        CODE_CTX_RUNTIME_OFFSET,
    );
    let entries = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        runtime,
        RUNTIME_CTX_HELPERS_OFFSET,
    );
    let ordinal = usize::try_from(helper.ordinal().get()).expect("helper ordinal fits usize");
    let byte_offset = ordinal
        .checked_mul(std::mem::size_of::<crate::legacy_layout::LegacyHelperBindingLayout>())
        .and_then(|offset| offset.checked_add(crate::legacy_layout::LegacyHelperBindingLayout::ADDRESS_OFFSET))
        .and_then(|offset| i32::try_from(offset).ok())
        .expect("runtime-helper address offset fits i32");
    let address = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        entries,
        byte_offset,
    );
    let call = builder.ins().call_indirect(abi.signature, address, &args);
    builder.inst_results(call)[0]
}

#[cfg(feature = "test-observability")]
fn clif_iconst(function: &Function, value: Value) -> Option<u64> {
    match function.dfg.value_def(value) {
        cranelift_codegen::ir::ValueDef::Result(inst, _) => match function.dfg.insts[inst] {
            cranelift_codegen::ir::InstructionData::UnaryImm {
                opcode: cranelift_codegen::ir::Opcode::Iconst,
                imm,
            } => Some(imm.bits() as u64),
            _ => None,
        },
        cranelift_codegen::ir::ValueDef::Union(left, right) => {
            let left = clif_iconst(function, left)?;
            (clif_iconst(function, right)? == left).then_some(left)
        }
        cranelift_codegen::ir::ValueDef::Param(_, _) => None,
    }
}

/// Emit the cross-module `CallExt` hot-swap epoch guard (P1), leaving the builder
/// positioned on a fresh, sealed "epoch unchanged" block.
///
/// Emits an inline SeqCst `atomic_load` of the owning VM's
/// [`dreamvm_interp::CodeLoadEpoch`] (resolved through the current immutable
/// runtime/code binding), compares to the
/// compile-time snapshot `epoch0`, and branches to `deopt_block` when they differ
/// -- so a hot code reload since compile time re-runs the region in the
/// interpreter (which re-resolves the callee through the live `module_table`)
/// rather than calling the baked, now-stale native entry.
///
/// This replaces a call/ret to `shim_code_load_epoch` (which itself called out to
/// `code_load_epoch` -- two non-inlinable frames per `CallExt` site) with one
/// load. Correctness is preserved on both axes the shim provided:
///
///   - MEMORY ORDER: `atomic_load` is SeqCst, stronger than the Acquire
///     `code_load_epoch` used, and it creates happens-before edges Cranelift will
///     not reorder the guard across (the doc contract of the opcode). So observing
///     the reload's Release epoch bump here still implies the newly
///     installed `module_table` code is visible -- the exact pairing the shim's
///     opaque-call Acquire load gave.
///   - OBSERVATION BOUNDARY: the load is emitted PER `CallExt` SITE and reads the
///     LIVE global each time the guard runs, so a concurrent mid-region bump is
///     observed at the next external-call boundary -- OTP late-binding semantics,
///     unchanged from the per-site shim call. Pinned by
///     `tests/callext_epoch_guard.rs`.
fn emit_ext_epoch_guard(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    epoch0: u64,
    deopt_block: Block,
) {
    let runtime_ctx = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        CODE_CTX_RUNTIME_OFFSET,
    );
    let addr = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime_ctx,
        RUNTIME_CTX_EPOCH_OFFSET,
    );
    let cur = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), addr);
    let e0 = builder.ins().iconst(I64, epoch0 as i64);
    let changed = builder.ins().icmp(IntCC::NotEqual, cur, e0);
    let guard_ok = builder.create_block();
    builder.ins().brif(changed, deopt_block, &[], guard_ok, &[]);
    builder.switch_to_block(guard_ok);
    builder.seal_block(guard_ok);
}

/// Load one persistent dispatch-slot address from the current code binding.
fn emit_ext_slot_addr(builder: &mut FunctionBuilder<'_>, ctx_ptr: Value, ordinal: usize) -> Value {
    let slots = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), ctx_ptr, CODE_CTX_SLOTS_OFFSET);
    let offset = i32::try_from(ordinal * std::mem::size_of::<usize>())
        .expect("dispatch-slot ordinal offset fits i32");
    builder
        .ins()
        .load(I64, MemFlagsData::trusted(), slots, offset)
}

/// Keep a heap-reservation unwind inside its module boundary.
///
/// [`dreamvm_interp::UnwoundFrame`] stores an instruction offset but not the
/// module that owns it. A native cross-module callee therefore cannot hand its
/// unwind record directly to the caller's interpreter. Cross-module regions
/// are admitted only when whole-region replay is safe, so reinterpret this one
/// status as a deopt; `execute_jit` restores the entry arguments and the live
/// interpreter reaches the same heap check through the ordinary module table.
fn emit_ext_unwind_deopt_guard(
    builder: &mut FunctionBuilder<'_>,
    status: cranelift_codegen::ir::Value,
) {
    let is_unwind = builder
        .ins()
        .icmp_imm(IntCC::Equal, status, i64::from(JITFRAME_UNWIND));
    let deopt = builder.create_block();
    let keep_status = builder.create_block();
    builder.ins().brif(is_unwind, deopt, &[], keep_status, &[]);
    builder.switch_to_block(deopt);
    builder.seal_block(deopt);
    let deopt_status = builder.ins().iconst(I64, JITFRAME_DEOPT as i64);
    builder.ins().return_(&[deopt_status]);
    builder.switch_to_block(keep_status);
    builder.seal_block(keep_status);
}

fn emit_move(
    builder: &mut FunctionBuilder<'_>,
    state: &mut State,
    module: &DreamModule,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src: &Operand,
    dst: Register,
) -> Result<(), JitError> {
    match (src, dst) {
        (Operand::Register(Register::X(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::X(s)), Register::Y(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Literal(value), Register::X(d)) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
        }
        (Operand::Literal(value), Register::Y(d)) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralY,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::Y(d)) => {
            // Y->Y: use X[1023] as scratch.
            let sv = builder.ins().iconst(I64, *s as i64);
            let scratch = builder.ins().iconst(I64, 1023i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                scratch,
                zero
            );
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                scratch,
                dv,
                zero
            );
        }
    }
    Ok(())
}

fn emit_move_x_y_shim(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
) {
    let sv = builder.ins().iconst(I64, src_x as i64);
    let dv = builder.ins().iconst(I64, dst_y as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::MoveXY,
        frame_ptr,
        ctx_ptr,
        sv,
        dv,
        zero
    );
}

fn emit_inline_allocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let ok = builder.create_block();

    if lattice.active {
        let fail = builder.create_block();
        builder.ins().brif(has_space, ok, &[], fail, &[]);
        builder.seal_block(fail);
        builder.switch_to_block(fail);
        store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        builder.ins().jump(deopt_block, &[]);
    } else {
        builder.ins().brif(has_space, ok, &[], deopt_block, &[]);
    }

    builder.seal_block(ok);
    builder.switch_to_block(ok);
    let next = builder.ins().iadd_imm(len, 1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, 2);
}

/// Adjust the native activation's BEAM-visible Y + saved-CP occupancy.
///
/// The compiler calls this only on validated frame transitions, so negative
/// deltas cannot underflow. General Allocate/Deallocate paths update the same
/// field in their shims; this helper keeps the inline and typed hot paths
/// equivalent without adding a call.
fn adjust_native_stack_words(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    delta: i64,
) {
    let current = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
    let next = builder.ins().iadd_imm(current, delta);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
}

fn emit_inline_deallocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
) {
    let done = builder.create_block();
    let check = builder.create_block();
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let has_live = builder.ins().icmp_imm(IntCC::UnsignedGreaterThan, len, 0);
    builder.ins().brif(has_live, check, &[], done, &[]);

    builder.seal_block(check);
    builder.switch_to_block(check);
    let new_len = builder.ins().iadd_imm(len, -1);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let slot = builder.ins().iadd(y_base, offset);
    let word = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_immediate = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, tag, HEAP_TAG_MAX as i64);
    let fast = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(is_immediate, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let nil = builder.ins().iconst(I64, NIL_WORD as i64);
    builder.ins().store(MemFlagsData::trusted(), nil, slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, -2);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::Deallocate,
        frame_ptr,
        ctx_ptr,
        one,
        zero,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

fn emit_inline_move_x_y_immediate(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
    lattice: &UnboxedLattice,
) {
    let done = builder.create_block();
    let in_bounds_block = builder.create_block();
    let y_len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let in_bounds = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, y_len, dst_y as i64);
    builder
        .ins()
        .brif(in_bounds, in_bounds_block, &[], done, &[]);

    builder.seal_block(in_bounds_block);
    builder.switch_to_block(in_bounds_block);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let slot_index = builder.ins().iadd_imm(y_len, -1 - dst_y as i64);
    let offset = builder.ins().ishl_imm(slot_index, 3);
    let y_slot = builder.ins().iadd(y_base, offset);
    let old_word = builder.ins().load(I64, MemFlagsData::trusted(), y_slot, 0);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_immediate =
        builder
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, old_tag, HEAP_TAG_MAX as i64);

    let old_ok = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(old_immediate, old_ok, &[], slow, &[]);

    builder.seal_block(old_ok);
    builder.switch_to_block(old_ok);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        let high_check = builder.create_block();
        let fast = builder.create_block();
        let low_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, raw, FIXNUM_MIN);
        builder.ins().brif(low_ok, high_check, &[], slow, &[]);

        builder.seal_block(high_check);
        builder.switch_to_block(high_check);
        let high_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, raw, FIXNUM_MAX);
        builder.ins().brif(high_ok, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        let shifted = builder.ins().ishl_imm(raw, TAG_SHIFT as i64);
        let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
        builder
            .ins()
            .store(MemFlagsData::trusted(), tagged, y_slot, 0);
        builder.ins().jump(done, &[]);
    } else {
        let x_base = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
        let src_word = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), x_base, (src_x * 8) as i32);
        let src_tag = builder.ins().band_imm(src_word, TAG_MASK as i64);
        let src_immediate =
            builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, src_tag, HEAP_TAG_MAX as i64);
        let fast = builder.create_block();
        builder.ins().brif(src_immediate, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        builder
            .ins()
            .store(MemFlagsData::trusted(), src_word, y_slot, 0);
        builder.ins().jump(done, &[]);
    }

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, raw, src_x);
    }
    emit_move_x_y_shim(builder, helper_abi, frame_ptr, ctx_ptr, zero, src_x, dst_y);
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

// ---------------------------------------------------------------------------
// Tier-2 cross-op unboxed lattice (carry raw i61 accumulators across the S3b
// self-tail-loop backedge so the body operates on raw values, not tagged Terms)
// ---------------------------------------------------------------------------

/// Tracks X-registers whose current value is available as a raw i64 SSA value
/// (known fixnum), eliding the per-op load + tag-guard + shift-extract + store
/// roundtrip. Active within a self-tail loop body between the loop-header PHI
/// and the backedge flush.
///
/// The lattice has two soundness invariants:
///   1. **X-coherence at backedge / non-lattice read**: any X register in the
///      lattice may have a STALE boxed occupant in the slab (the body wrote the
///      raw SSA value to the lattice, not the slab). Before the backedge (for
///      yield coherence) or before any shim that reads the slab, the lattice
///      must be FLUSHED: `emit_store_int` writes the boxed value so the slab is
///      coherent again, using the inline fixnum store before the shim fallback.
///   2. **PHI correctness**: the loop-header PHI has one i64 block param per
///      accumulator. The entry edge guards each accumulator is fixnum at loop
///      entry (deopt otherwise); the backedge edge supplies the raw value from
///      the lattice (or loads + guards from the slab if the accumulator was
///      written outside the lattice and is not in the map). Both edges feed the
///      same block params, so the body sees a uniform raw SSA value for each
///      accumulator on every iteration.
#[derive(Default)]
struct UnboxedLattice {
    /// X-register index -> raw i64 SSA value. Present iff the register's current
    /// value is a known fixnum available as a raw SSA value.
    vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// X-register index -> proven signed lower bound for the raw value.
    x_lower_bounds: HashMap<usize, i64>,
    /// Y-register index -> raw i64 SSA value. Used by the typed fused-recursion
    /// path for the single saved continuation payload, avoiding a hot boxed
    /// Y-stack store/load pair.
    y_vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// Y-register index -> proven signed lower bound for the raw value.
    y_lower_bounds: HashMap<usize, i64>,
    /// Whether the loop-header PHI is established. When true, the fixnum-arith
    /// fast path records its raw result in `vals` and skips the X-slab store
    /// (the box is deferred to the backedge flush or a non-lattice read). When
    /// false, the fast path stores through `emit_store_int`.
    active: bool,
    /// Whether a successful fixnum guard on an X operand may populate `vals`.
    /// Used only for recursion-mode tail cycles; broad caching regresses
    /// non-tail recursion by changing more branch-local code shape than it
    /// saves.
    cache_guarded_x_operands: bool,
}

fn set_lattice_x(lattice: &mut UnboxedLattice, x: usize, value: cranelift_codegen::ir::Value) {
    lattice.vals.insert(x, value);
    lattice.x_lower_bounds.remove(&x);
}

fn set_lattice_x_with_lower(
    lattice: &mut UnboxedLattice,
    x: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_x(lattice, x, value);
    if let Some(lower) = lower {
        lattice.x_lower_bounds.insert(x, lower);
    }
}

fn remove_lattice_x(lattice: &mut UnboxedLattice, x: usize) {
    lattice.vals.remove(&x);
    lattice.x_lower_bounds.remove(&x);
}

fn set_lattice_y(lattice: &mut UnboxedLattice, y: usize, value: cranelift_codegen::ir::Value) {
    lattice.y_vals.insert(y, value);
    lattice.y_lower_bounds.remove(&y);
}

fn set_lattice_y_with_lower(
    lattice: &mut UnboxedLattice,
    y: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_y(lattice, y, value);
    if let Some(lower) = lower {
        lattice.y_lower_bounds.insert(y, lower);
    }
}

fn remove_lattice_y(lattice: &mut UnboxedLattice, y: usize) {
    lattice.y_vals.remove(&y);
    lattice.y_lower_bounds.remove(&y);
}

fn clear_lattice_x(lattice: &mut UnboxedLattice) {
    lattice.vals.clear();
    lattice.x_lower_bounds.clear();
}

fn clear_lattice_y(lattice: &mut UnboxedLattice) {
    lattice.y_vals.clear();
    lattice.y_lower_bounds.clear();
}

fn clear_lattice_values(lattice: &mut UnboxedLattice) {
    clear_lattice_x(lattice);
    clear_lattice_y(lattice);
}

fn tighten_x_lower_bound(lattice: &mut UnboxedLattice, x: usize, lower: i64) {
    if !lattice.vals.contains_key(&x) {
        return;
    }
    lattice
        .x_lower_bounds
        .entry(x)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

fn tighten_y_lower_bound(lattice: &mut UnboxedLattice, y: usize, lower: i64) {
    if !lattice.y_vals.contains_key(&y) {
        return;
    }
    lattice
        .y_lower_bounds
        .entry(y)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

/// Determine whether a self-tail loop body is eligible for the unboxed lattice.
///
/// The check is a conservative path-sensitive abstract interpretation: it
/// tracks which X-registers are "known fixnum" (in the lattice), starting with
/// the accumulators `x[0..arity]`. A register enters the lattice when written
/// by a fixnum-arith op (`+`/`-`/`*` with classifiable operands, X-reg dst) or a
/// `Move` from another lattice register / fixnum literal. Any other write
/// removes that X-register from the lattice.
///
/// The load-bearing check is at the self-tail backedge: every accumulator must
/// be known fixnum on every path that reaches the backedge. Exit paths
/// (`Return`, non-self tail calls, deopt-only labels) may write non-fixnum
/// accumulator values because those values cannot feed the loop-header PHI.
fn lattice_eligible(
    module: &DreamModule,
    instrs: &[Instruction],
    self_loop: SelfLoop,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) -> bool {
    lattice_eligible_for_ext(
        module,
        instrs,
        self_loop.label,
        self_loop.arity,
        bif_table,
        ext,
    )
}

fn leaf_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    let mut saw_fast_arith = false;
    for instr in instrs {
        match instr {
            Instruction::Label { .. }
            | Instruction::FuncInfo { .. }
            | Instruction::Line { .. }
            | Instruction::TestHeap { .. }
            | Instruction::Return => {}
            Instruction::Move { src, dst } if leaf_lattice_move_eligible(src, *dst) => {}
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. }
                if fixnum_arith_write(*bif, a, b, *dst, bif_table) =>
            {
                saw_fast_arith = true;
            }
            _ => return false,
        }
    }
    saw_fast_arith
}

fn leaf_lattice_move_eligible(src: &Operand, dst: Register) -> bool {
    matches!(dst, Register::X(_))
        && match src {
            Operand::Register(Register::X(_)) => true,
            Operand::Literal(t) => t.as_small().is_some(),
            _ => false,
        }
}

fn segment_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    instrs.iter().any(|instr| match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            fixnum_arith_write(*bif, a, b, *dst, bif_table)
        }
        _ => false,
    })
}

fn fixnum_arith_write(
    bif: dreamvm_term::BifRef,
    a: &Operand,
    b: &Operand,
    dst: Register,
    bif_table: &BifTable,
) -> bool {
    matches!(dst, Register::X(_))
        && bif_table
            .int_fast_op(bif)
            .map(|op| matches!(op, IntFastOp::Add | IntFastOp::Sub | IntFastOp::Mul))
            .unwrap_or(false)
        && classify_fixnum_operand(a).is_some()
        && classify_fixnum_operand(b).is_some()
}

#[cfg(test)]
fn lattice_eligible_for(
    module: &DreamModule,
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
) -> bool {
    lattice_eligible_for_ext(
        module,
        instrs,
        loop_label,
        loop_arity,
        bif_table,
        &ExtCallCtx::default(),
    )
}

#[derive(Clone, Default)]
struct LatticeFacts {
    x: HashSet<usize>,
    y: HashSet<usize>,
}

fn lattice_eligible_for_ext(
    module: &DreamModule,
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) -> bool {
    let arity = loop_arity as usize;
    let mut labels = HashMap::new();
    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            labels.insert(*n, idx);
        }
    }

    let mut work = VecDeque::new();
    work.push_back((
        0usize,
        LatticeFacts {
            x: (0..arity).collect::<HashSet<usize>>(),
            y: HashSet::new(),
        },
    ));
    let mut seen: HashSet<(usize, Vec<usize>, Vec<usize>)> = HashSet::new();
    let mut reached_backedge = false;

    while let Some((idx, mut facts)) = work.pop_front() {
        if idx >= instrs.len() {
            continue;
        }
        let mut key_x: Vec<usize> = facts.x.iter().copied().collect();
        let mut key_y: Vec<usize> = facts.y.iter().copied().collect();
        key_x.sort_unstable();
        key_y.sort_unstable();
        if !seen.insert((idx, key_x, key_y)) {
            continue;
        }

        let instr = &instrs[idx];
        let before = facts.clone();
        lattice_transfer(module, instr, &mut facts, bif_table, ext);
        let branch_facts = lattice_branch_known(instr, &before, &facts);

        if matches!(instr, Instruction::CallOnly { label, arity: a }
            if label.0 == loop_label && *a == loop_arity)
        {
            reached_backedge = true;
            if !(0..arity).all(|i| facts.x.contains(&i)) {
                return false;
            }
            continue;
        }

        match instr {
            Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::ApplyLast { .. } => {}
            Instruction::Jump { label } => {
                push_lattice_label(&labels, &mut work, label.0, &facts);
            }
            Instruction::SelectVal { .. } | Instruction::SelectTupleArity { .. } => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
            }
            _ => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
                work.push_back((idx + 1, facts));
            }
        }
    }

    reached_backedge
}

fn push_lattice_label(
    labels: &HashMap<u32, usize>,
    work: &mut VecDeque<(usize, LatticeFacts)>,
    label: u32,
    facts: &LatticeFacts,
) {
    if label == 0 {
        return;
    }
    if let Some(&target) = labels.get(&label) {
        work.push_back((target, facts.clone()));
    }
}

fn lattice_branch_known<'a>(
    instr: &Instruction,
    before: &'a LatticeFacts,
    after: &'a LatticeFacts,
) -> &'a LatticeFacts {
    match instr {
        Instruction::GcBif2 { .. }
        | Instruction::Bif2 { .. }
        | Instruction::GcBif1 { .. }
        | Instruction::Bif1 { .. }
        | Instruction::GcBif3 { .. }
        | Instruction::Bif3 { .. }
        | Instruction::GetMapElements { .. }
        | Instruction::GetRecordElements { .. }
        | Instruction::GetRecordField { .. } => before,
        _ => after,
    }
}

fn lattice_transfer(
    module: &DreamModule,
    instr: &Instruction,
    facts: &mut LatticeFacts,
    bif_table: &BifTable,
    ext: &ExtCallCtx,
) {
    let invalidate_x = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::X(i) = reg {
            facts.x.remove(&(i as usize));
        }
    };
    let invalidate_y = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::Y(i) = reg {
            facts.y.remove(&(i as usize));
        }
    };

    match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            if let Register::X(i) = dst {
                let i = *i as usize;
                let fast = fixnum_arith_write(*bif, a, b, *dst, bif_table);
                if fast {
                    facts.x.insert(i);
                } else {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::X(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Literal(t) if t.as_small().is_some() => {
                    facts.x.insert(i);
                }
                _ => {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::Y(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Literal(t) if t.as_small().is_some() => {
                    facts.y.insert(i);
                }
                _ => {
                    facts.y.remove(&i);
                }
            }
        }
        Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. } => {
            facts.y.clear();
        }
        instr if is_static_append_call_ext(module, instr) => {
            facts.x.remove(&0);
        }
        Instruction::CallExt { .. } if raw_ext_fixnum_for_instr(module, ext, instr).is_some() => {
            let raw = raw_ext_fixnum_for_instr(module, ext, instr).expect("checked above");
            facts.x.insert(raw.dst_x);
        }
        Instruction::GcBif1 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetHd { dst, .. }
        | Instruction::GetTl { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::PutMapAssoc { dst, .. }
        | Instruction::PutMapExact { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::LoopRec { dst, .. }
        | Instruction::RecvMarkerReserve { dst } => {
            invalidate_x(*dst, facts);
            invalidate_y(*dst, facts);
        }
        Instruction::GetList { hd, tl, .. } => {
            invalidate_x(*hd, facts);
            invalidate_y(*hd, facts);
            invalidate_x(*tl, facts);
            invalidate_y(*tl, facts);
        }
        Instruction::GetMapElements { pairs, .. } => {
            for (_, dst) in pairs {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::GetRecordElements { elements, .. } => {
            for (_, dst) in elements {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::Swap {
            a: Register::X(a),
            b: Register::X(b),
        } => {
            let a = *a as usize;
            let b = *b as usize;
            let a_known = facts.x.contains(&a);
            let b_known = facts.x.contains(&b);
            match (a_known, b_known) {
                (true, true) => {}
                (true, false) => {
                    facts.x.remove(&a);
                    facts.x.insert(b);
                }
                (false, true) => {
                    facts.x.insert(a);
                    facts.x.remove(&b);
                }
                (false, false) => {}
            }
        }
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::NifStartBifIntercept { .. } => {
            // Native non-tail calls run over the caller's shared X bank. Until
            // eligibility has a callee-clobber summary, a call invalidates every
            // known X fact. The loop may regain eligibility by rewriting each
            // accumulator before the backedge.
            facts.x.clear();
            facts.y.clear();
        }
        Instruction::Send => {
            facts.x.remove(&0);
        }
        _ => {}
    }
}

/// Box every lattice value back into the X slab, then clear the lattice. Called
/// before the backedge (yield coherence: on a budget-yield the loop state must
/// be live in X), and before any shim that reads the slab directly (a
/// non-lattice op reading a register whose boxed occupant is stale).
#[allow(clippy::too_many_arguments)]
fn flush_lattice(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &mut UnboxedLattice,
) {
    store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
    clear_lattice_values(lattice);
}

#[allow(clippy::too_many_arguments)]
fn store_lattice_values(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
) {
    let mut values: Vec<_> = lattice
        .vals
        .iter()
        .map(|(&index, &value)| (index, value))
        .collect();
    values.sort_unstable_by_key(|(index, _)| *index);
    for (i, v) in values {
        #[cfg(feature = "test-observability")]
        helper_abi.record_publication(
            builder,
            JitNativePublicationKind::LatticeXHomeSynchronization,
            Some(1),
            Some(0),
            Vec::new(),
        );
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, i);
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_lattice_x(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
    x: usize,
) {
    let Some(&v) = lattice.vals.get(&x) else {
        return;
    };
    #[cfg(feature = "test-observability")]
    helper_abi.record_publication(
        builder,
        JitNativePublicationKind::LatticeXHomeSynchronization,
        Some(1),
        Some(0),
        Vec::new(),
    );
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, x);
}

fn emit_guarded_x_fixnum_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    x: usize,
) -> cranelift_codegen::ir::Value {
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, (x * 8) as i32);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
    let ok = builder.create_block();
    builder.ins().brif(is_fix, ok, &[], deopt_block, &[]);
    builder.seal_block(ok);
    builder.switch_to_block(ok);
    builder.ins().sshr_imm(word, TAG_SHIFT as i64)
}

fn record_lattice_operand(
    lattice: &mut UnboxedLattice,
    operand: &FixnumOperand,
    value: cranelift_codegen::ir::Value,
) {
    if !lattice.active || !lattice.cache_guarded_x_operands {
        return;
    }
    if let FixnumOperand::XReg(i) = operand {
        lattice.vals.entry(*i).or_insert(value);
    }
}

/// Store a raw integer result into an X slot.
///
/// The hot case is an in-range fixnum overwriting an existing fixnum. Both are
/// immediates, so codegen can write the tagged word directly without calling a
/// Rust shim or running a destructor. If the result needs bignum promotion or
/// the old slot owns heap data, branch to `shim_store_int`, which performs the
/// existing drop-safe store.
#[allow(clippy::too_many_arguments)]
fn emit_store_int(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    value: cranelift_codegen::ir::Value,
    dst_x: usize,
) {
    let low_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, FIXNUM_MIN);
    let high_check = builder.create_block();
    let slow = builder.create_block();
    let old_check = builder.create_block();
    let fast = builder.create_block();
    let done = builder.create_block();

    builder.ins().brif(low_ok, high_check, &[], slow, &[]);

    builder.seal_block(high_check);
    builder.switch_to_block(high_check);
    let high_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThanOrEqual, value, FIXNUM_MAX);
    builder.ins().brif(high_ok, old_check, &[], slow, &[]);

    builder.seal_block(old_check);
    builder.switch_to_block(old_check);
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let slot_offset = (dst_x * 8) as i32;
    let old_word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, slot_offset);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_is_fixnum = builder
        .ins()
        .icmp_imm(IntCC::Equal, old_tag, SMALL_TAG as i64);
    builder.ins().brif(old_is_fixnum, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let shifted = builder.ins().ishl_imm(value, TAG_SHIFT as i64);
    let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
    builder
        .ins()
        .store(MemFlagsData::trusted(), tagged, x_base, slot_offset);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreInt,
        frame_ptr,
        ctx_ptr,
        value,
        dst_v,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

// ---------------------------------------------------------------------------
// Tier-2 fixnum arithmetic fast path (increment 1: Add/Sub)
// ---------------------------------------------------------------------------

/// A `GcBif2`/`Bif2` operand as classified for the fixnum arithmetic fast path.
enum FixnumOperand {
    /// An X-register: its tagged word is loaded and fixnum-guarded at runtime.
    XReg(usize),
    /// A Y-register: its tagged word is loaded inline from the Y stack
    /// (`y_regs[y_len-1-i]`, bounds-checked) and fixnum-guarded at runtime.
    /// This is the hot shape of every BODY-recursive accumulation (`fib`'s
    /// `+` reads one operand from the frame it saved across the first
    /// recursive call), so it must not fall off to `shim_bif2`.
    YReg(usize),
    /// A compile-time fixnum literal: its extracted i61 value (no runtime guard).
    LitValue(i64),
}

#[derive(Clone, Copy)]
struct DiagnosticMachineSources {
    guard: SourceLoc,
    deopt: SourceLoc,
    beam: SourceLoc,
}

/// Classify a `GcBif2`/`Bif2` operand for the fixnum fast path, or `None` to
/// fall back to the generic shim.
///
/// A non-integer literal (a float, atom, ...) returns `None`:
/// `+`/`-` on it is not integer arithmetic, so the generic BIF must run. A
/// fixnum literal is resolved to its value at compile time via [`Term::as_int`],
/// which is `Some` exactly for the i61 fixnum representation (a bignum in i64
/// range cannot exist under the demote invariant).
fn classify_fixnum_operand(op: &Operand) -> Option<FixnumOperand> {
    match op {
        Operand::Register(Register::X(i)) => Some(FixnumOperand::XReg(*i as usize)),
        Operand::Register(Register::Y(i)) => Some(FixnumOperand::YReg(*i as usize)),
        Operand::Literal(t) => t.as_small().map(FixnumOperand::LitValue),
    }
}

/// Emit the extracted i61 value for one fixnum operand, plus its runtime guard.
///
/// For an X-register, loads the tagged word inline from the slab (base at
/// `X_REGS_OFFSET`, 8-byte stride), returns the fixnum-tag predicate
/// (`word & TAG_MASK == SMALL_TAG`) for the caller to branch on, and the
/// arithmetic value (`word >> TAG_SHIFT`, signed). For a literal the value is a
/// compile-time constant and there is no guard.
///
/// For a Y-register the slot is top-relative (`y_regs[y_len - 1 - i]`, the
/// shared shim/interp convention), so the emitted code loads `y_len`,
/// BOUNDS-CHECKS `i < y_len` (branching to `deopt_block` on violation -- an
/// out-of-live-frame Y read never occurs in loader-accepted BEAM, but an
/// unchecked underflowing index would be an out-of-slab load, so the branch is
/// the cheap sound fence), computes the slot address, and loads the tagged
/// word -- then the same fixnum guard as X. This terminates the current block
/// (the bounds brif); the builder is left positioned on the in-bounds
/// continuation.
fn fixnum_operand_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fo: &FixnumOperand,
    lattice: &UnboxedLattice,
    diagnostics: Option<DiagnosticMachineSources>,
) -> (
    cranelift_codegen::ir::Value,
    Option<cranelift_codegen::ir::Value>,
) {
    match fo {
        FixnumOperand::LitValue(n) => {
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.beam);
            }
            (builder.ins().iconst(I64, *n), None)
        }
        FixnumOperand::XReg(i) => {
            // Lattice hit: the register's raw i64 SSA value is already known
            // (it was guarded at the loop-header PHI entry, or it is the result
            // of a prior fixnum-arith op in this iteration). No load, no guard,
            // no extract: the value is used directly.
            if lattice.active
                && let Some(&v) = lattice.vals.get(i)
            {
                return (v, None);
            }
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let x_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
            let word = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), x_base, (*i * 8) as i32);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
        FixnumOperand::YReg(i) => {
            if lattice.active
                && let Some(&v) = lattice.y_vals.get(i)
            {
                return (v, None);
            }
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let y_len = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
            // Bounds fence: i < y_len, else deopt (the load below would
            // otherwise underflow the top-relative index and read outside the
            // live slab).
            let in_bounds = builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, y_len, *i as i64);
            let ok = builder.create_block();
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder.ins().brif(in_bounds, ok, &[], deopt_block, &[]);
            builder.seal_block(ok);
            builder.switch_to_block(ok);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let y_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
            // slot = y_len - 1 - i; addr = y_base + slot * 8.
            let slot = builder.ins().iadd_imm(y_len, -1 - (*i as i64));
            let off = builder.ins().ishl_imm(slot, 3);
            let addr = builder.ins().iadd(y_base, off);
            let word = builder.ins().load(I64, MemFlagsData::trusted(), addr, 0);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
    }
}

fn operand_lower_bound(lattice: &UnboxedLattice, operand: &FixnumOperand) -> Option<i64> {
    match operand {
        FixnumOperand::LitValue(n) => Some(*n),
        FixnumOperand::XReg(i) => lattice.x_lower_bounds.get(i).copied(),
        FixnumOperand::YReg(i) => lattice.y_lower_bounds.get(i).copied(),
    }
}

fn sub_literal_cannot_overflow(
    lattice: &UnboxedLattice,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> bool {
    let FixnumOperand::LitValue(rhs) = b else {
        return false;
    };
    if *rhs == 0 {
        return true;
    }
    *rhs > 0 && operand_lower_bound(lattice, a).is_some_and(|lower| lower >= *rhs)
}

fn arith_result_lower_bound(
    lattice: &UnboxedLattice,
    op: IntFastOp,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> Option<i64> {
    match op {
        IntFastOp::Sub => {
            let FixnumOperand::LitValue(rhs) = b else {
                return None;
            };
            let lhs = operand_lower_bound(lattice, a)?;
            lhs.checked_sub(*rhs)
        }
        _ => None,
    }
}

fn record_cmp_success_lower_bound(
    lattice: &mut UnboxedLattice,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
) {
    if !lattice.active {
        return;
    }
    match (cc, a, b) {
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::XReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::YReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        _ => {}
    }
}

/// Emit the fixnum `Add`/`Sub`/`Mul` fast path in place of a `shim_bif2` dispatch.
///
/// Both operands' i61 values are extracted (X-registers loaded + guarded,
/// literals folded, or -- when the unboxed lattice is active -- taken directly
/// from the lattice with no load/guard); each X-register guard chains to
/// `deopt_block` on a miss -- a non-fixnum operand is a *specialization* miss
/// (e.g. float arithmetic), NOT a BEAM guard failure, so it must re-run the
/// whole region in the interpreter rather than branch to the BIF fail label.
/// `Add`/`Sub` are exact in `i64` for two freshly-guarded i61 operands, so no
/// overflow check is needed when the lattice is INACTIVE; but the lattice
/// carries raw i64 accumulators across the S3b backedge, so when the lattice is
/// ACTIVE an operand may have grown beyond i61 and `Add`/`Sub` must detect
/// signed i64 overflow and deopt (the interpreter then builds the bignum). `Mul`
/// can overflow `i64` even for two i61 values, so it always deopts on overflow.
/// When the lattice is INACTIVE, `emit_store_int` writes an in-range fixnum
/// directly over an old fixnum slot and falls back to `shim_store_int` for
/// bignum promotion or heap-slot replacement, matching `IntFastOp::eval`. When
/// the lattice is ACTIVE, the raw result is recorded in the lattice and the box
/// is DEFERRED to the backedge flush (or a non-lattice read), so a chained
/// fixnum-arith op reads it with no load/guard/extract. On return the builder is
/// positioned on the fall-through (all-fixnum, non-overflowing) block, not
/// terminated.
fn emit_fixnum_arith(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    op: IntFastOp,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
    diagnostics: Option<DiagnosticMachineSources>,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, diagnostics);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, diagnostics);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on `fast` (the all-fixnum path).
        let fast = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                fast
            };
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            // `next`'s only predecessor is this guard's branch, known now.
            builder.seal_block(next);
            builder.switch_to_block(next);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
        }
    }

    // Now on the all-fixnum path (either `fast`, or -- when both operands are
    // literals -- the original current block).
    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);
    if let Some(sources) = diagnostics {
        builder.set_srcloc(sources.beam);
    }
    let r = match op {
        // For two freshly-guarded i61 operands the sum/difference cannot
        // overflow i64, so NO overflow check is needed when the lattice is
        // INACTIVE. When the lattice is ACTIVE it carries raw i64 accumulators
        // across the S3b backedge, so an operand may have grown beyond i61 over
        // iterations; detect signed i64 overflow and deopt so the interpreter
        // builds the bignum (mirrors the Mul overflow-deopt below).
        IntFastOp::Add => {
            if lattice.active {
                // Signed i64 overflow via the hardware flag: `sadd_overflow`
                // returns (sum, of) where `of` is set on signed over/underflow,
                // lowering to `add` + `seto` on x64 -- replacing the 4-op
                // xor-sign chain (bxor/bxor/band/icmp). Deopt on overflow so the
                // interpreter builds the bignum.
                let (sum, overflow) = builder.ins().sadd_overflow(va, vb);
                let ok = builder.create_block();
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.deopt);
                }
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.beam);
                }
                sum
            } else {
                // Two freshly-guarded i61 operands: the sum is exact in i64.
                builder.ins().iadd(va, vb)
            }
        }
        IntFastOp::Sub => {
            if lattice.active && !sub_literal_cannot_overflow(lattice, a, b) {
                // Signed i64 overflow via the hardware flag: `ssub_overflow`
                // returns (diff, of) set on signed over/underflow (`sub` + `seto`
                // on x64), replacing the xor-sign chain. Deopt so the interpreter
                // builds the bignum.
                let (diff, overflow) = builder.ins().ssub_overflow(va, vb);
                let ok = builder.create_block();
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.deopt);
                }
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.beam);
                }
                diff
            } else {
                builder.ins().isub(va, vb)
            }
        }
        // The product of two i61 values CAN exceed i64. Detect that with the
        // high half (`smulhi`): the low 64 bits are a faithful product iff the
        // high 64 bits equal the sign-extension of the low bits. On overflow,
        // DEOPT -- the interpreter's `IntFastOp::eval` `Mul` takes its `None`
        // (checked_mul overflow) branch and builds the full bignum. On no
        // overflow the i64 product goes to `store_int`, which boxes it as a
        // fixnum or (for an i61 < p <= i64 product) a bignum, matching eval's
        // `Some` branch (`Term::from(i64)`).
        IntFastOp::Mul => {
            let lo = builder.ins().imul(va, vb);
            let hi = builder.ins().smulhi(va, vb);
            let sign = builder.ins().sshr_imm(lo, 63);
            let overflow = builder.ins().icmp(IntCC::NotEqual, hi, sign);
            let no_overflow = builder.create_block();
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder
                .ins()
                .brif(overflow, deopt_block, &[], no_overflow, &[]);
            builder.seal_block(no_overflow);
            builder.switch_to_block(no_overflow);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.beam);
            }
            lo
        }
        // Bitwise band/bor/bxor: NO overflow check. A bitwise op on two i64
        // values never grows beyond i64 (the result's magnitude is bounded by the
        // operands'), and for two sign-extended i61 operands the result is itself
        // i61 (bits 60..63 stay uniform), so it is a valid fixnum. When the
        // lattice is active an operand may sit in (i61, i64] (a prior op that did
        // not overflow i64); `va op vb` on i64 is still the exact two's-complement
        // result and `emit_store_int`/the flush promotes it to a bignum if it
        // exceeds fixnum range -- byte-identical to `IntFastOp::eval`'s
        // `Term::from(a & b)` (which likewise never overflows i64). This is why
        // the interpreter's IntFastOp added band/bor/bxor but deliberately left
        // bsl/bsr out (a shift CAN grow without bound).
        IntFastOp::Band => builder.ins().band(va, vb),
        IntFastOp::Bor => builder.ins().bor(va, vb),
        IntFastOp::Bxor => builder.ins().bxor(va, vb),
        // The caller gates on Add/Sub/Mul/Band/Bor/Bxor; no other op reaches here.
        _ => unreachable!("emit_fixnum_arith: op must be Add/Sub/Mul/Band/Bor/Bxor"),
    };
    if lattice.active {
        // Record the raw result in the lattice; the slab write is deferred to
        // the backedge flush (yield coherence) or a non-lattice read. A chained
        // fixnum-arith op reading `X[dst]` will take the lattice value directly,
        // eliding the load + guard + extract + store roundtrip.
        let lower = arith_result_lower_bound(lattice, op, a, b);
        set_lattice_x_with_lower(lattice, dst_x, r, lower);
    } else {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, r, dst_x);
    }
}

fn fixnum_cmp_cc(op: IntFastOp) -> Option<IntCC> {
    match op {
        IntFastOp::Lt => Some(IntCC::SignedLessThan),
        IntFastOp::Gt => Some(IntCC::SignedGreaterThan),
        IntFastOp::Le => Some(IntCC::SignedLessThanOrEqual),
        IntFastOp::Ge => Some(IntCC::SignedGreaterThanOrEqual),
        IntFastOp::Eq | IntFastOp::ExactEq => Some(IntCC::Equal),
        IntFastOp::Ne | IntFastOp::ExactNe => Some(IntCC::NotEqual),
        _ => None,
    }
}

fn small_int_select_cases(cases: &[(ModuleValue, Label)]) -> Option<Vec<(i64, Label)>> {
    if cases.is_empty() || cases.len() > JIT_SMALL_INT_SELECT_MAX_CASES {
        return None;
    }
    cases
        .iter()
        .map(|(case, label)| case.as_small().map(|n| (n, *label)))
        .collect()
}

fn typed_hot_x0_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) -> cranelift_codegen::ir::Value {
    lattice
        .vals
        .get(&0)
        .copied()
        .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0))
}

fn typed_hot_y0_value(lattice: &UnboxedLattice) -> cranelift_codegen::ir::Value {
    *lattice
        .y_vals
        .get(&0)
        .expect("typed hot-state branch with live Y0 must carry a raw Y0 payload")
}

fn typed_hot_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    typed_label_y_lens: &HashMap<u32, usize>,
    lattice: &UnboxedLattice,
    typed_budget: &mut HotBudget,
    cont_len: Option<Value>,
) -> Vec<BlockArg> {
    let Some(&y_len) = typed_label_y_lens.get(&label.0) else {
        return Vec::new();
    };
    let mut args = Vec::with_capacity(3 + usize::from(y_len > 0));
    args.push(BlockArg::from(typed_hot_x0_value(
        builder,
        frame_ptr,
        deopt_block,
        lattice,
    )));
    if y_len > 0 {
        args.push(BlockArg::from(typed_hot_y0_value(lattice)));
    }
    args.push(BlockArg::from(typed_budget.value(builder)));
    args.push(BlockArg::from(typed_hot_cont_len_value(cont_len)));
    args
}

fn raw_lattice_branch_param_labels(
    instrs: &[Instruction],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
) -> BTreeSet<u32> {
    let mut supported = BTreeSet::new();
    let mut unsupported = BTreeSet::new();

    for instr in instrs {
        let is_supported = raw_lattice_supported_label_branch(instr);
        for label in branch_target_labels(instr) {
            if label == 0 || !label_blocks.contains_key(&(inst_id, label)) {
                continue;
            }
            if is_supported {
                supported.insert(label);
            } else {
                unsupported.insert(label);
            }
        }
    }

    supported
        .difference(&unsupported)
        .copied()
        .collect::<BTreeSet<u32>>()
}

fn raw_lattice_supported_label_branch(instr: &Instruction) -> bool {
    match instr {
        Instruction::IsEqExact { a, b, .. }
        | Instruction::IsGe { a, b, .. }
        | Instruction::IsLt { a, b, .. } => {
            classify_fixnum_operand(a).is_some() && classify_fixnum_operand(b).is_some()
        }
        _ => false,
    }
}

fn raw_lattice_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    raw_lattice_labels: &BTreeSet<u32>,
    arity: usize,
    lattice: &UnboxedLattice,
    raw_tail_budget: Option<&mut HotBudget>,
) -> Vec<BlockArg> {
    if !raw_lattice_labels.contains(&label.0) {
        return Vec::new();
    }
    let mut args = raw_lattice_x_branch_args(builder, frame_ptr, deopt_block, arity, lattice);
    if let Some(budget) = raw_tail_budget {
        args.push(BlockArg::from(budget.value(builder)));
    }
    args
}

fn raw_lattice_x_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    arity: usize,
    lattice: &UnboxedLattice,
) -> Vec<BlockArg> {
    let mut args = Vec::with_capacity(arity);
    for i in 0..arity {
        let value = lattice
            .vals
            .get(&i)
            .copied()
            .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, i));
        args.push(BlockArg::from(value));
    }
    args
}

/// Emit a small integer `select_val` as a direct native comparison chain.
///
/// This is limited to the small-table tier where the interpreter intentionally
/// stays linear. Large dense integer tables have a separate indexing policy in
/// `DreamModule`; a native branch chain there would trade one shim call for
/// larger generated code. A non-integer scrutinee is a specialization miss and
/// deopts to the interpreter, which preserves exact `select_val` semantics for
/// floats, atoms, and heap terms.
fn emit_small_int_select_val(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    state: &State,
    inst_id: u32,
    fail: &Label,
    cases: &[(i64, Label)],
    src: &FixnumOperand,
    lattice: &UnboxedLattice,
    typed_label_y_lens: Option<&HashMap<u32, usize>>,
    typed_budget: &mut HotBudget,
    typed_cont_len: Option<Value>,
) {
    let (value, guard) = fixnum_operand_value(builder, frame_ptr, deopt_block, src, lattice, None);
    if let Some(guard) = guard {
        let ok = builder.create_block();
        builder.ins().brif(guard, ok, &[], deopt_block, &[]);
        builder.seal_block(ok);
        builder.switch_to_block(ok);
    }

    for &(case_value, label) in cases {
        let case_v = builder.ins().iconst(I64, case_value);
        let eq = builder.ins().icmp(IntCC::Equal, value, case_v);
        let target = label_or_deopt(state, label, inst_id, deopt_block);
        let next = builder.create_block();
        let target_args = typed_label_y_lens
            .map(|lens| {
                typed_hot_label_branch_args(
                    builder,
                    frame_ptr,
                    deopt_block,
                    label,
                    lens,
                    lattice,
                    typed_budget,
                    typed_cont_len,
                )
            })
            .unwrap_or_default();
        builder.ins().brif(eq, target, &target_args, next, &[]);
        builder.seal_block(next);
        builder.switch_to_block(next);
    }

    let fail_block = label_or_deopt(state, *fail, inst_id, deopt_block);
    let fail_args = typed_label_y_lens
        .map(|lens| {
            typed_hot_label_branch_args(
                builder,
                frame_ptr,
                deopt_block,
                *fail,
                lens,
                lattice,
                typed_budget,
                typed_cont_len,
            )
        })
        .unwrap_or_default();
    builder.ins().jump(fail_block, &fail_args);
}

/// Emit the boolean-returning fixnum comparison BIF fast path.
///
/// For two fixnums, BEAM comparison BIFs reduce to a native signed integer
/// comparison. A non-fixnum operand is a specialization miss, so the region
/// deopts and the interpreter runs the full term-ordering or numeric-coercing
/// BIF. The result is a boolean atom stored into `X[dst]`, so any raw lattice
/// fact for that register is invalidated.
fn emit_fixnum_cmp_bool(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, None);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, None);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    let held = builder.ins().icmp(cc, va, vb);
    let true_block = builder.create_block();
    let false_block = builder.create_block();
    let cont = builder.create_block();
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    builder.ins().brif(held, true_block, &[], false_block, &[]);
    builder.seal_block(true_block);
    builder.seal_block(false_block);

    builder.switch_to_block(true_block);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        one,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.switch_to_block(false_block);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        zero,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.seal_block(cont);
    builder.switch_to_block(cont);
    remove_lattice_x(lattice, dst_x);
}

/// Emit the fixnum comparison-guard fast path (`IsLt`/`IsGe`/integer
/// `IsEqExact`) in place of a shim call.
///
/// Both operands' i61 values are extracted (X-registers loaded + fixnum-guarded,
/// literals folded); each guard chains to `deopt_block` on a miss. On the
/// all-fixnum path a native signed `icmp` (`cc`) decides the guard: for two
/// fixnums BEAM term order IS numeric order, so `SignedLessThan` /
/// `SignedGreaterThanOrEqual` reproduce `IsLt`/`IsGe`, and `Equal` reproduces
/// integer exact equality. The comparison branches straight to `fail_block`
/// (guard did not hold) or falls through to a fresh continuation. A non-fixnum
/// operand deopts the whole region -- a float/mixed/term comparison is valid,
/// not a BEAM failure, so the interpreter must run the real comparison. On
/// return the builder is positioned on the (sealed) continuation.
fn emit_fixnum_cmp(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fail_block: Block,
    fail_args: &[BlockArg],
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, None);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, None);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on the all-fixnum comparison block.
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);

    // All-fixnum path: the native comparison decides the guard.
    let held = builder.ins().icmp(cc, va, vb);
    let cont = builder.create_block();
    builder.ins().brif(held, cont, &[], fail_block, fail_args);
    builder.seal_block(cont);
    builder.switch_to_block(cont);
    record_cmp_success_lower_bound(lattice, cc, a, b);
}

/// Materialize two BIF arguments into X-register indices.
/// Literals are moved into X[1022] and X[1021] respectively.
/// Y-registers are never passed here: the pre-scan rejects them.
fn materialize_two(
    state: &mut State,
    module: &DreamModule,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
    b: &Operand,
) -> Result<(usize, usize), JitError> {
    let ai = match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source: spill Y[i] into scratch X[1022] via `move_y_x` (the same
        // immediate-before-use pattern as a literal spill), so the shim reads it
        // from X. Enables Y-frame arithmetic (e.g. fib's `+`/`-`).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    };
    let bi = match b {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> scratch X[1021] (distinct from `a`'s 1022 so a two-Y
        // BIF does not alias).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1021
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1021
        }
    };
    Ok((ai, bi))
}

fn materialize_one(
    state: &mut State,
    module: &DreamModule,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
) -> Result<usize, JitError> {
    Ok(match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> spill into scratch X[1022] via `move_y_x`.
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    })
}

/// Extract X-register index or use `scratch` for Y-registers.
fn x_or_scratch(reg: Register, scratch: usize) -> usize {
    match reg {
        Register::X(i) => i as usize,
        Register::Y(_) => scratch,
    }
}

#[derive(Clone, Copy)]
enum HeapNeedFailure {
    /// Recursion and process-aware regions already own an instruction-boundary
    /// unwind/exit block with the right resume IP and Y-frame shape.
    Existing(Block),
    /// A leaf region resumes at this heap check instead of replaying the
    /// function's prefix. `y_len` is this activation's frame length, not the
    /// shared JIT Y-stack length, which may also contain inlined callers.
    LeafResume { resume_ip: usize, y_len: usize },
}

#[allow(clippy::too_many_arguments)]
fn emit_leaf_unwind_frames(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    current: InlineUnwindFrame,
    callers: &[InlineUnwindFrame],
) {
    for activation in std::iter::once(current).chain(callers.iter().rev().copied()) {
        let rip = builder.ins().iconst(I64, activation.resume_ip as i64);
        let y_len = builder.ins().iconst(I64, activation.y_len as i64);
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            y_len,
            zero
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_heap_need_check(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    words: u32,
    fast_native_stack: bool,
    failure: HeapNeedFailure,
    lattice: &UnboxedLattice,
    inline_unwind: &[InlineUnwindFrame],
) {
    if words == 0 {
        return;
    }

    let cont = builder.create_block();
    let (fail, owns_fail) = match failure {
        HeapNeedFailure::Existing(block) if !lattice.active => (block, false),
        _ => (builder.create_block(), true),
    };
    let next_stack = fast_native_stack.then(|| {
        // The typed fused-recursion admission whitelist contains only raw
        // fixnum arithmetic, guards, moves, and stack operations. It deopts on
        // overflow before a boxed integer can be allocated, so the entry-time
        // heap occupancy behind `fast_stack_limit` stays exact for this path.
        let current =
            builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
        let next = builder.ins().iadd_imm(current, i64::from(words));
        let limit = builder.ins().load(
            I64,
            MemFlagsData::trusted(),
            frame_ptr,
            FAST_STACK_LIMIT_OFFSET,
        );
        let fits = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next, limit);
        let slow = builder.create_block();
        builder.ins().brif(fits, cont, &[], slow, &[]);
        builder.switch_to_block(slow);
        builder.seal_block(slow);
        next
    });

    let need = builder.ins().iconst(I64, i64::from(words));
    let shortfall = call_helper!(
        builder,
        helper_abi,
        NativeHelper::HeapNeed,
        frame_ptr,
        ctx_ptr,
        need,
        zero,
        zero
    );
    builder.ins().brif(shortfall, fail, &[], cont, &[]);

    if owns_fail {
        builder.switch_to_block(fail);
        builder.seal_block(fail);
        if lattice.active {
            store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        }
        match failure {
            HeapNeedFailure::Existing(block) => {
                builder.ins().jump(block, &[]);
            }
            HeapNeedFailure::LeafResume { resume_ip, y_len } => {
                emit_leaf_unwind_frames(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    InlineUnwindFrame { resume_ip, y_len },
                    inline_unwind,
                );
                let unwind = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
                builder.ins().return_(&[unwind]);
            }
        }
    }

    builder.switch_to_block(cont);
    builder.seal_block(cont);
    if let Some(next) = next_stack {
        builder
            .ins()
            .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
    }
}

/// Get the Cranelift Block for a label within inline instance `inst_id`, or the
/// deopt block if the label is `NO_FAIL` (0) or not defined in this instance.
fn label_or_deopt(state: &State, label: Label, inst_id: u32, deopt: Block) -> Block {
    if label.0 == 0 {
        deopt
    } else {
        *state
            .label_blocks
            .get(&(inst_id, label.0))
            .unwrap_or(&deopt)
    }
}

fn rec_source_ip(rec: &RecursionCtx, idx: usize, source_ips: Option<&[usize]>) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(rec.base_ip + idx)
}

fn rec_source_ip_after(rec: &RecursionCtx, idx: usize, source_ips: Option<&[usize]>) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| rec_source_ip(rec, idx, source_ips) + 1)
}

// ---------------------------------------------------------------------------
// Y-register operand detection (Fix 1)
// ---------------------------------------------------------------------------

/// Returns true if `op` is a Y-register.
fn is_y_reg(op: &Operand) -> bool {
    matches!(op, Operand::Register(Register::Y(_)))
}

/// Returns true if `reg` is a Y-register.
fn reg_is_y(reg: Register) -> bool {
    matches!(reg, Register::Y(_))
}

/// Returns `Some(name)` if the instruction is unsupported at Tier 1.
///
/// Unsupported at Tier 1 means one of:
/// - The opcode family is structurally outside Tier 1 scope (Call, PutList, etc.).
/// - The opcode is in the supported set but carries a Y-register in a position
///   where Tier 1 codegen cannot handle it correctly (comparison source, BIF
///   argument, or Swap operand). These produce silent wrong results without the
///   deopt guard -- see Fix 1 in the C1 fix-pass.
fn unsupported_name(
    module: &DreamModule,
    instr: &Instruction,
    bif_table: &BifTable,
) -> Option<&'static str> {
    match instr {
        // --- Trim: REJECTED (latent Y-renumbering divergence) ---
        // The interpreter's `op_trim` LOWERS `y_top` by N, renumbering old
        // Y(N..) as the new Y(0..). The JIT lowered `Trim` as a no-op (it never
        // touches `y_len`), so in any region that Trims and then accesses a
        // Y register (a `Move` to/from Y, a Y-sourced BIF operand) every
        // subsequent native Y index is off by N -- silently wrong values, a
        // BEAM-compat divergence. No shipped shim models the renumbering, so
        // the sound admission is rejection: a trimming function stays
        // interpreter-only. (`recursion_admit` already rejects Trim for the
        // same reason; this closes the LEAF/inline path.) Found during the
        // recursion-unwind Y-depth work, 2026-07-02.
        Instruction::Trim { .. } => Some("Trim-y-renumber"),

        // Supported at Tier 1 with no Y-register restrictions:
        Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::FuncInfo { .. }
        | Instruction::Return
        | Instruction::Move { .. }     // emit_move handles all Y-reg combos
        | Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. }
        | Instruction::InitYregs { .. }
        | Instruction::TestHeap { .. } => None,

        // --- GcBif2 / Bif2 / GcBif1 / Bif1: Y-register SOURCE operands are
        // supported (`materialize_two`/`materialize_one` spill a Y source into a
        // scratch X slot via `move_y_x` immediately before the shim reads it, so
        // a Y-frame arithmetic op -- e.g. fib's `+` reading a saved operand from
        // Y -- compiles). The Tier-2 fixnum fast path still classifies a Y operand
        // as non-specialisable (`classify_fixnum_operand` returns `None`), so it
        // routes through this generic materialise path. Only the pdict BIFs stay
        // rejected: they are served by the interpreter's pdict intercept (the
        // shim would reach the misroute stub). ---
        Instruction::GcBif2 { bif, .. } | Instruction::Bif2 { bif, .. } => {
            if bif_table.is_pdict_bif(*bif) {
                Some("Bif2-pdict")
            } else if bif_table.bif_may_trap(*bif) {
                // #208: a trapping BIF must stay interpreter-only -- a JIT shim
                // cannot suspend/resume the process across the C ABI. Keeps the
                // region on the interpreter, whose trap machinery handles it.
                Some("Bif2-trap")
            } else {
                None
            }
        }
        Instruction::GcBif1 { bif, .. } | Instruction::Bif1 { bif, .. } => {
            if bif_table.is_pdict_bif(*bif) {
                Some("Bif1-pdict")
            } else if bif_table.bif_may_trap(*bif) {
                Some("Bif1-trap")
            } else {
                None
            }
        }

        // --- IsEqExact: deopt if either operand is a Y-register ---
        Instruction::IsEqExact { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsEqExact-YRegA")
            } else if is_y_reg(b) {
                Some("IsEqExact-YRegB")
            } else {
                None
            }
        }

        // --- IsGe: deopt if either operand is a Y-register ---
        Instruction::IsGe { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsGe-YRegA")
            } else if is_y_reg(b) {
                Some("IsGe-YRegB")
            } else {
                None
            }
        }

        // --- IsLt: deopt if either operand is a Y-register ---
        Instruction::IsLt { a, b, .. } => {
            if is_y_reg(a) {
                Some("IsLt-YRegA")
            } else if is_y_reg(b) {
                Some("IsLt-YRegB")
            } else {
                None
            }
        }

        // --- IsInteger: deopt if src is a Y-register ---
        Instruction::IsInteger { src, .. } => {
            if is_y_reg(src) { Some("IsInteger-YReg") } else { None }
        }

        // --- IsAtom: deopt if src is a Y-register ---
        Instruction::IsAtom { src, .. } => {
            if is_y_reg(src) { Some("IsAtom-YReg") } else { None }
        }

        // --- Single-operand type-test cohort: supported at Tier 1 with an
        // X-register or literal source; deopt if src is a Y-register (same
        // restriction as IsInteger/IsAtom -- the shim receives an X-register
        // index or a material-backed literal encoding, never a Y slot). ---
        Instruction::IsPid { src, .. } => {
            if is_y_reg(src) { Some("IsPid-YReg") } else { None }
        }
        Instruction::IsList { src, .. } => {
            if is_y_reg(src) { Some("IsList-YReg") } else { None }
        }
        Instruction::IsNil { src, .. } => {
            if is_y_reg(src) { Some("IsNil-YReg") } else { None }
        }
        Instruction::IsNonemptyList { src, .. } => {
            if is_y_reg(src) {
                Some("IsNonemptyList-YReg")
            } else {
                None
            }
        }
        // W3b: is_tuple admits a Y-register src (a Y-saved tuple guard-tested
        // after a call -- the `keywalk` shape). `shim_is_tuple` decodes a Y
        // slot via `decode_operand`; the lowering encodes with
        // `encode_process_operand`. This is the type-test analog of the W3a
        // get_tuple_element Y-src admission, and pairs with test_arity below.
        Instruction::IsTuple { .. } => None,
        Instruction::IsMap { src, .. } => {
            if is_y_reg(src) { Some("IsMap-YReg") } else { None }
        }
        Instruction::IsFloat { src, .. } => {
            if is_y_reg(src) { Some("IsFloat-YReg") } else { None }
        }
        Instruction::IsNumber { src, .. } => {
            if is_y_reg(src) { Some("IsNumber-YReg") } else { None }
        }
        Instruction::IsBinary { src, .. } => {
            if is_y_reg(src) { Some("IsBinary-YReg") } else { None }
        }
        Instruction::IsReference { src, .. } => {
            if is_y_reg(src) {
                Some("IsReference-YReg")
            } else {
                None
            }
        }
        Instruction::IsPort { src, .. } => {
            if is_y_reg(src) { Some("IsPort-YReg") } else { None }
        }
        Instruction::IsFunction { src, .. } => {
            if is_y_reg(src) {
                Some("IsFunction-YReg")
            } else {
                None
            }
        }
        Instruction::IsBoolean { src, .. } => {
            if is_y_reg(src) { Some("IsBoolean-YReg") } else { None }
        }
        Instruction::IsBitstring { src, .. } => {
            if is_y_reg(src) {
                Some("IsBitstring-YReg")
            } else {
                None
            }
        }
        // is_function2 carries TWO operands; deopt if either is a Y-register
        // (the shim decodes both via the X-reg/literal operand encoding).
        Instruction::IsFunction2 { src, arity, .. } => {
            if is_y_reg(src) || is_y_reg(arity) {
                Some("IsFunction2-YReg")
            } else {
                None
            }
        }
        // test_arity: the arity is a literal `u32` field, so only `src` can be a
        // Y-register. W3b admits the Y-register src (the `keywalk` shape's
        // post-call `test_arity {y}`, paired with is_tuple above), the same
        // shim-decode-via-`decode_operand` mechanic as the type-test cohort.
        Instruction::TestArity { .. } => None,
        // Read-only data access (S1a): supported with X-register src + dst; deopt
        // if any operand is a Y-register (the shims read/write X-registers via the
        // operand encoding, never a Y slot).
        // W3: get_tuple_element admits a Y-register src AND a Y-register dst (the
        // shim-spill mechanic in the lowering handles both), doubling the
        // recursion-mode corpus (dict/ordsets/beam_ssa tuple-destructuring
        // recursions). A literal src is fine too (`decode_operand` reads it).
        Instruction::GetTupleElement { .. } => None,
        Instruction::GetHd { src, dst } | Instruction::GetTl { src, dst } => {
            if is_y_reg(src) || reg_is_y(*dst) {
                Some("GetHdTl-YReg")
            } else {
                None
            }
        }
        // get_list: a Y-register DESTINATION (hd/tl) is supported -- the shim
        // routes each write to X or Y by a packed per-field flag (the saved-head
        // cons pattern, e.g. sieve's `get_list {x,0},{y,0},{x,0}`). A Y-register
        // SOURCE stays rejected: `encode_cmp_operand` cannot address a Y source.
        Instruction::GetList { src, .. } => {
            if is_y_reg(src) { Some("GetList-YRegSrc") } else { None }
        }
        // put_list allocates (S1b); a Y-register SOURCE (head/tail) is supported
        // via `encode_process_operand` + the shim's `decode_operand` (the
        // saved-head cons pattern, e.g. sieve's `put_list {y,0},{x,0},{x,0}`). A
        // Y-register DEST stays rejected (the shim writes X dst by raw index).
        Instruction::PutList { dst, .. } => {
            if reg_is_y(*dst) { Some("PutList-YRegDst") } else { None }
        }
        // put_tuple allocates (S1b); W3 admits a Y-register dst AND Y-register
        // elements (the shim-spill mechanic in the lowering handles both -- the
        // tuple analog of put_list's saved-source widening).
        Instruction::PutTuple { .. } => None,
        // put_map_assoc / put_map_exact: deopt if src, dst, or any key/value is a
        // Y-register (the shim reads/writes X-registers via the operand encoding).
        Instruction::PutMapAssoc { src, dst, pairs, .. }
        | Instruction::PutMapExact { src, dst, pairs, .. } => {
            if is_y_reg(src) || reg_is_y(*dst) || pairs.iter().any(|(k, v)| is_y_reg(k) || is_y_reg(v))
            {
                Some("PutMap-YReg")
            } else {
                None
            }
        }
        // Native-record READ / type-test opcodes (OTP 29 typed records):
        // SUPPORTED. Each lowers to a shim that reads the record instance via the
        // interpreter's own `dreamvm-term` accessors, so JIT == interp (the
        // read-only oracle). Deopt only when a runtime term / dst operand is a
        // Y-register (the shims read/write X-registers or material-backed literals, never a
        // Y slot); the atom-literal operands (module/name/scope/field/id) are
        // compile-time literals and encode as typed material references, but a Y there is
        // deopted defensively.
        Instruction::IsAnyNativeRecord { src, .. } => {
            if is_y_reg(src) {
                Some("IsAnyNativeRecord-YReg")
            } else {
                None
            }
        }
        Instruction::IsNativeRecord {
            rec, module, name, ..
        } => {
            if is_y_reg(rec) || is_y_reg(module) || is_y_reg(name) {
                Some("IsNativeRecord-YReg")
            } else {
                None
            }
        }
        Instruction::GetRecordElements { rec, elements, .. } => {
            if is_y_reg(rec) || elements.iter().any(|(f, d)| is_y_reg(f) || reg_is_y(*d)) {
                Some("GetRecordElements-YReg")
            } else {
                None
            }
        }
        Instruction::IsRecordAccessible { rec, scope, .. } => {
            if is_y_reg(rec) || is_y_reg(scope) {
                Some("IsRecordAccessible-YReg")
            } else {
                None
            }
        }
        Instruction::GetRecordField {
            rec, id, field, dst, ..
        } => {
            if is_y_reg(rec) || is_y_reg(id) || is_y_reg(field) || reg_is_y(*dst) {
                Some("GetRecordField-YReg")
            } else {
                None
            }
        }
        // `put_record` (opcode 189) CONSTRUCTS a record: it allocates a native
        // record (GC-safe for the same slot-boundary reason as `put_tuple`) and
        // reuses the interpreter's OWN construction core, so a record-CONSTRUCTING
        // function now JIT-compiles. Deopt only when a runtime term / dst operand
        // is a Y-register (the shim reads/writes X-registers or material-backed literals,
        // never a Y slot); the atom-literal id/field operands encode as typed
        // material references, but a Y there is deopted defensively.
        Instruction::PutRecord {
            id, src, dst, updates, ..
        } => {
            if is_y_reg(id)
                || is_y_reg(src)
                || reg_is_y(*dst)
                || updates.iter().any(|(f, v)| is_y_reg(f) || is_y_reg(v))
            {
                Some("PutRecord-YReg")
            } else {
                None
            }
        }
        Instruction::IsTaggedTuple { src, .. } => {
            if is_y_reg(src) {
                Some("IsTaggedTuple-YReg")
            } else {
                None
            }
        }
        // get_map_elements: deopt if the src, any key, or any dst is a Y-register
        // (the shim reads/writes X-registers via the operand encoding).
        Instruction::GetMapElements { src, pairs, .. } => {
            if is_y_reg(src) || pairs.iter().any(|(k, d)| is_y_reg(k) || reg_is_y(*d)) {
                Some("GetMapElements-YReg")
            } else {
                None
            }
        }
        // has_map_fields: a guard; deopt if the src or any key is a Y-register.
        Instruction::HasMapFields { src, keys, .. } => {
            if is_y_reg(src) || keys.iter().any(is_y_reg) {
                Some("HasMapFields-YReg")
            } else {
                None
            }
        }

        // --- SelectVal / SelectTupleArity: deopt if src is a Y-register ---
        Instruction::SelectVal { src, .. } => {
            if is_y_reg(src) { Some("SelectVal-YReg") } else { None }
        }
        Instruction::SelectTupleArity { src, .. } => {
            if is_y_reg(src) {
                Some("SelectTupleArity-YReg")
            } else {
                None
            }
        }

        // --- Swap: SUPPORTED for all X/Y operand combos (W3). ---
        // The codegen routes a Y operand through two scratch X slots + the move
        // shims (there is no move_y_y, so Y<->Y goes via scratch).
        Instruction::Swap { .. } => None,

        // Unsupported: deopt to interpreter.
        Instruction::Call { .. } => Some("Call"),
        Instruction::CallOnly { .. } => Some("CallOnly"),
        instr if is_static_append_call_ext(module, instr) => None,
        // W3b: a never-returning call-out to erlang:error/1 / nif_error/1 is
        // admitted -- it lowers to a jump to the deopt/unwind block (interpreter
        // re-runs and raises). See `is_never_returning_error_call`.
        instr if is_never_returning_error_call(module, instr) => None,
        Instruction::CallExt { .. } => Some("CallExt"),
        Instruction::CallExtOnly { .. } => Some("CallExtOnly"),
        Instruction::Send => Some("Send"),
        Instruction::LoopRec { .. } => Some("LoopRec"),
        Instruction::LoopRecEnd { .. } => Some("LoopRecEnd"),
        Instruction::RemoveMessage => Some("RemoveMessage"),
        Instruction::Wait { .. } => Some("Wait"),
        Instruction::WaitTimeout { .. } => Some("WaitTimeout"),
        Instruction::Timeout => Some("Timeout"),
        Instruction::MakeFun3(..) => Some("MakeFun3"),
        Instruction::CallFun { .. } => Some("CallFun"),
        Instruction::CallFun2 { .. } => Some("CallFun2"),
        Instruction::CallFunLast { .. } => Some("CallFunLast"),
        Instruction::CallFun2Last { .. } => Some("CallFun2Last"),
        Instruction::Apply { .. } => Some("Apply"),
        Instruction::ApplyLast { .. } => Some("ApplyLast"),
        Instruction::UpdateRecord { .. } => Some("UpdateRecord"),
        Instruction::Catch { .. } => Some("Catch"),
        Instruction::CatchEnd { .. } => Some("CatchEnd"),
        Instruction::Try { .. } => Some("Try"),
        Instruction::TryCase { .. } => Some("TryCase"),
        Instruction::TryEnd { .. } => Some("TryEnd"),
        Instruction::Raise { .. } => Some("Raise"),
        Instruction::Jump { .. } => Some("Jump"),
        Instruction::CaseEnd { .. } => Some("CaseEnd"),
        Instruction::BadRecord { .. } => Some("BadRecord"),
        // --- Bit-syntax match (bs_start_match3/4 + bs_match): SUPPORTED. ---
        // The context box lives in a frame register (rootset); `shim_bs_start_match`
        // seeds/resumes it and `shim_bs_match` advances it in place via the
        // interpreter's own `run_bs_match_commands` core, so a native bit-syntax
        // field walk (`<<F:32, Rest/binary>>`) decodes byte-identically with zero
        // per-opcode interpreter dispatch. The subject/context is always a register
        // in valid BEAM (`ctx_register`); deopt a literal defensively. Register
        // src/dst/ctx operands (X or Y) and every command variant are handled by
        // the shims (`decode_operand`/`write_reg_enc`/`apply_bs_writes` all route
        // X and Y). The standalone `bs_get_binary2` (register-sized / all-remaining
        // sub-binary) is ALSO admitted: `shim_bs_get_binary2` mirrors the
        // interpreter's `get_binary2`, so a length-prefixed walk
        // (`<<Len:8, Chunk:Len/binary, Rest/binary>>`) runs native. The
        // subject/context is always a register in valid BEAM; a literal is
        // deopted defensively. The standalone `bs_get_tail` stays rejected: it
        // only ever appears alongside `bs_get_position` / `bs_set_position`
        // (the position-save/restore of a failable sub-byte clause), which are
        // not yet admitted, so admitting it alone would be unreachable -- it
        // needs that trio as a bundle (a separate increment).
        Instruction::BsStartMatch3 { src, .. } | Instruction::BsStartMatch4 { src, .. } => {
            if matches!(src, Operand::Literal(_)) {
                Some("BsStartMatch-LitSrc")
            } else {
                None
            }
        }
        Instruction::BsMatch { ctx, .. } => {
            if matches!(ctx, Operand::Literal(_)) {
                Some("BsMatch-LitCtx")
            } else {
                None
            }
        }
        Instruction::BsGetBinary2 { ms, .. } => {
            if matches!(ms, Operand::Literal(_)) {
                Some("BsGetBinary2-LitMs")
            } else {
                None
            }
        }
        Instruction::BsGetTail { .. } => Some("BsGetTail"),
        Instruction::RecvMarkerReserve { .. } => Some("RecvMarkerReserve"),
        Instruction::RecvMarkerBind { .. } => Some("RecvMarkerBind"),
        Instruction::RecvMarkerClear { .. } => Some("RecvMarkerClear"),
        Instruction::RecvMarkerUse { .. } => Some("RecvMarkerUse"),
        Instruction::Bif0 { .. } => Some("Bif0"),

        // Any IR variant not explicitly enumerated above is unsupported
        // at Tier 1 and deopts to the interpreter. Keeping a wildcard arm
        // means the JIT compiles cleanly when new IR variants land in
        // other chunks (G1's TryCaseEnd / IfEnd / HasMapFields, additional
        // type-test opcodes, etc.) without forcing a JIT update in lockstep.
        _ => Some("OtherUnsupported"),
    }
}

// ---------------------------------------------------------------------------
// Public execution entry point
// ---------------------------------------------------------------------------

/// Insert a freshly-compiled function under its key. If it is a MUTUAL-recursion
/// entry (`recursive` with batch-compiled siblings in `_native_callees`), drain
/// each sibling into its OWN cache entry FIRST: each member selects its own
/// context in the shared binding group, so an independent entry per member keeps
/// the group alive while any member's code can run and makes a direct call to a sibling find
/// compiled code (no recompile / no `jit_*` name collision), and -- via the
/// shared `scc_group` on every entry -- lets the hook remove the whole set
/// atomically on demotion. A non-recursion S3d entry keeps owning its native
/// callees (they are inline helpers, not independently-dispatched functions), so
/// the drain is gated on `recursive`.
///
/// CRITICAL: a recursion entry's `_native_callees` mixes TWO kinds of owned
/// callee -- the SCC SIBLINGS (drained above) AND the non-member CALL-OUTS
/// (`plan_recursion_call_outs`: e.g. `t_atom`/`t_integer`, appended in
/// `compile_function_with_ext_inner`). A call-out is reached ONLY via a baked
/// `FuncId` from this SCC's body, never by cache lookup, so it must NOT be
/// drained under its `(module, name, arity)` key: a DIFFERENT SCC that shares the
/// same call-out target compiles its OWN copy (distinct code + exact binding)
/// under that same key, and the later `insert` would DROP the earlier copy while
/// the earlier SCC's native code still loads that copy's runtime material through
/// its exact callee context -- dropping the binding would be a use-after-free
/// (observed as dialyzer `erl_types` `#c{}` corruption). So
/// drain only true SCC members and keep the call-outs owned by the entry, which
/// the cache retains for exactly as long as this SCC's code can run.
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{FileTimes, OpenOptions};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    #[cfg(feature = "unsafe-jit")]
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_code_server::CodeServer;
    use dreamvm_ir::{PortableModuleAtomImage, lower};
    use dreamvm_loader::parse_beam;
    #[cfg(feature = "unsafe-jit")]
    use dreamvm_native_code::{AbiKind, AbiLayout, AbiRequirement};
    use dreamvm_native_code::{
        ArtifactDimensions, ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactMaterialKind,
        ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, CpuProfile, Endianness,
        Fingerprint, ObjectFormat, RuntimeIdentity, TEXT_ARTIFACT_UNAVAILABLE_COSTS, TargetSpec,
    };
    use dreamvm_term::VmIdentityDomain;
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    use dreamvm_term::VmIdentityRuntimeOwner;

    #[cfg(feature = "unsafe-jit")]
    static OBSERVED_EXT_CODE_CTX: AtomicUsize = AtomicUsize::new(0);

    #[cfg(feature = "unsafe-jit")]
    extern "C" fn observe_ext_code_ctx(_frame: *mut NativeFrame, code_ctx: *const CodeCtx) -> u64 {
        OBSERVED_EXT_CODE_CTX.store(code_ctx as usize, Ordering::SeqCst);
        u64::from(JITFRAME_DEOPT)
    }

    fn test_bif(bif_table: &BifTable, name: &str) -> dreamvm_term::BifRef {
        bif_table
            .lookup("erlang", name, 2)
            .unwrap_or_else(|| panic!("erlang:{name}/2 must be registered"))
    }

    #[cfg(feature = "unsafe-jit")]
    fn dispatch_test_bif(
        bif_table: &BifTable,
        module: &str,
        function: &str,
        args: &[Term],
    ) -> Term {
        let bif = bif_table
            .lookup(module, function, args.len() as u32)
            .unwrap_or_else(|| panic!("missing {module}:{function}/{}", args.len()));
        match bif_table.dispatch(bif, args) {
            dreamvm_error::NativeOutcome::Return(result) => result,
            other => panic!("{module}:{function}/{} returned {other:?}", args.len()),
        }
    }

    fn lit(value: i64) -> Box<ModuleValue> {
        Box::new(ModuleValue::Small(value))
    }

    fn nil_lit() -> Box<ModuleValue> {
        Box::new(ModuleValue::Nil)
    }

    fn atom_lit(image: &PortableModuleAtomImage, name: &str) -> Box<ModuleValue> {
        let atom = name.parse::<Atom>().expect("valid atom");
        Box::new(ModuleValue::Atom(
            image.locus_of(&atom).expect("test atom belongs to image"),
        ))
    }

    fn synthetic_module(
        module_name: &str,
        functions: Vec<(&str, u32, u32, Vec<Instruction>)>,
    ) -> DreamModule {
        let canonical_module = module_name.parse::<Atom>().expect("valid module atom");
        let canonical_functions = functions
            .iter()
            .map(|(name, _, _, _)| name.parse::<Atom>().expect("valid function atom"))
            .collect::<Vec<_>>();
        let atom_image = PortableModuleAtomImage::deduplicated(
            std::iter::once(canonical_module.clone()).chain(canonical_functions.iter().cloned()),
        )
        .expect("synthetic module atom image");
        let module = atom_image
            .locus_of(&canonical_module)
            .expect("module locus belongs to image");
        let mut lowered = Vec::new();
        let mut function_irs = Vec::new();
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        let mut info_label = 1u32;
        for ((_, arity, entry, body), canonical_function) in
            functions.into_iter().zip(canonical_functions)
        {
            let function = atom_image
                .locus_of(&canonical_function)
                .expect("function locus belongs to image");
            offsets.insert(Label(info_label), lowered.len());
            lowered.push(Instruction::Label { n: info_label });
            lowered.push(Instruction::FuncInfo {
                module,
                function,
                arity,
            });
            offsets.insert(Label(entry), lowered.len());
            lowered.push(Instruction::Label { n: entry });
            for instruction in body {
                if let Instruction::Label { n } = &instruction {
                    offsets.insert(Label(*n), lowered.len());
                }
                lowered.push(instruction);
            }
            function_irs.push(FunctionIr {
                name: function,
                arity,
                entry: Label(entry),
            });
            info_label = info_label.max(entry).saturating_add(1);
        }
        DreamModule::with_defaults(atom_image, module, function_irs, lowered, offsets)
    }

    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    fn activate_test_module(module: DreamModule) -> Arc<ActivatedExecutionModule> {
        let atoms = Arc::new(AtomTable::default());
        let mut code_server = CodeServer::new(VmIdentityDomain::new(), atoms);
        code_server
            .activate_default_direct(Arc::new(module))
            .expect("synthetic module activates")
    }

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn activate_test_module(module: DreamModule) -> Arc<ActivatedExecutionModule> {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (_term_owner, lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("one test VM claims one term domain");
        let atoms = Arc::new(AtomTable::default());
        let mut code_server = CodeServer::new(vm, atoms);
        let module = Arc::new(module);
        let info = module.loaded_info();
        let mut claim = code_server
            .reserve_module_activation(module, info, None)
            .expect("synthetic module activation reserves");
        claim
            .prepare_activation(&lease)
            .expect("synthetic module activates in the selected term domain");
        code_server
            .complete_activated_direct(claim.into_prepared().expect("activation is prepared"))
            .expect("synthetic activated module completes without publication")
    }

    fn activated_function(
        owner: &ActivatedExecutionModule,
        function: ModuleAtomIndex,
    ) -> AtomIndex {
        owner
            .atom(function)
            .expect("function belongs to activated module")
            .clone()
    }

    fn portable_function_named<'module>(
        module: &'module DreamModule,
        name: &str,
        arity: u32,
    ) -> &'module FunctionIr {
        module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity
                    && module
                        .atom(function.name)
                        .is_some_and(|atom| atom.as_str() == name)
            })
            .unwrap_or_else(|| panic!("missing {name}/{arity}"))
    }

    fn portable_atom_image<const N: usize>(
        names: [&str; N],
    ) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
        let atoms = names.map(|name| name.parse::<Atom>().expect("valid test atom"));
        let image =
            PortableModuleAtomImage::deduplicated(atoms.iter().cloned()).expect("test atom image");
        let loci = atoms.map(|atom| {
            image
                .locus_of(&atom)
                .expect("test atom belongs to its image")
        });
        (image, loci)
    }

    fn empty_test_module(module_name: &str) -> DreamModule {
        let (image, [module]) = portable_atom_image([module_name]);
        DreamModule::with_defaults(
            image,
            module,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        )
    }

    fn s3d_graph_module() -> DreamModule {
        let mut large_callee = (0..140)
            .map(|_| Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            })
            .collect::<Vec<_>>();
        large_callee.push(Instruction::Return);
        synthetic_module(
            "artifact_s3d",
            vec![
                (
                    "head",
                    1,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 1,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 1,
                            label: Label(4),
                        },
                        Instruction::Return,
                    ],
                ),
                ("callee", 1, 4, large_callee),
            ],
        )
    }

    fn recursion_callout_module() -> DreamModule {
        synthetic_module(
            "artifact_recursion_callout",
            vec![
                (
                    "loop",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "callout",
                    0,
                    4,
                    vec![
                        Instruction::Move {
                            src: Operand::Register(Register::X(0)),
                            dst: Register::X(0),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn recursion_with_yielding_callout_module() -> DreamModule {
        synthetic_module(
            "artifact_yielding_callout",
            vec![
                (
                    "loop",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "yielding",
                    0,
                    4,
                    vec![Instruction::CallOnly {
                        arity: 0,
                        label: Label(4),
                    }],
                ),
            ],
        )
    }

    fn fused_pair_module() -> DreamModule {
        synthetic_module(
            "artifact_fused_pair",
            vec![
                (
                    "left",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::Return,
                    ],
                ),
                (
                    "right",
                    0,
                    4,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn tail_cycle_module(name: &str, entries: &[u32]) -> DreamModule {
        let function_names = ["member_a", "member_b", "member_c"];
        assert!(!entries.is_empty());
        assert!(entries.len() <= function_names.len());
        let functions = entries
            .iter()
            .enumerate()
            .map(|(index, &entry)| {
                let next = entries[(index + 1) % entries.len()];
                (
                    function_names[index],
                    1,
                    entry,
                    vec![Instruction::CallOnly {
                        arity: 1,
                        label: Label(next),
                    }],
                )
            })
            .collect();
        synthetic_module(name, functions)
    }

    fn non_fused_non_tail_cycle_module() -> DreamModule {
        synthetic_module(
            "artifact_non_fused_non_tail",
            vec![
                (
                    "left",
                    0,
                    2,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(4),
                        },
                        Instruction::CallOnly {
                            arity: 0,
                            label: Label(4),
                        },
                    ],
                ),
                (
                    "right",
                    0,
                    4,
                    vec![
                        Instruction::Call {
                            arity: 0,
                            label: Label(2),
                        },
                        Instruction::Return,
                    ],
                ),
            ],
        )
    }

    fn persistent_test_key(source: dreamvm_ir::BeamSourceIdentity) -> PersistentArtifactKey {
        persistent_test_key_for_target(source, TargetSpec::baseline_x86_64_linux())
    }

    fn persistent_test_key_for_target(
        source: dreamvm_ir::BeamSourceIdentity,
        target: TargetSpec,
    ) -> PersistentArtifactKey {
        PersistentArtifactKey::try_new(
            source,
            ArtifactDimensions {
                product: NativeExecutionProduct::LegacyOwningAbi12,
                schemas: ArtifactSchemaVersions::new(1, 3, 1, 1, 1, 1, 1, 1),
                compiler: CompilerIdentity {
                    backend: "cranelift".to_owned(),
                    version: cranelift_object::VERSION.to_owned(),
                    shared_flags: BTreeMap::new(),
                },
                target,
                codegen: CodegenPolicy::initial_static_object(),
                runtime: RuntimeIdentity {
                    otp_release: "test".to_owned(),
                    runtime_profile: "test".to_owned(),
                    runtime_archives: BTreeMap::new(),
                    features: BTreeSet::new(),
                    capabilities: BTreeSet::new(),
                    helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
                    bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&BifTable::new())
                        .expect("test BIF inventory is dense"),
                },
            },
        )
        .expect("real fixture source must admit a persistent test key")
    }

    fn lowered_fixture_module(name: &str, bif_table: &BifTable) -> DreamModule {
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed fixture must parse");
        lower(&repr, bif_table).expect("committed fixture must lower")
    }

    fn raw_lattice_labels_for_fixture(instrs: &[Instruction]) -> BTreeSet<u32> {
        let mut function = Function::new();
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
        let label_blocks = instrs
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::Label { n } => Some(((0, *n), builder.create_block())),
                _ => None,
            })
            .collect();
        raw_lattice_branch_param_labels(instrs, &label_blocks, 0)
    }

    fn assert_repeated_exact_artifact(
        plan: &ArtifactConsumerPlan,
        module: &DreamModule,
        bif_table: &BifTable,
        shape: &str,
    ) {
        let first = emit_artifact_module_product(plan, module, bif_table)
            .unwrap_or_else(|error| panic!("first {shape} artifact emission: {error}"));
        for iteration in 0..16 {
            let repeated = emit_artifact_module_product(plan, module, bif_table)
                .unwrap_or_else(|error| panic!("repeated {shape} artifact emission: {error}"));
            assert_eq!(first, repeated, "{shape} emission {iteration}");
        }
    }

    #[test]
    fn generic_artifact_module_seam_preserves_existing_mixed_material_product() {
        use sha2::{Digest as _, Sha256};

        let digest = |bytes: &[u8]| Fingerprint::new(Sha256::digest(bytes).into());
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mixed fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("mixed fixture must project exactly");
        let product = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("mixed fixture must emit exactly");

        // Pin the complete private graph and consumer projection, not only
        // their definition counts. A backend-seam refactor must consume the
        // same recipes, bindings, symbols, and rejection inventory. ADR 0042
        // makes the exact BIF ABI part of the key, and the complete key digest
        // namespaces object symbols. A corrected BIF inventory therefore
        // changes the graph, object, and manifest pins while the structural
        // and material assertions below must remain stable.
        assert_eq!(
            digest(format!("{graph:#?}").as_bytes()).to_string(),
            "d59bb5dc8eeba63630a0786a180b1336d9c44d714918422e640dff523db75ae8"
        );
        assert_eq!(
            digest(format!("{plan:#?}").as_bytes()).to_string(),
            "80a8f87dbb1c1eca7a5f1470015f272df3e34d390e94a5ab80471940085063c9"
        );

        assert_eq!(product.object().len(), 6_440);
        assert_eq!(
            digest(product.object()).to_string(),
            "8751086dd80f53a81035a4624527262ffcf49f4141283ad150307c4eeb29204d"
        );
        let manifest = product.manifest().canonical_bytes();
        assert_eq!(manifest.len(), 1_109);
        assert_eq!(
            digest(&manifest).to_string(),
            "48bdeddf2ea33c327a6d41521342bc98ae815b8eccfde1123b7a6111a2958a99"
        );

        let materials = product
            .manifest()
            .definitions()
            .iter()
            .flat_map(|definition| {
                definition
                    .materials()
                    .iter()
                    .enumerate()
                    .map(move |(ordinal, material)| {
                        format!(
                            "{}:{:?}:{ordinal}:{:?}:{}:{}\n",
                            definition.identity().entry_label(),
                            definition.identity().role(),
                            material.kind(),
                            material.byte_len(),
                            material.sha256(),
                        )
                    })
            })
            .collect::<String>();
        assert_eq!(
            materials,
            concat!(
                "2:Entry:0:LiteralEtf:26:",
                "b60561c8046f2ec9c53138fe1974a1cb199b5d9c5a51f8e3a1f3a88269729a08\n",
                "2:Entry:1:LiteralEtf:29:",
                "c0a0df843da533bc1fd33e61cd63b209278f92708d8ff2e0ab71bffa5fa5cdec\n",
                "2:Entry:2:LiteralEtf:27:",
                "db6d3c734add6932a6333ea6a3946a9169dcf24f346723715d4b0b6ad9ba7100\n",
                "2:Entry:3:OperandEncoding:48:",
                "8a63e339139f4b17cf0767326c81c3812427a69a4c29d0b828aff90af46ad845\n",
                "19:Entry:0:ModuleValueCoordinate:24:",
                "61fc3bed9e561b4963738961f9010198c980c5b6dc3beff44386a7c939e0f9c1\n",
                "19:Entry:1:LiteralEtf:26:",
                "1080bff4461228086b3a07fc852baff749b7984448ce46e6491137953e1135ee\n",
                "19:Entry:2:OperandEncoding:47:",
                "9dc63afc321ef7de205c849fa5628bbbd36cba11b6e05ec619152263de6cbe31\n",
                "19:Entry:3:LiteralEtf:27:",
                "56ee8f57ac1633ba2661ab96cb1c790c7d35b943e46f6503674a44688903a357\n",
            )
        );
    }

    const AOT_DETERMINISM_CHILD_OUTPUT: &str = "DREAM_AOT_DETERMINISM_CHILD_OUTPUT";
    const AOT_DETERMINISM_FIXTURE: &str = "DREAM_AOT_DETERMINISM_FIXTURE";
    const AOT_DETERMINISM_REVERSE_ROOTS: &str = "DREAM_AOT_DETERMINISM_REVERSE_ROOTS";
    const AOT_DETERMINISM_JIT_NAMESPACES: &str = "DREAM_AOT_DETERMINISM_JIT_NAMESPACES";
    const AOT_DETERMINISM_ALLOCATIONS: &str = "DREAM_AOT_DETERMINISM_ALLOCATIONS";
    const AOT_DETERMINISM_WARM_EMITTER: &str = "DREAM_AOT_DETERMINISM_WARM_EMITTER";
    const AOT_DETERMINISM_RUNTIME_PROFILE: &str = "DREAM_AOT_DETERMINISM_RUNTIME_PROFILE";

    #[derive(Debug, PartialEq, Eq)]
    struct DeterminismProduct {
        object: Vec<u8>,
        manifest: Vec<u8>,
        rejections: Vec<u8>,
    }

    fn read_determinism_product(directory: &Path) -> DeterminismProduct {
        DeterminismProduct {
            object: std::fs::read(directory.join("module.o")).expect("child object"),
            manifest: std::fs::read(directory.join("module.manifest")).expect("child manifest"),
            rejections: std::fs::read(directory.join("module.rejections"))
                .expect("child rejection provenance"),
        }
    }

    fn rejection_provenance_snapshot(plan: &ArtifactModulePlan) -> Vec<u8> {
        let mut snapshot = String::new();
        for (entry_label, rejection) in &plan.rejection_provenance {
            snapshot.push_str(&format!(
                "{entry_label}\t{:?}\t{:?}\t{:?}\t{:?}\t{:?}\n",
                rejection.phase(),
                rejection.reason(),
                rejection.detail(),
                rejection.source(),
                rejection.dependency_entry_label(),
            ));
        }
        snapshot.into_bytes()
    }

    fn run_determinism_child(
        fixture: &Path,
        output: &Path,
        cwd: &Path,
        reverse_roots: bool,
        jit_namespaces: usize,
        allocations: usize,
        warm_emitter: bool,
        runtime_profile: &str,
    ) -> DeterminismProduct {
        let mut command = Command::new(std::env::current_exe().expect("current test executable"));
        command
            .arg("--exact")
            .arg("compiler::tests::aot_determinism_child")
            .arg("--nocapture")
            .current_dir(cwd)
            .env(AOT_DETERMINISM_CHILD_OUTPUT, output)
            .env(AOT_DETERMINISM_FIXTURE, fixture)
            .env(
                AOT_DETERMINISM_REVERSE_ROOTS,
                if reverse_roots { "1" } else { "0" },
            )
            .env(AOT_DETERMINISM_JIT_NAMESPACES, jit_namespaces.to_string())
            .env(AOT_DETERMINISM_ALLOCATIONS, allocations.to_string())
            .env(
                AOT_DETERMINISM_WARM_EMITTER,
                if warm_emitter { "1" } else { "0" },
            )
            .env(AOT_DETERMINISM_RUNTIME_PROFILE, runtime_profile)
            .env_remove("DREAM_JIT_BUDGET")
            .env_remove("DREAM_JIT_FORCE_INLINE");
        if reverse_roots {
            command
                .env("DREAM_JIT_BUDGET", "1")
                .env("DREAM_JIT_FORCE_INLINE", "1");
        }
        let status = command.status().expect("determinism child must start");
        assert!(status.success(), "determinism child failed: {status}");
        read_determinism_product(output)
    }

    #[test]
    fn aot_determinism_child() {
        let Some(output) = std::env::var_os(AOT_DETERMINISM_CHILD_OUTPUT) else {
            return;
        };
        let fixture =
            PathBuf::from(std::env::var_os(AOT_DETERMINISM_FIXTURE).expect("child fixture path"));
        let reverse_roots =
            std::env::var(AOT_DETERMINISM_REVERSE_ROOTS).expect("child root-order setting") == "1";
        let jit_namespaces = std::env::var(AOT_DETERMINISM_JIT_NAMESPACES)
            .expect("child JIT namespace count")
            .parse::<usize>()
            .expect("JIT namespace count");
        let allocations = std::env::var(AOT_DETERMINISM_ALLOCATIONS)
            .expect("child allocation count")
            .parse::<usize>()
            .expect("allocation count");
        let warm_emitter =
            std::env::var(AOT_DETERMINISM_WARM_EMITTER).expect("child emitter state") == "1";
        let runtime_profile =
            std::env::var(AOT_DETERMINISM_RUNTIME_PROFILE).expect("child runtime profile");

        let retained_allocations = (0..allocations)
            .map(|index| {
                vec![u8::try_from(index % 251).expect("bounded allocation byte"); 17 + index % 4093]
                    .into_boxed_slice()
            })
            .collect::<Vec<_>>();
        for _ in 0..jit_namespaces {
            std::hint::black_box(
                JitSymbolNamespace::fresh()
                    .function_name(NativeFunctionIdentity::new(2, NativeFunctionRole::Entry)),
            );
        }
        std::hint::black_box(&retained_allocations);

        let bif_table = BifTable::new();
        if warm_emitter {
            let warmup_module = lowered_fixture_module("arith", &bif_table);
            let warmup_key = persistent_test_key(warmup_module.metadata.source_identity);
            let warmup = emit_static_module_artifact(&warmup_module, &warmup_key, &bif_table)
                .expect("warm-up production emission")
                .expect("arith fixture must contain admitted definitions");
            warmup
                .manifest()
                .validate_object(warmup.object())
                .expect("warm-up product must validate");
        }

        let bytes = std::fs::read(fixture).expect("child fixture bytes");
        let repr = parse_beam(&bytes).expect("copied committed fixture must parse");
        let mut module = lower(&repr, &bif_table).expect("fixture must lower");
        if reverse_roots {
            module.functions.reverse();
        }
        let mut runtime = persistent_test_key(module.metadata.source_identity)
            .dimensions()
            .runtime
            .clone();
        runtime.runtime_profile = runtime_profile;
        let key = static_artifact_key(module.metadata.source_identity, runtime)
            .expect("real fixture must admit a production key");
        let plan = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("real fixture must produce a static plan");
        let product = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("production emission")
            .expect("fixture must contain admitted definitions");
        product
            .manifest()
            .validate_object(product.object())
            .expect("child product must validate");

        let output = PathBuf::from(output);
        std::fs::create_dir_all(&output).expect("child output directory");
        std::fs::write(output.join("module.o"), product.object()).expect("child object output");
        std::fs::write(
            output.join("module.manifest"),
            product.manifest().canonical_bytes(),
        )
        .expect("child manifest output");
        std::fs::write(
            output.join("module.rejections"),
            rejection_provenance_snapshot(&plan),
        )
        .expect("child rejection provenance output");
    }

    #[test]
    fn production_artifact_is_cross_process_environment_independent_and_key_sensitive() {
        let temp = tempfile::tempdir().expect("determinism temp directory");
        let first_root = temp.path().join("short");
        let second_root = temp
            .path()
            .join("a-deliberately-different-and-deeper")
            .join("fixture-root");
        std::fs::create_dir_all(&first_root).expect("first fixture root");
        std::fs::create_dir_all(&second_root).expect("second fixture root");
        let first_fixture = first_root.join("first-name.beam");
        let second_fixture = second_root.join("unrelated-name.bin");
        let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("bin_match");
        std::fs::write(&first_fixture, fixture_bytes).expect("first fixture copy");
        std::fs::write(&second_fixture, fixture_bytes).expect("second fixture copy");
        OpenOptions::new()
            .write(true)
            .open(&first_fixture)
            .expect("first fixture file")
            .set_times(
                FileTimes::new()
                    .set_accessed(UNIX_EPOCH + Duration::from_secs(11))
                    .set_modified(UNIX_EPOCH + Duration::from_secs(13)),
            )
            .expect("first fixture timestamps");
        OpenOptions::new()
            .write(true)
            .open(&second_fixture)
            .expect("second fixture file")
            .set_times(
                FileTimes::new()
                    .set_accessed(UNIX_EPOCH + Duration::from_secs(1_700_000_011))
                    .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_013)),
            )
            .expect("second fixture timestamps");

        let first_output = temp.path().join("first-output");
        let second_output = temp.path().join("second-output");
        let first = run_determinism_child(
            &first_fixture,
            &first_output,
            &first_root,
            false,
            0,
            0,
            false,
            "determinism",
        );
        let second = run_determinism_child(
            &second_fixture,
            &second_output,
            &second_root,
            true,
            4096,
            4096,
            true,
            "determinism",
        );
        assert_eq!(
            first, second,
            "paths, timestamps, root traversal, allocation pointers, JIT namespaces, \
             JIT policy environment, prior production emission, and fresh-process state \
             must not affect the production product"
        );

        let changed_key_output = temp.path().join("changed-key-output");
        let changed_key = run_determinism_child(
            &second_fixture,
            &changed_key_output,
            &second_root,
            true,
            8192,
            8192,
            true,
            "determinism-changed",
        );
        assert_ne!(
            first.object, changed_key.object,
            "the exact persistent key must affect object identity"
        );
        assert_ne!(
            first.manifest, changed_key.manifest,
            "the exact persistent key must affect the canonical manifest"
        );
    }

    #[test]
    fn otp_rejection_provenance_is_canonical_across_processes() {
        let temp = tempfile::tempdir().expect("rejection determinism temp directory");
        let first_root = temp.path().join("first");
        let second_root = temp.path().join("second");
        std::fs::create_dir_all(&first_root).expect("first fixture root");
        std::fs::create_dir_all(&second_root).expect("second fixture root");
        let first_fixture = first_root.join("maps.beam");
        let second_fixture = second_root.join("renamed-maps.bin");
        let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("otp/maps");
        std::fs::write(&first_fixture, fixture_bytes).expect("first fixture copy");
        std::fs::write(&second_fixture, fixture_bytes).expect("second fixture copy");

        let first = run_determinism_child(
            &first_fixture,
            &first_root.join("output"),
            &first_root,
            false,
            0,
            0,
            false,
            "rejection-determinism",
        );
        let second = run_determinism_child(
            &second_fixture,
            &second_root.join("output"),
            &second_root,
            false,
            4096,
            4096,
            true,
            "rejection-determinism",
        );

        assert_eq!(
            first.rejections, second.rejections,
            "fresh-process hash seeds and compiler state must not change typed rejection provenance"
        );
        let snapshot = String::from_utf8(first.rejections).expect("ASCII rejection snapshot");
        let maps_filtermap_rejection = snapshot.lines().find(|line| line.starts_with("95\t"));
        assert_eq!(
            maps_filtermap_rejection,
            Some("95\tAdmission\tUnsupportedOpcode\t\"CallFun2\"\tNone\tNone"),
            "the real maps corpus case must select the rejection from the lowest-label repeated callee"
        );
    }

    fn emit_test_artifact_graph(
        module: &DreamModule,
        roots: impl IntoIterator<Item = u32>,
        bif_table: &BifTable,
    ) -> (ArtifactConsumerPlan, StaticModuleArtifact) {
        let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(raw);
        let graph = ArtifactModulePlan::from_roots(module, key.digest(), bif_table, roots);
        assert!(
            graph.rejected_entries.is_empty(),
            "constructed recipe graph must be fully admitted"
        );
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");
        let product = emit_artifact_module_product_with_key(&plan, module, bif_table, &key)
            .expect("complete material-free recipe graph must produce an artifact");
        (plan, product)
    }

    #[test]
    fn artifact_plan_retains_an_exact_matching_persistent_key() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_callext_b", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let plan = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("the exact raw module/key pair must plan");

        assert_eq!(
            plan.artifact_key,
            ArtifactPlanKey::Persistent(Box::new(key.clone()))
        );
        assert_eq!(plan.artifact_key.digest(), key.digest());
    }

    #[test]
    fn artifact_plan_rejects_a_mismatched_raw_source_key() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_callext_b", &bif_table);
        let foreign = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("foreign committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(foreign);
        let dreamvm_ir::BeamSourceIdentity::RawBeam(module_source) =
            module.metadata.source_identity
        else {
            panic!("lowered fixture must retain raw source identity");
        };

        assert_eq!(
            ArtifactModulePlan::new(&module, &key, &bif_table),
            Err(ArtifactPlanError::SourceMismatch {
                module: module_source.into_bytes(),
                key: key.beam().into_bytes(),
            })
        );
    }

    #[test]
    fn artifact_plan_rejects_a_synthetic_module_before_planning() {
        let bif_table = BifTable::new();
        let raw = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_callext_b"))
            .expect("committed fixture must parse")
            .source_identity;
        let key = persistent_test_key(raw);

        assert_eq!(
            ArtifactModulePlan::new(&s3d_graph_module(), &key, &bif_table),
            Err(ArtifactPlanError::SyntheticSource)
        );
    }

    #[test]
    fn artifact_plan_is_canonical_and_closes_s3d_contexts_once() {
        let module = s3d_graph_module();
        let artifact = ArtifactKeyDigest::new([0x42; 32]);
        let bif_table = BifTable::new();
        let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4, 2]);
        let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);
        let complete = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);

        assert_eq!(forward, reverse);
        assert_eq!(forward, complete);
        assert!(complete.rejected_entries.is_empty());
        assert_eq!(complete.definitions.len(), 2);
        let head = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
        let callee = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
        assert_eq!(complete.definitions[&head].local_contexts, [callee]);
        assert!(complete.definitions[&head].catalog_entry);
        assert!(complete.definitions[&callee].catalog_entry);
        assert_eq!(
            complete.definitions[&head].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 2 }
        );
        assert_eq!(
            complete.definitions[&callee].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
        );
        assert!(complete.definitions.values().all(|definition| {
            definition.symbol
                == ArtifactFunctionSymbol::new(artifact, definition.identity).linker_name()
        }));
    }

    #[test]
    fn artifact_consumer_projection_is_value_only_canonical_and_closed() {
        let module = fused_pair_module();
        let artifact = ArtifactKeyDigest::new([0x43; 32]);
        let bif_table = BifTable::new();
        let forward = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [2, 4]);
        let reverse = ArtifactModulePlan::from_roots(&module, artifact, &bif_table, [4, 2]);

        let forward =
            ArtifactConsumerPlan::from_plan(&forward).expect("closed plan must project exactly");
        let reverse = ArtifactConsumerPlan::from_plan(&reverse)
            .expect("root order must not affect projection");
        assert_eq!(forward, reverse);
        assert_eq!(forward.artifact_key.digest(), artifact);

        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
        assert_eq!(
            forward.definitions[&body].linkage,
            ArtifactConsumerLinkage::InternalBody
        );
        assert!(forward.definitions[&body].local_bindings.is_empty());
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedEntry);
            let definition = &forward.definitions[&identity];
            assert_eq!(definition.linkage, ArtifactConsumerLinkage::CatalogEntry);
            assert_eq!(
                definition.local_bindings,
                [ArtifactLocalBinding {
                    ordinal: 0,
                    target: body,
                }]
            );
            assert_eq!(
                definition.calling_convention,
                ArtifactCallConvention::Standard
            );
        }

        let mut malformed = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x44; 32]),
            &bif_table,
            [2],
        );
        let entry = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedEntry);
        malformed
            .definitions
            .get_mut(&entry)
            .expect("fused entry")
            .identity = body;
        assert!(matches!(
            ArtifactConsumerPlan::from_plan(&malformed),
            Err(ArtifactConsumerError::DefinitionIdentityMismatch {
                key,
                definition,
            }) if key == entry && definition == body
        ));

        malformed
            .definitions
            .get_mut(&entry)
            .expect("fused entry")
            .identity = entry;
        malformed.definitions.remove(&body);
        assert!(matches!(
            ArtifactConsumerPlan::from_plan(&malformed),
            Err(ArtifactConsumerError::UnresolvedLocalBinding {
                definition,
                target,
            }) if definition == entry && target == body
        ));
    }

    #[derive(Debug, PartialEq, Eq)]
    struct IndependentPreparedIdentityDimensions {
        definition_count: u64,
        local_binding_count: u64,
        recipe_member_count: u64,
        rejected_entry_count: u64,
        canonical_key_bytes: u64,
        identity_heap_payload_bytes: u64,
    }

    fn independent_fixture_u64(value: usize, dimension: &str) -> u64 {
        u64::try_from(value)
            .unwrap_or_else(|_| panic!("{dimension} must fit u64 in the test fixture"))
    }

    fn independent_fixture_product(left: u64, right: u64, dimension: &str) -> u64 {
        left.checked_mul(right)
            .unwrap_or_else(|| panic!("{dimension} must not overflow in the test fixture"))
    }

    fn independent_fixture_sum(left: u64, right: u64, dimension: &str) -> u64 {
        left.checked_add(right)
            .unwrap_or_else(|| panic!("{dimension} must not overflow in the test fixture"))
    }

    fn independently_enumerated_identity_dimensions(
        identity: &PreparedTextArtifactIdentity,
    ) -> IndependentPreparedIdentityDimensions {
        let definition_count =
            independent_fixture_u64(identity.definitions.len(), "definition count");
        let rejected_entry_count =
            independent_fixture_u64(identity.rejected_entries.len(), "rejected entry count");
        let canonical_key_bytes =
            independent_fixture_u64(identity.canonical_key.len(), "canonical key bytes");

        // Boxed definition storage includes each inline value and its padding.
        // Nested String and Vec allocations are enumerated separately below.
        let mut identity_heap_payload_bytes = independent_fixture_sum(
            canonical_key_bytes,
            independent_fixture_product(
                definition_count,
                independent_fixture_u64(
                    std::mem::size_of::<ArtifactConsumerDefinition>(),
                    "definition width",
                ),
                "definition array bytes",
            ),
            "key and definition bytes",
        );
        identity_heap_payload_bytes = independent_fixture_sum(
            identity_heap_payload_bytes,
            independent_fixture_product(
                rejected_entry_count,
                independent_fixture_u64(std::mem::size_of::<u32>(), "rejected entry width"),
                "rejected entry bytes",
            ),
            "rejected inventory bytes",
        );

        let mut local_binding_count = 0_u64;
        let mut recipe_member_count = 0_u64;
        for definition in &identity.definitions {
            identity_heap_payload_bytes = independent_fixture_sum(
                identity_heap_payload_bytes,
                independent_fixture_u64(definition.symbol.capacity(), "symbol allocation bytes"),
                "symbol payload bytes",
            );

            let binding_len =
                independent_fixture_u64(definition.local_bindings.len(), "local binding count");
            local_binding_count =
                independent_fixture_sum(local_binding_count, binding_len, "local binding count");
            identity_heap_payload_bytes = independent_fixture_sum(
                identity_heap_payload_bytes,
                independent_fixture_product(
                    independent_fixture_u64(
                        definition.local_bindings.capacity(),
                        "local binding allocation count",
                    ),
                    independent_fixture_u64(
                        std::mem::size_of::<ArtifactLocalBinding>(),
                        "local binding width",
                    ),
                    "local binding allocation bytes",
                ),
                "local binding payload bytes",
            );

            let recipe_members = match &definition.recipe {
                ArtifactEmissionRecipe::RecursionBody { members, .. }
                | ArtifactEmissionRecipe::FusedCall { members, .. }
                | ArtifactEmissionRecipe::FusedSharedBody { members }
                | ArtifactEmissionRecipe::FusedTail { members, .. } => Some(members),
                ArtifactEmissionRecipe::Ordinary { .. }
                | ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
                | ArtifactEmissionRecipe::TailEntryWrapper { .. }
                | ArtifactEmissionRecipe::FusedEntryWrapper { .. } => None,
            };
            let recipe_member_len =
                independent_fixture_u64(recipe_members.map_or(0, Vec::len), "recipe member count");
            recipe_member_count = independent_fixture_sum(
                recipe_member_count,
                recipe_member_len,
                "recipe member count",
            );
            identity_heap_payload_bytes = independent_fixture_sum(
                identity_heap_payload_bytes,
                independent_fixture_product(
                    independent_fixture_u64(
                        recipe_members.map_or(0, Vec::capacity),
                        "recipe member allocation count",
                    ),
                    independent_fixture_u64(std::mem::size_of::<u32>(), "recipe member width"),
                    "recipe member allocation bytes",
                ),
                "recipe member payload bytes",
            );
        }

        IndependentPreparedIdentityDimensions {
            definition_count,
            local_binding_count,
            recipe_member_count,
            rejected_entry_count,
            canonical_key_bytes,
            identity_heap_payload_bytes,
        }
    }

    struct BaseArtifactGolden {
        fixture: &'static str,
        key_bytes: usize,
        key_sha256: &'static str,
        object_bytes: usize,
        object_sha256: &'static str,
        manifest_bytes: usize,
        manifest_sha256: &'static str,
        definition_descriptor_count: usize,
        definition_descriptor_sha256: &'static str,
        relocation_count: usize,
        relocation_sha256: &'static str,
        rejected_entries: &'static [u32],
    }

    // ADR 0042 binds each artifact key to the exact BIF ABI, and canonical
    // object symbols include that key digest. A BIF inventory correction must
    // therefore refresh key, object, and manifest pins together. Definition,
    // relocation, rejection, and size pins independently prevent blessing a
    // compiler-shape drift as if it were only an ABI identity change. The
    // manifest assertion separately keeps the LegacyOwningAbi12 frame at
    // its existing 272-byte layout while the BIF identity changes.
    const PREPARED_BUILD_BASE_GOLDENS: &[BaseArtifactGolden] = &[
        BaseArtifactGolden {
            fixture: "arith",
            key_bytes: 328,
            key_sha256: "f5c4ac1932bb75de77a4eefc559ccf363b710d11ab604329da27b252489c4655",
            object_bytes: 2_392,
            object_sha256: "456a940c6f5c65a787a9def6f6e9a19a65284444719b8decd21c5ed54bc148eb",
            manifest_bytes: 668,
            manifest_sha256: "196b437f588e50c89c95804550309bb204b51e7601a3fc60a1574f2b3b93587e",
            definition_descriptor_count: 5,
            definition_descriptor_sha256: "27f5b435e8a7b2eb40f9fb58cd5fdf4411679519e031c5ee1a9714cc887a6a58",
            relocation_count: 0,
            relocation_sha256: "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
            rejected_entries: &[12, 14],
        },
        BaseArtifactGolden {
            fixture: "rec_mutual",
            key_bytes: 328,
            key_sha256: "8e19be905aebdbc8c0c70ff829868443b11ba3124061c9a4dc037bab7b036bbf",
            object_bytes: 23_296,
            object_sha256: "06e5e2e1f86753fec9b28a01f4cd01b5b9e8ee7793dfccff0d9ff08e38eac774",
            manifest_bytes: 1_611,
            manifest_sha256: "c90e137397a85225d6bc363132843c11523b7449206c366a8b7a92b5e5e38d41",
            definition_descriptor_count: 19,
            definition_descriptor_sha256: "8f61a9bdec8ba9f5a63f17865a557a588aedde31bc67d17a0d080e87c2d7b4ac",
            relocation_count: 13,
            relocation_sha256: "549cdbce1e822a31b8651ddd96b62392bf7288823b71e7f6a6ce9656396ec4fe",
            rejected_entries: &[31, 40, 48, 50],
        },
        BaseArtifactGolden {
            fixture: "sieve",
            key_bytes: 328,
            key_sha256: "0e8e71b9501397188ef93c5287605d1e3999b2c021cca2b60d67d8a12d6d508a",
            object_bytes: 2_040,
            object_sha256: "bcb98e3e8139ea3421efaa9e92130fb1a0f3742e000efa8d5bdfb6f58cade620",
            manifest_bytes: 599,
            manifest_sha256: "4a9e6a36db1ee5de433b41047aff58e15f489eb95752d263da39f004173ae625",
            definition_descriptor_count: 2,
            definition_descriptor_sha256: "147c4d98d9ec54809030e0de5a721d257cc7a45a5991311665ad9b22f8f697b7",
            relocation_count: 1,
            relocation_sha256: "273640413c48815304c936cc6f7762105abee9d1287f6644a7cece6e6c2cff17",
            rejected_entries: &[2, 8, 10],
        },
        BaseArtifactGolden {
            fixture: "jit_shared_callout_literals",
            key_bytes: 328,
            key_sha256: "65eb225ee3bad0c6695ca2f59b54178e6e966a221430cd7062b637c28a259f53",
            object_bytes: 6_440,
            object_sha256: "8751086dd80f53a81035a4624527262ffcf49f4141283ad150307c4eeb29204d",
            manifest_bytes: 1_109,
            manifest_sha256: "48bdeddf2ea33c327a6d41521342bc98ae815b8eccfde1123b7a6111a2958a99",
            definition_descriptor_count: 5,
            definition_descriptor_sha256: "4d414cc522a383ea5b0e6b1b0280db24e84cd32682c304047996a5d95548cd06",
            relocation_count: 3,
            relocation_sha256: "942d224525a16e40b550ee8948433b460b438726e51865107a4f385b909d3662",
            rejected_entries: &[12, 15, 23, 25],
        },
    ];

    #[test]
    fn prepared_artifact_build_matches_independent_base_goldens() {
        use sha2::{Digest as _, Sha256};

        let digest = |bytes: &[u8]| Fingerprint::new(Sha256::digest(bytes).into());
        let bif_table = BifTable::new();

        for golden in PREPARED_BUILD_BASE_GOLDENS {
            let module = lowered_fixture_module(golden.fixture, &bif_table);
            let key = persistent_test_key(module.metadata.source_identity);
            let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
                .unwrap_or_else(|error| panic!("{} graph: {error}", golden.fixture));
            let consumer = ArtifactConsumerPlan::from_plan(&graph)
                .unwrap_or_else(|error| panic!("{} consumer: {error}", golden.fixture));
            let prepared = PreparedTextArtifactBuild::try_new(consumer)
                .unwrap_or_else(|error| panic!("{} preparation: {error}", golden.fixture));
            let dimensions = independently_enumerated_identity_dimensions(&prepared.identity);

            assert_eq!(
                prepared.identity.canonical_key.as_ref(),
                key.canonical_bytes()
            );
            assert_eq!(
                prepared
                    .identity
                    .definitions
                    .iter()
                    .map(|definition| definition.identity)
                    .collect::<Vec<_>>(),
                graph.definitions.keys().copied().collect::<Vec<_>>(),
                "{} closed definition identity",
                golden.fixture
            );
            assert_eq!(prepared.declarations.artifact_count, 1);
            assert_eq!(
                prepared.declarations.source_entry_count,
                u64::try_from(module.functions.len()).expect("fixture source entry count fits"),
                "{} source entry count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.definition_count, dimensions.definition_count,
                "{} definition count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.local_binding_count, dimensions.local_binding_count,
                "{} local binding count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.recipe_count, dimensions.definition_count,
                "{} recipe count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.recipe_member_count, dimensions.recipe_member_count,
                "{} recipe member count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.rejected_entry_count, dimensions.rejected_entry_count,
                "{} rejected entry count",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.canonical_key_bytes,
                PreparedTextArtifactDeclaredBytes::Exact(dimensions.canonical_key_bytes),
                "{} canonical key bytes",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.identity_heap_payload_bytes,
                PreparedTextArtifactDeclaredBytes::Exact(dimensions.identity_heap_payload_bytes),
                "{} exact identity payload bytes",
                golden.fixture
            );
            assert_eq!(
                prepared.declarations.object_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );
            assert_eq!(
                prepared.declarations.text_mapped_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );
            assert_eq!(
                prepared.declarations.material_mapped_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );
            assert_eq!(
                prepared.declarations.sealed_metadata_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );
            assert_eq!(
                prepared.declarations.retained_requested_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );
            assert_eq!(
                prepared.declarations.transient_build_bytes,
                PreparedTextArtifactDeclaredBytes::UnavailableBeforeObjectInspection
            );

            let product = emit_prepared_artifact_module_product(prepared, &module, &bif_table)
                .unwrap_or_else(|error| panic!("{} prepared emission: {error}", golden.fixture));
            let key_bytes = key.canonical_bytes();
            let manifest_bytes = product.manifest().canonical_bytes();
            let definition_descriptors = format!("{:#?}", product.manifest().definitions());
            let relocations = format!("{:#?}", product.manifest().relocations());

            assert_eq!(
                product.manifest().abi().native_frame().minimum_layout,
                AbiLayout::new(272, 8),
                "{} legacy native-frame ABI",
                golden.fixture
            );

            assert_eq!(key_bytes.len(), golden.key_bytes, "{} key", golden.fixture);
            assert_eq!(
                digest(&key_bytes).to_string(),
                golden.key_sha256,
                "{} key",
                golden.fixture
            );
            assert_eq!(
                product.object().len(),
                golden.object_bytes,
                "{} object",
                golden.fixture
            );
            assert_eq!(
                digest(product.object()).to_string(),
                golden.object_sha256,
                "{} object",
                golden.fixture
            );
            assert_eq!(
                manifest_bytes.len(),
                golden.manifest_bytes,
                "{} manifest",
                golden.fixture
            );
            assert_eq!(
                digest(&manifest_bytes).to_string(),
                golden.manifest_sha256,
                "{} manifest",
                golden.fixture
            );
            assert_eq!(
                product.manifest().definitions().len(),
                golden.definition_descriptor_count,
                "{} definition descriptors",
                golden.fixture
            );
            assert_eq!(
                digest(definition_descriptors.as_bytes()).to_string(),
                golden.definition_descriptor_sha256,
                "{} definition descriptors",
                golden.fixture
            );
            assert_eq!(
                product.manifest().relocations().len(),
                golden.relocation_count,
                "{} relocations",
                golden.fixture
            );
            assert_eq!(
                digest(relocations.as_bytes()).to_string(),
                golden.relocation_sha256,
                "{} relocations",
                golden.fixture
            );
            assert_eq!(
                product.manifest().rejected_entries(),
                golden.rejected_entries,
                "{} rejected entries",
                golden.fixture
            );
        }
    }

    fn assert_object_reservation_error_observation(
        error: ArtifactObjectError,
        expected: TextArtifactObjectReservationObservation,
    ) {
        match (&error, expected.terminal) {
            (
                ArtifactObjectError::DiagnosticObjectLimit { observation },
                TextArtifactObjectReservationTerminal::RejectedByLimit,
            )
            | (
                ArtifactObjectError::DiagnosticObjectAllocation { observation },
                TextArtifactObjectReservationTerminal::AllocationFailed,
            ) => assert_eq!(*observation, expected),
            (
                ArtifactObjectError::DiagnosticObjectProtocol {
                    detail,
                    observation,
                },
                TextArtifactObjectReservationTerminal::ProtocolViolation,
            ) => {
                assert_eq!(*detail, "object writer violated its exact reservation");
                assert_eq!(*observation, expected);
            }
            (actual, terminal) => {
                panic!("unexpected reservation error {actual:?} for {terminal:?}")
            }
        }
        assert_eq!(
            budget_object_failure_observation(&error),
            (
                TextArtifactBudgetFailureStage::ObjectOutputReservation,
                Some(expected),
            )
        );
    }

    #[test]
    fn bounded_object_buffer_reports_pre_reservation_mutations_exactly() {
        let expected = TextArtifactObjectReservationObservation {
            exact_serialized_bytes: None,
            diagnostic_limit_bytes: Some(64),
            allocation_attempted_before_exact_size: true,
            allocation_attempted_after_exact_size: false,
            terminal: TextArtifactObjectReservationTerminal::ProtocolViolation,
        };

        let mut resized = BoundedObjectBuffer::new(Some(64));
        object::write::WritableBuffer::resize(&mut resized, 1);
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut resized, 8),
            Err(())
        );
        assert_object_reservation_error_observation(
            resized.finish(Ok(())).expect_err("resize before reserve"),
            expected,
        );

        let mut written = BoundedObjectBuffer::new(Some(64));
        object::write::WritableBuffer::write_bytes(&mut written, &[1]);
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut written, 8),
            Err(())
        );
        assert_object_reservation_error_observation(
            written.finish(Ok(())).expect_err("write before reserve"),
            expected,
        );
    }

    #[test]
    fn bounded_object_buffer_repeated_reserve_preserves_first_exact_size() {
        for repeated_size in [8, 9] {
            let mut buffer = BoundedObjectBuffer::new(Some(64));
            assert_eq!(
                object::write::WritableBuffer::reserve(&mut buffer, 8),
                Ok(())
            );
            assert_eq!(
                object::write::WritableBuffer::reserve(&mut buffer, repeated_size),
                Err(())
            );

            object::write::WritableBuffer::resize(&mut buffer, 8);
            object::write::WritableBuffer::write_bytes(&mut buffer, &[1]);
            assert_eq!(
                object::write::WritableBuffer::reserve(&mut buffer, 4),
                Err(())
            );
            assert_object_reservation_error_observation(
                buffer.finish(Ok(())).expect_err("repeated reserve"),
                TextArtifactObjectReservationObservation {
                    exact_serialized_bytes: Some(8),
                    diagnostic_limit_bytes: Some(64),
                    allocation_attempted_before_exact_size: false,
                    allocation_attempted_after_exact_size: true,
                    terminal: TextArtifactObjectReservationTerminal::ProtocolViolation,
                },
            );
        }
    }

    #[test]
    fn bounded_object_buffer_rejection_terminals_are_sticky_and_complete() {
        let limit_observation = TextArtifactObjectReservationObservation {
            exact_serialized_bytes: Some(8),
            diagnostic_limit_bytes: Some(7),
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: false,
            terminal: TextArtifactObjectReservationTerminal::RejectedByLimit,
        };
        let mut limited = BoundedObjectBuffer::new(Some(7));
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut limited, 8),
            Err(())
        );
        object::write::WritableBuffer::resize(&mut limited, 8);
        object::write::WritableBuffer::write_bytes(&mut limited, &[1]);
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut limited, 4),
            Err(())
        );
        assert_object_reservation_error_observation(
            limited.finish(Ok(())).expect_err("sticky limit rejection"),
            limit_observation,
        );

        let allocation_observation = TextArtifactObjectReservationObservation {
            exact_serialized_bytes: Some(8),
            diagnostic_limit_bytes: Some(16),
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: true,
            terminal: TextArtifactObjectReservationTerminal::AllocationFailed,
        };
        let mut allocation_failed = BoundedObjectBuffer {
            max_bytes: Some(16),
            bytes: Vec::new(),
            exact_size: Some(8),
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: true,
            terminal: BoundedObjectBufferTerminal::AllocationFailed,
        };
        object::write::WritableBuffer::resize(&mut allocation_failed, 8);
        object::write::WritableBuffer::write_bytes(&mut allocation_failed, &[1]);
        assert_eq!(
            object::write::WritableBuffer::reserve(&mut allocation_failed, 4),
            Err(())
        );
        assert_object_reservation_error_observation(
            allocation_failed
                .finish(Ok(()))
                .expect_err("sticky allocation failure"),
            allocation_observation,
        );
    }

    #[derive(Clone, Copy)]
    struct TextArtifactMapBudgetGolden {
        content_bytes: u64,
        logical_bytes: u64,
        mapped_bytes: u64,
        internal_padding_bytes: u64,
        tail_padding_bytes: u64,
        section_count: u32,
    }

    #[derive(Clone, Copy)]
    struct TextArtifactBudgetGolden {
        fixture: &'static str,
        source_entry_count: u64,
        definition_count: u64,
        rejected_entry_count: u64,
        local_binding_count: u64,
        recipe_member_count: u64,
        identity_heap_payload_bytes: u64,
        object_bytes: u64,
        text: TextArtifactMapBudgetGolden,
        material: Option<TextArtifactMapBudgetGolden>,
        canonical_descriptor_bytes: u64,
        section_inventory_bytes: u64,
        definition_inventory_bytes: u64,
        material_inventory_bytes: u64,
        relocation_inventory_bytes: u64,
        retained_schema_bytes: u64,
        retained_heap_bytes: u64,
        retained_requested_bytes: u64,
        material_payload_bytes: u64,
        relocation_field_bytes: u64,
        p1_build_scratch_peak_bytes: u64,
        p2_seal_scratch_peak_bytes: u64,
        transient_peak_bytes: u64,
    }

    const TEXT_ARTIFACT_BUDGET_GOLDENS: &[TextArtifactBudgetGolden] = &[
        TextArtifactBudgetGolden {
            fixture: "arith",
            source_entry_count: 7,
            definition_count: 5,
            rejected_entry_count: 2,
            local_binding_count: 0,
            recipe_member_count: 0,
            identity_heap_payload_bytes: 1_281,
            object_bytes: 2_392,
            text: TextArtifactMapBudgetGolden {
                content_bytes: 910,
                logical_bytes: 910,
                mapped_bytes: 4_096,
                internal_padding_bytes: 0,
                tail_padding_bytes: 3_186,
                section_count: 5,
            },
            material: None,
            canonical_descriptor_bytes: 668,
            section_inventory_bytes: 240,
            definition_inventory_bytes: 240,
            material_inventory_bytes: 0,
            relocation_inventory_bytes: 0,
            retained_schema_bytes: 992,
            retained_heap_bytes: 2_092,
            retained_requested_bytes: 6_188,
            material_payload_bytes: 0,
            relocation_field_bytes: 0,
            p1_build_scratch_peak_bytes: 1_336,
            p2_seal_scratch_peak_bytes: 1_456,
            transient_peak_bytes: 3_728,
        },
        TextArtifactBudgetGolden {
            fixture: "rec_mutual",
            source_entry_count: 17,
            definition_count: 19,
            rejected_entry_count: 4,
            local_binding_count: 13,
            recipe_member_count: 13,
            identity_heap_payload_bytes: 4_143,
            object_bytes: 23_296,
            text: TextArtifactMapBudgetGolden {
                content_bytes: 18_112,
                logical_bytes: 18_112,
                mapped_bytes: 20_480,
                internal_padding_bytes: 0,
                tail_padding_bytes: 2_368,
                section_count: 19,
            },
            material: None,
            canonical_descriptor_bytes: 1_611,
            section_inventory_bytes: 912,
            definition_inventory_bytes: 912,
            material_inventory_bytes: 0,
            relocation_inventory_bytes: 1_040,
            retained_schema_bytes: 3_376,
            retained_heap_bytes: 5_419,
            retained_requested_bytes: 25_899,
            material_payload_bytes: 0,
            relocation_field_bytes: 52,
            p1_build_scratch_peak_bytes: 5_550,
            p2_seal_scratch_peak_bytes: 3_624,
            transient_peak_bytes: 28_846,
        },
        TextArtifactBudgetGolden {
            fixture: "sieve",
            source_entry_count: 5,
            definition_count: 2,
            rejected_entry_count: 3,
            local_binding_count: 1,
            recipe_member_count: 1,
            identity_heap_payload_bytes: 734,
            object_bytes: 2_040,
            text: TextArtifactMapBudgetGolden {
                content_bytes: 1_008,
                logical_bytes: 1_008,
                mapped_bytes: 4_096,
                internal_padding_bytes: 0,
                tail_padding_bytes: 3_088,
                section_count: 2,
            },
            material: None,
            canonical_descriptor_bytes: 599,
            section_inventory_bytes: 96,
            definition_inventory_bytes: 96,
            material_inventory_bytes: 0,
            relocation_inventory_bytes: 80,
            retained_schema_bytes: 784,
            retained_heap_bytes: 1_815,
            retained_requested_bytes: 5_911,
            material_payload_bytes: 0,
            relocation_field_bytes: 4,
            p1_build_scratch_peak_bytes: 804,
            p2_seal_scratch_peak_bytes: 1_264,
            transient_peak_bytes: 2_844,
        },
        TextArtifactBudgetGolden {
            fixture: "jit_shared_callout_literals",
            source_entry_count: 9,
            definition_count: 5,
            rejected_entry_count: 4,
            local_binding_count: 3,
            recipe_member_count: 2,
            identity_heap_payload_bytes: 1_333,
            object_bytes: 6_440,
            text: TextArtifactMapBudgetGolden {
                content_bytes: 3_294,
                logical_bytes: 3_296,
                mapped_bytes: 4_096,
                internal_padding_bytes: 2,
                tail_padding_bytes: 800,
                section_count: 5,
            },
            material: Some(TextArtifactMapBudgetGolden {
                content_bytes: 254,
                logical_bytes: 254,
                mapped_bytes: 4_096,
                internal_padding_bytes: 0,
                tail_padding_bytes: 3_842,
                section_count: 1,
            }),
            canonical_descriptor_bytes: 1_109,
            section_inventory_bytes: 288,
            definition_inventory_bytes: 240,
            material_inventory_bytes: 320,
            relocation_inventory_bytes: 240,
            retained_schema_bytes: 1_600,
            retained_heap_bytes: 3_141,
            retained_requested_bytes: 11_333,
            material_payload_bytes: 254,
            relocation_field_bytes: 12,
            p1_build_scratch_peak_bytes: 3_064,
            p2_seal_scratch_peak_bytes: 2_360,
            transient_peak_bytes: 9_504,
        },
    ];

    fn assert_budget_map(
        actual: crate::text_artifact_observation::TextArtifactMapBudgetObservation,
        expected: TextArtifactMapBudgetGolden,
        fixture: &str,
    ) {
        assert_eq!(actual.content_bytes, expected.content_bytes, "{fixture}");
        assert_eq!(actual.logical_bytes, expected.logical_bytes, "{fixture}");
        assert_eq!(actual.mapped_bytes, expected.mapped_bytes, "{fixture}");
        assert_eq!(
            actual.internal_padding_bytes, expected.internal_padding_bytes,
            "{fixture}"
        );
        assert_eq!(
            actual.tail_padding_bytes, expected.tail_padding_bytes,
            "{fixture}"
        );
        assert_eq!(actual.section_count, expected.section_count, "{fixture}");
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn text_artifact_budget_observation_matches_exact_goldens_and_conserves_drop() {
        use crate::text_artifact_observation::TextArtifactAccountingObservation;

        let unavailable = TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection;
        let bif_table = BifTable::new();
        for golden in TEXT_ARTIFACT_BUDGET_GOLDENS {
            let module = lowered_fixture_module(golden.fixture, &bif_table);
            let key = persistent_test_key(module.metadata.source_identity);
            let observation = observe_text_artifact_budget(&module, &key, &bif_table, None);
            let repeated = observe_text_artifact_budget(&module, &key, &bif_table, None);
            assert_eq!(observation, repeated, "{} determinism", golden.fixture);
            assert_eq!(
                observation.artifact,
                key.digest(),
                "{} identity",
                golden.fixture
            );
            assert_eq!(observation.terminal, TextArtifactBudgetTerminal::Completed);
            assert_eq!(observation.source_entry_count, golden.source_entry_count);

            let declarations = observation.declarations.expect("completed declarations");
            assert_eq!(declarations.artifact_count, 1);
            assert_eq!(declarations.source_entry_count, golden.source_entry_count);
            assert_eq!(
                declarations.admitted_source_entry_count,
                golden.source_entry_count - golden.rejected_entry_count
            );
            assert_eq!(declarations.definition_count, golden.definition_count);
            assert_eq!(
                declarations.rejected_entry_count,
                golden.rejected_entry_count
            );
            assert_eq!(declarations.local_binding_count, golden.local_binding_count);
            assert_eq!(declarations.recipe_count, golden.definition_count);
            assert_eq!(declarations.recipe_member_count, golden.recipe_member_count);
            assert_eq!(
                declarations.canonical_key_bytes,
                TextArtifactBudgetDeclaredBytes::Exact(328)
            );
            assert_eq!(
                declarations.identity_heap_payload_bytes,
                TextArtifactBudgetDeclaredBytes::Exact(golden.identity_heap_payload_bytes)
            );
            assert_eq!(declarations.object_bytes, unavailable);
            assert_eq!(declarations.text_mapped_bytes, unavailable);
            assert_eq!(declarations.material_mapped_bytes, unavailable);
            assert_eq!(declarations.sealed_metadata_bytes, unavailable);
            assert_eq!(declarations.retained_requested_bytes, unavailable);
            assert_eq!(declarations.transient_build_bytes, unavailable);

            assert_eq!(
                observation.object_reservation,
                Some(TextArtifactObjectReservationObservation {
                    exact_serialized_bytes: Some(golden.object_bytes),
                    diagnostic_limit_bytes: None,
                    allocation_attempted_before_exact_size: false,
                    allocation_attempted_after_exact_size: true,
                    terminal: TextArtifactObjectReservationTerminal::Accepted,
                })
            );
            let actuals = observation.actuals.expect("completed actuals");
            assert_eq!(actuals.object_bytes, golden.object_bytes);
            assert_eq!(actuals.definition_count, golden.definition_count);
            assert_eq!(actuals.material_count == 0, golden.material.is_none());
            assert_eq!(actuals.relocation_count, golden.relocation_field_bytes / 4);
            assert_budget_map(actuals.text, golden.text, golden.fixture);
            assert_eq!(actuals.material.is_some(), golden.material.is_some());
            if let (Some(actual), Some(expected)) = (actuals.material, golden.material) {
                assert_budget_map(actual, expected, golden.fixture);
            }
            let expected_logical = golden.text.logical_bytes
                + golden.material.map_or(0, |material| material.logical_bytes);
            let expected_mapped = golden.text.mapped_bytes
                + golden.material.map_or(0, |material| material.mapped_bytes);
            let expected_content = golden.text.content_bytes
                + golden.material.map_or(0, |material| material.content_bytes);
            assert_eq!(actuals.logical_bytes, expected_logical);
            assert_eq!(actuals.mapped_bytes, expected_mapped);
            assert_eq!(actuals.padding_bytes, expected_mapped - expected_content);
            assert_eq!(
                actuals.metadata.canonical_descriptor_bytes,
                golden.canonical_descriptor_bytes
            );
            assert_eq!(actuals.metadata.canonical_key_bytes, 328);
            assert_eq!(
                actuals.metadata.section_inventory_bytes,
                golden.section_inventory_bytes
            );
            assert_eq!(
                actuals.metadata.definition_inventory_bytes,
                golden.definition_inventory_bytes
            );
            assert_eq!(
                actuals.metadata.material_inventory_bytes,
                golden.material_inventory_bytes
            );
            assert_eq!(
                actuals.metadata.relocation_inventory_bytes,
                golden.relocation_inventory_bytes
            );
            assert_eq!(actuals.metadata.schema_owner_bytes, 512);
            assert_eq!(actuals.metadata.concrete_owner_bytes, 104);
            assert_eq!(
                actuals.metadata.retained_schema_bytes,
                golden.retained_schema_bytes
            );
            assert_eq!(
                actuals.metadata.retained_heap_bytes,
                golden.retained_heap_bytes
            );
            assert_eq!(actuals.metadata.source_map_bytes, 0);
            assert_eq!(actuals.metadata.platform_unwind_bytes, 0);
            assert_eq!(
                actuals.retained_requested_bytes,
                golden.retained_requested_bytes
            );
            assert_eq!(
                actuals.material_payload_bytes,
                golden.material_payload_bytes
            );
            assert_eq!(
                actuals.relocation_field_bytes,
                golden.relocation_field_bytes
            );
            assert_eq!(
                actuals.p1_build_scratch_peak_bytes,
                golden.p1_build_scratch_peak_bytes
            );
            assert_eq!(
                actuals.p2_seal_scratch_peak_bytes,
                golden.p2_seal_scratch_peak_bytes
            );
            assert_eq!(actuals.transient_peak_bytes, golden.transient_peak_bytes);
            assert_eq!(actuals.unavailable_costs, TEXT_ARTIFACT_UNAVAILABLE_COSTS);
            assert_eq!(
                observation.slack,
                Some(TextArtifactBudgetSlack {
                    object_bytes: unavailable,
                    text_mapped_bytes: unavailable,
                    material_mapped_bytes: unavailable,
                    sealed_metadata_bytes: unavailable,
                    retained_requested_bytes: unavailable,
                    transient_build_bytes: unavailable,
                })
            );

            let map_count = if golden.material.is_some() { 2 } else { 1 };
            let relocation_writes = golden.relocation_field_bytes / 4;
            let while_live = TextArtifactAccountingObservation {
                load_attempts: 1,
                build_failures: 0,
                successful_loads: 1,
                drafts_constructed: 1,
                object_bytes_received: golden.object_bytes,
                object_bytes_retired: golden.object_bytes,
                scratch_owners_received: 2,
                scratch_owners_retired: 2,
                maps_created: map_count,
                mapped_bytes_created: expected_mapped,
                relocation_writes,
                final_owner_drops: 0,
                proven_map_drop_completions: 0,
                proven_mapped_bytes_retired: 0,
                unconfirmed_map_reclaims: 0,
                unconfirmed_mapped_bytes: 0,
                contained_dependency_unwinds: 0,
                saturated: false,
            };
            let after_drop = TextArtifactAccountingObservation {
                final_owner_drops: 1,
                proven_map_drop_completions: map_count,
                proven_mapped_bytes_retired: expected_mapped,
                ..while_live
            };
            assert_eq!(observation.accounting_while_live, Some(while_live));
            assert_eq!(observation.accounting_after_drop, Some(after_drop));
            assert!(while_live.load_terminals_conserve());
            assert!(while_live.final_owner_terminals_conserve(1));
            assert!(while_live.map_terminals_conserve(map_count, expected_mapped));
            assert!(after_drop.load_terminals_conserve());
            assert!(after_drop.final_owner_terminals_conserve(0));
            assert!(after_drop.map_terminals_conserve(0, 0));
        }
    }

    #[test]
    fn text_artifact_budget_observation_reports_no_definition_terminal() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("d1c_stub", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let observation = observe_text_artifact_budget(&module, &key, &bif_table, None);

        assert_eq!(observation.artifact, key.digest());
        assert_eq!(observation.source_entry_count, 3);
        assert_eq!(
            observation.terminal,
            TextArtifactBudgetTerminal::NoDefinitions {
                rejected_entry_count: 3,
            }
        );
        assert_eq!(observation.declarations, None);
        assert_eq!(observation.object_reservation, None);
        assert_eq!(observation.actuals, None);
        assert_eq!(observation.accounting_while_live, None);
        assert_eq!(observation.accounting_after_drop, None);
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn text_artifact_budget_object_limit_rejects_before_output_allocation() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let rejected = observe_text_artifact_budget(&module, &key, &bif_table, Some(2_391));
        assert!(matches!(
            rejected.terminal,
            TextArtifactBudgetTerminal::Rejected(ref failure)
                if failure.stage == TextArtifactBudgetFailureStage::ObjectOutputReservation
        ));
        assert_eq!(
            rejected.object_reservation,
            Some(TextArtifactObjectReservationObservation {
                exact_serialized_bytes: Some(2_392),
                diagnostic_limit_bytes: Some(2_391),
                allocation_attempted_before_exact_size: false,
                allocation_attempted_after_exact_size: false,
                terminal: TextArtifactObjectReservationTerminal::RejectedByLimit,
            })
        );
        assert!(rejected.declarations.is_some());
        assert_eq!(rejected.actuals, None);
        assert_eq!(rejected.accounting_after_drop, None);

        let accepted = observe_text_artifact_budget(&module, &key, &bif_table, Some(2_392));
        assert_eq!(accepted.terminal, TextArtifactBudgetTerminal::Completed);
        assert_eq!(
            accepted
                .object_reservation
                .expect("exact-limit reservation")
                .terminal,
            TextArtifactObjectReservationTerminal::Accepted
        );
    }

    #[test]
    fn text_artifact_budget_p1_rejection_is_typed_and_conserves() {
        use crate::text_artifact_observation::TextArtifactAccountingObservation;

        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let mut artifact = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("arithmetic artifact emits")
            .expect("arithmetic artifact has definitions");
        let last = artifact.object.len() - 1;
        artifact.object[last] ^= 1;

        let observation =
            crate::safe_artifact_loader::observe_static_module_artifact_budget(artifact);

        assert!(matches!(
            observation.failure,
            Some(ref failure) if failure.stage == TextArtifactBudgetFailureStage::P1Load
        ));
        assert!(matches!(
            observation.failure_witness,
            Some(
                crate::text_artifact_observation::TextArtifactBudgetFailureWitness::P1Load(
                    crate::text_artifact_observation::TextArtifactP1FailureWitness {
                        object_bytes: 2_392,
                        text: None,
                        material: None,
                        applied_relocation_count: 0,
                    }
                )
            )
        ));
        assert_eq!(observation.actuals, None);
        assert_eq!(observation.accounting_while_live, None);
        let after_drop = TextArtifactAccountingObservation {
            load_attempts: 1,
            build_failures: 1,
            successful_loads: 0,
            drafts_constructed: 0,
            object_bytes_received: 2_392,
            object_bytes_retired: 2_392,
            scratch_owners_received: 1,
            scratch_owners_retired: 1,
            ..TextArtifactAccountingObservation::default()
        };
        assert_eq!(observation.accounting_after_drop, after_drop);
        assert!(after_drop.load_terminals_conserve());
        assert!(after_drop.final_owner_terminals_conserve(0));
        assert!(after_drop.map_terminals_conserve(0, 0));
    }

    fn prepared_fixture_build(fixture: &str, bif_table: &BifTable) -> PreparedTextArtifactBuild {
        let module = lowered_fixture_module(fixture, bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, bif_table)
            .unwrap_or_else(|error| panic!("{fixture} graph: {error}"));
        let consumer = ArtifactConsumerPlan::from_plan(&graph)
            .unwrap_or_else(|error| panic!("{fixture} consumer: {error}"));
        PreparedTextArtifactBuild::try_new(consumer)
            .unwrap_or_else(|error| panic!("{fixture} preparation: {error}"))
    }

    fn assert_prepared_rejection_before_consumer_handoff(
        case: &str,
        prepared: PreparedTextArtifactBuild,
        expected: PreparedTextArtifactBuildError,
    ) {
        let mut consumer_handoffs = 0_u32;
        let result = prepared.into_persistent_consumer().inspect(|_consumer| {
            consumer_handoffs += 1;
        });
        let error = result.unwrap_err();
        assert_eq!(error, expected, "{case}");
        assert_eq!(
            consumer_handoffs, 0,
            "{case} must reject before any emitter can receive a partial consumer"
        );
    }

    #[test]
    fn prepared_artifact_build_rejects_every_corrupted_handoff_before_emission() {
        let bif_table = BifTable::new();

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared.identity.canonical_key[0] ^= 1;
        assert_prepared_rejection_before_consumer_handoff(
            "persistent key",
            prepared,
            PreparedTextArtifactBuildError::PersistentIdentityMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition")
            .symbol
            .push('x');
        assert_prepared_rejection_before_consumer_handoff(
            "symbol",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        let definition = prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition");
        definition.linkage = match definition.linkage {
            ArtifactConsumerLinkage::CatalogEntry => ArtifactConsumerLinkage::InternalBody,
            ArtifactConsumerLinkage::InternalBody => ArtifactConsumerLinkage::CatalogEntry,
        };
        assert_prepared_rejection_before_consumer_handoff(
            "linkage",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        let definition = prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition");
        definition.calling_convention = match definition.calling_convention {
            ArtifactCallConvention::Standard => ArtifactCallConvention::Tail,
            ArtifactCallConvention::Tail => ArtifactCallConvention::Standard,
        };
        assert_prepared_rejection_before_consumer_handoff(
            "calling convention",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition")
            .recipe = ArtifactEmissionRecipe::Ordinary {
            entry_label: u32::MAX,
        };
        assert_prepared_rejection_before_consumer_handoff(
            "recipe",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        let binding = prepared
            .consumer
            .definitions
            .values_mut()
            .find_map(|definition| definition.local_bindings.first_mut())
            .expect("recursive fixture must retain a local binding");
        binding.ordinal = binding.ordinal.checked_add(1).expect("test ordinal");
        assert_prepared_rejection_before_consumer_handoff(
            "local binding ordinal",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        let binding = prepared
            .consumer
            .definitions
            .values_mut()
            .find_map(|definition| definition.local_bindings.first_mut())
            .expect("recursive fixture must retain a local binding");
        binding.target = NativeFunctionIdentity::new(u32::MAX, binding.target.role());
        assert_prepared_rejection_before_consumer_handoff(
            "local binding target",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        assert!(prepared.consumer.rejected_entries.insert(u32::MAX));
        assert_prepared_rejection_before_consumer_handoff(
            "rejected entry inventory",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared.declarations.artifact_count = 2;
        assert_prepared_rejection_before_consumer_handoff(
            "declarations",
            prepared,
            PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "prepared build dimensions",
            },
        );
    }

    #[test]
    fn prepared_artifact_build_preserves_handoff_rejection_order() {
        let bif_table = BifTable::new();

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared.identity.canonical_key[0] ^= 1;
        prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition")
            .symbol
            .push('x');
        prepared.declarations.artifact_count = 2;
        assert_prepared_rejection_before_consumer_handoff(
            "persistent identity precedes closure and declarations",
            prepared,
            PreparedTextArtifactBuildError::PersistentIdentityMismatch,
        );

        let mut prepared = prepared_fixture_build("rec_mutual", &bif_table);
        prepared
            .consumer
            .definitions
            .values_mut()
            .next()
            .expect("fixture definition")
            .symbol
            .push('x');
        prepared.declarations.artifact_count = 2;
        assert_prepared_rejection_before_consumer_handoff(
            "consumer closure precedes declarations",
            prepared,
            PreparedTextArtifactBuildError::ConsumerClosureMismatch,
        );
    }

    #[test]
    fn prepared_artifact_build_declarations_fail_closed_before_emission() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("arithmetic fixture must plan");
        let mut consumer =
            ArtifactConsumerPlan::from_plan(&graph).expect("arithmetic consumer must close");
        consumer.definitions.clear();

        let mut emission_calls = 0_u32;
        let result = PreparedTextArtifactBuild::try_new(consumer).and_then(|prepared| {
            emission_calls += 1;
            emit_prepared_artifact_module_product(prepared, &module, &bif_table).map_err(|error| {
                match error {
                    ArtifactObjectError::Preparation(error) => error,
                    other => panic!("unexpected object error after preparation: {other}"),
                }
            })
        });
        assert_eq!(
            result,
            Err(PreparedTextArtifactBuildError::InvalidDeclaration {
                dimension: "definition count",
            })
        );
        assert_eq!(
            emission_calls, 0,
            "a failed declaration must not hand a partial plan to the emitter"
        );

        assert_eq!(
            prepared_declared_product(u64::MAX, 2, "test product"),
            Err(PreparedTextArtifactBuildError::DeclarationOverflow {
                dimension: "test product",
            })
        );
        assert_eq!(
            prepared_declared_sum([u64::MAX, 1], "test sum"),
            Err(PreparedTextArtifactBuildError::DeclarationOverflow {
                dimension: "test sum",
            })
        );
    }

    fn artifact_test_module() -> ObjectModule {
        let builder = ObjectBuilder::new(
            diagnostic_isa().expect("test target ISA"),
            "artifact-inspection-test",
            default_libcall_names(),
        ).expect("test object builder");
        ObjectModule::new(builder)
    }

    fn empty_bound_artifact_function(
        arena: &ArtifactModuleBindingArena,
        identity: NativeFunctionIdentity,
    ) -> Function {
        let bound = &arena.definitions[&identity];
        Function::with_name_signature(
            UserFuncName::user(0, bound.func_id.as_u32()),
            bound.signature.clone(),
        )
    }

    #[test]
    fn artifact_binding_arena_resolves_local_ids_and_accepts_only_bound_clif_imports() {
        let module = fused_pair_module();
        let artifact = ArtifactKeyDigest::new([0x45; 32]);
        let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [4, 2]);
        let projection = ArtifactConsumerPlan::from_plan(&graph).expect("fused graph must project");
        let mut backend = artifact_test_module();
        let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
            .expect("closed projection must bind");

        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::FusedBody);
        let entry = NativeFunctionIdentity::new(4, NativeFunctionRole::FusedEntry);
        let body_id = arena.definitions[&body].func_id;
        let entry_binding = &arena.definitions[&entry];
        assert_eq!(entry_binding.local_bindings, [(0, body, body_id)]);
        assert_eq!(
            backend.declarations().get_function_decl(body_id).linkage,
            Linkage::Local
        );
        assert_eq!(
            backend
                .declarations()
                .get_function_decl(entry_binding.func_id)
                .linkage,
            Linkage::Export
        );

        let mut function = empty_bound_artifact_function(&arena, entry);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let frame = builder.block_params(block)[0];
        let code_ctx = builder.block_params(block)[1];
        let body_ref = backend.declare_func_in_func(body_id, builder.func);
        let call = builder.ins().call(body_ref, &[frame, code_ctx]);
        let status = builder.inst_results(call)[0];
        builder.ins().return_(&[status]);
        builder.finalize();

        arena
            .validate_completed_clif(entry, &function)
            .expect("the wrapper's one declared local edge is closed");

        let rogue_signature = main_sig(&backend, None);
        let rogue = backend
            .declare_function(
                "rogue_object_import",
                Linkage::Preemptible,
                &rogue_signature,
            )
            .expect("rogue declaration");
        let mut rogue_function = empty_bound_artifact_function(&arena, entry);
        backend.declare_func_in_func(rogue, &mut rogue_function);
        assert!(matches!(
            arena.validate_completed_clif(entry, &rogue_function),
            Err(ArtifactConsumerError::UnknownFunctionImport {
                definition,
                function_index,
            }) if definition == entry && function_index == rogue.as_u32()
        ));
    }

    #[test]
    fn artifact_import_validation_rejects_libcalls_and_foreign_namespaces() {
        let module = s3d_graph_module();
        let artifact = ArtifactKeyDigest::new([0x46; 32]);
        let graph = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);
        let projection =
            ArtifactConsumerPlan::from_plan(&graph).expect("ordinary graph must project");
        let mut backend = artifact_test_module();
        let arena = ArtifactModuleBindingArena::declare(&mut backend, &projection)
            .expect("ordinary graph must bind");
        let leaf = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);

        let mut libcall_function = empty_bound_artifact_function(&arena, leaf);
        let signature = libcall_function.import_signature(main_sig(&backend, None));
        libcall_function.import_function(cranelift_codegen::ir::ExtFuncData {
            name: ExternalName::LibCall(LibCall::Memcpy),
            signature,
            colocated: false,
            patchable: false,
        });
        assert!(matches!(
            arena.validate_completed_clif(leaf, &libcall_function),
            Err(ArtifactConsumerError::UnsupportedLibCall {
                definition,
                libcall: LibCall::Memcpy,
            }) if definition == leaf
        ));

        let mut foreign_function = empty_bound_artifact_function(&arena, leaf);
        let name = foreign_function
            .declare_imported_user_function(cranelift_codegen::ir::UserExternalName::new(7, 11));
        let signature = foreign_function.import_signature(main_sig(&backend, None));
        foreign_function.import_function(cranelift_codegen::ir::ExtFuncData {
            name: ExternalName::user(name),
            signature,
            colocated: false,
            patchable: false,
        });
        assert!(matches!(
            arena.validate_completed_clif(leaf, &foreign_function),
            Err(ArtifactConsumerError::UnsupportedUserNamespace {
                definition,
                namespace: 7,
                index: 11,
            }) if definition == leaf
        ));
    }

    #[test]
    fn complete_arith_module_object_is_exact_pic_elf_and_byte_deterministic() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
        assert!(plan.definitions.len() > 1);
        assert!(plan.definitions.values().all(|definition| {
            matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
        }));

        let backend = baseline_object_module(&key).expect("baseline object backend");
        assert!(backend.isa().flags().is_pic());
        assert!(backend.isa().flags().preserve_frame_pointers());
        assert!(!backend.isa().flags().unwind_info());
        assert!(!backend.isa().flags().use_colocated_libcalls());
        assert_eq!(backend.isa().flags().opt_level(), settings::OptLevel::Speed);

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("complete arithmetic module must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated complete arithmetic module must emit");
        assert_eq!(first, second);
        assert_eq!(first.manifest.artifact(), key.digest());
        assert_eq!(first.manifest.key(), &key);
        assert_eq!(
            first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>(),
            plan.definitions.keys().copied().collect::<Vec<_>>()
        );
        assert_eq!(
            first.manifest.rejected_entries(),
            graph.rejected_entries.iter().copied().collect::<Vec<_>>()
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("manifest must bind the finished object exactly");

        let file = object::File::parse(first.object.as_slice()).expect("emitted ELF must parse");
        assert_eq!(file.format(), object::BinaryFormat::Elf);
        assert_eq!(file.architecture(), object::Architecture::X86_64);
        assert!(file.is_little_endian());
        assert!(file.is_64());
        assert_eq!(file.kind(), object::ObjectKind::Relocatable);
        for definition in plan.definitions.values() {
            let symbol = file
                .symbol_by_name(&definition.symbol)
                .expect("every planned artifact symbol");
            assert!(symbol.is_definition());
            assert_eq!(symbol.kind(), SymbolKind::Text);
            assert_eq!(symbol.scope(), SymbolScope::Dynamic);
        }
        assert!(
            file.sections()
                .filter(|section| section.kind() == SectionKind::Text)
                .any(|section| section.name() == Ok(".text.subsection")),
            "per-function object policy must retain a dedicated text subsection"
        );
    }

    #[test]
    fn real_mutual_recursion_product_records_exact_local_relocations() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("rec_mutual", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mutual-recursion fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("mutual-recursion plan must project");
        assert!(
            plan.definitions
                .values()
                .any(|definition| !definition.local_bindings.is_empty()),
            "the real recursive fixture must retain a local native edge"
        );

        let product = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("material-free recursive fixture must produce one closed artifact");
        assert!(!product.manifest.relocations().is_empty());
        for definition in product.manifest.definitions() {
            assert!(definition.code_size() > 0);
            assert!(definition.materials().is_empty());
            assert_eq!(
                definition.local_contexts(),
                plan.definitions[&definition.identity()]
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect::<Vec<_>>()
            );
        }
        let file = object::File::parse(product.object.as_slice()).expect("product ELF must parse");
        for relocation in product.manifest.relocations() {
            let source_definition = product
                .manifest
                .definitions()
                .iter()
                .find(|definition| definition.identity() == relocation.source())
                .expect("relocation source definition");
            assert!(
                source_definition
                    .local_contexts()
                    .contains(&relocation.target()),
                "actual relocation must target a declared context binding"
            );
            let source_name =
                ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.source())
                    .linker_name();
            let source = file
                .symbol_by_name(&source_name)
                .expect("relocation source symbol");
            let section = file
                .section_by_index(source.section_index().expect("source text section"))
                .expect("source section must exist");
            let section_offset = source
                .address()
                .checked_add(relocation.offset())
                .expect("definition-relative relocation offset must fit");
            assert!(relocation.offset() < source.size());
            let (_, object_relocation) = section
                .relocations()
                .find(|(offset, _)| *offset == section_offset)
                .expect("manifest offset must resolve within the source definition");
            let RelocationTarget::Symbol(target_index) = object_relocation.target() else {
                panic!("reviewed relocation must target a symbol");
            };
            let target = file
                .symbol_by_index(target_index)
                .expect("relocation target symbol");
            let expected_target =
                ArtifactFunctionSymbol::new(product.manifest.artifact(), relocation.target())
                    .linker_name();
            assert_eq!(target.name(), Ok(expected_target.as_str()));
        }
        product
            .manifest
            .validate_object(&product.object)
            .expect("manifest must retain exact recursive object identity");
    }

    #[test]
    fn recursive_artifact_lattice_flush_order_is_deterministic() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("rec_mutual", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mutual-recursion fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("recursive plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("first recursive artifact emission");
        for iteration in 0..16 {
            let repeated = emit_artifact_module_product(&plan, &module, &bif_table)
                .expect("repeated recursive artifact emission");
            assert_eq!(first, repeated, "recursive emission {iteration}");
        }
    }

    #[test]
    fn fused_tail_artifact_raw_lattice_label_order_is_deterministic() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_tailchain", &bif_table);
        let ping = portable_function_named(&module, "ping", 2);
        let mut members =
            recursion_scc(&module, ping, &bif_table).expect("tailchain recursion SCC");
        members.sort_by_key(|member| member.func_ir.entry.0);
        assert!(fused_tail_cycle_admitted(&module, &members));
        let selected = members
            .iter()
            .position(|member| member.func_ir.entry.0 == ping.entry.0)
            .expect("ping is a fused-tail member");
        let (instrs, _, _) = fused_tail_body_inputs(&module, &members, selected);
        let raw_labels = raw_lattice_labels_for_fixture(&instrs);
        assert!(
            raw_labels.len() >= 2,
            "the real fused-tail fixture must exercise multiple raw lattice labels"
        );

        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("fused-tail fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("fused-tail plan must project exactly");
        let definition = &plan.definitions
            [&NativeFunctionIdentity::new(ping.entry.0, NativeFunctionRole::FusedTail)];
        assert!(matches!(
            definition.recipe,
            ArtifactEmissionRecipe::FusedTail { .. }
        ));
        assert_repeated_exact_artifact(&plan, &module, &bif_table, "raw-lattice-label");
    }

    #[test]
    fn fused_tail_artifact_block_param_order_is_deterministic() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_tailchain", &bif_table);
        let ping = portable_function_named(&module, "ping", 2);
        let mut members =
            recursion_scc(&module, ping, &bif_table).expect("tailchain recursion SCC");
        members.sort_by_key(|member| member.func_ir.entry.0);
        assert!(fused_tail_cycle_admitted(&module, &members));
        assert_eq!(
            members.len(),
            2,
            "fused-tail member map must have two entries"
        );
        let selected = members
            .iter()
            .position(|member| member.func_ir.entry.0 == ping.entry.0)
            .expect("ping is a fused-tail member");
        let (instrs, _, _) = fused_tail_body_inputs(&module, &members, selected);
        assert!(
            raw_lattice_labels_for_fixture(&instrs).len() >= 2,
            "the real fused-tail body must exercise multiple raw lattice labels"
        );
        assert!(
            members
                .iter()
                .all(|member| instrs.iter().any(|instruction| {
                    matches!(instruction, Instruction::Label { n }
                if *n == member.func_ir.entry.0)
                }))
        );

        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("fused-tail fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("fused-tail plan must project exactly");
        let definition = &plan.definitions
            [&NativeFunctionIdentity::new(ping.entry.0, NativeFunctionRole::FusedTail)];
        let ArtifactEmissionRecipe::FusedTail {
            members: planned,
            selected_entry,
        } = &definition.recipe
        else {
            panic!("jit_tailchain:ping/2 must retain the fused-tail recipe");
        };
        assert_eq!(*selected_entry, ping.entry.0);
        assert_eq!(
            planned,
            &members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect::<Vec<_>>()
        );
        assert_repeated_exact_artifact(&plan, &module, &bif_table, "fused-tail");
    }

    #[test]
    fn portable_image_literal_is_retained_as_a_private_artifact_coordinate() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("bignum_literal", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("literal fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("literal plan must project exactly");

        let product = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("portable image artifact emission succeeds");
        let kinds: Vec<_> = product
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .map(|material| material.kind())
            .collect();
        assert!(kinds.contains(&ArtifactMaterialKind::ModuleValueCoordinate));
    }

    #[test]
    fn foreign_portable_image_coordinate_is_rejected_before_artifact_publication() {
        let left = lowered_fixture_module("bignum_literal", &BifTable::new());
        let right = lowered_fixture_module("bignum_literal", &BifTable::new());
        let foreign = right
            .literal_image
            .indices()
            .next()
            .expect("foreign fixture has a portable image entry");
        let mut materials = MaterializationStore::default();
        materials.pin_module_value(ModuleValue::Image(foreign));

        assert!(matches!(
            materials.serialize_artifact_materials(&left),
            Err((
                0,
                ArtifactMaterialEncodingError::ForeignModuleValueCoordinate
            ))
        ));
    }

    #[test]
    fn real_operand_encodings_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("mixed material fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("mixed material plan must project");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("operand-bearing product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated operand-bearing product must emit");
        assert_eq!(first, second);

        let kinds = first
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .map(|material| material.kind())
            .collect::<Vec<_>>();
        assert!(kinds.contains(&ArtifactMaterialKind::OperandEncoding));
        assert!(
            kinds.iter().all(|kind| matches!(
                kind,
                ArtifactMaterialKind::LiteralEtf
                    | ArtifactMaterialKind::ModuleValueCoordinate
                    | ArtifactMaterialKind::OperandEncoding
            )),
            "the real fixture must exercise only represented material families"
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("operand product object identity");
    }

    #[test]
    fn real_bit_syntax_materials_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("bin_match", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("bit-syntax fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("bit-syntax plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("bit-syntax product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated bit-syntax product must emit");
        assert_eq!(first, second);
        assert!(
            first
                .manifest
                .definitions()
                .iter()
                .flat_map(|definition| definition.materials())
                .any(|material| material.kind() == ArtifactMaterialKind::BitSyntaxCommands)
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("bit-syntax product object identity");
    }

    #[test]
    fn production_static_emission_seam_returns_one_exact_product() {
        let bif_table = BifTable::new();
        let list_to_tuple = bif_table
            .lookup("erlang", "list_to_tuple", 1)
            .expect("the active production table registers erlang:list_to_tuple/1");
        let module = lowered_fixture_module("list_to_tuple_selected", &bif_table);
        assert!(module.instructions.iter().any(|instruction| {
            let Instruction::CallExt { arity, dest } = instruction else {
                return false;
            };
            *arity == 1
                && dest.arity == 1
                && dest.bif_ref() == Some(list_to_tuple)
                && module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "list_to_tuple")
        }));
        let fixture_key = persistent_test_key(module.metadata.source_identity);
        let key = static_artifact_key(
            module.metadata.source_identity,
            fixture_key.dimensions().runtime.clone(),
        )
        .expect("raw fixture admits the production static key");
        assert_eq!(key.dimensions().compiler.version, cranelift_object::VERSION);
        assert_eq!(
            key.dimensions().schemas.manifest(),
            ARTIFACT_MANIFEST_ENCODING_VERSION
        );

        let first = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("production static emission")
            .expect("selected-BIF fixture has admitted definitions");
        let second = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("repeated production static emission")
            .expect("selected-BIF fixture has admitted definitions");
        assert_eq!(first, second);
        first
            .manifest()
            .validate_object(first.object())
            .expect("public product halves must retain exact identity");

        let (object, manifest) = second.into_parts();
        assert_eq!(manifest.object().byte_len(), object.len() as u64);
        manifest
            .validate_object(&object)
            .expect("consuming the product preserves its exact contract");

        let foreign_source = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("foreign real fixture must parse")
            .source_identity;
        let foreign_key = persistent_test_key(foreign_source);
        let error = emit_static_module_artifact(&module, &foreign_key, &bif_table)
            .expect_err("a key for different raw BEAM bytes must fail closed");
        assert!(
            error
                .to_string()
                .contains("artifact key BEAM identity does not match"),
            "public error must preserve the exact source mismatch: {error}"
        );
    }

    #[test]
    fn offline_aot_projection_accounts_for_mixed_real_module_entries() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("jit_shared_callout_literals", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let projection = project_static_module_aot(&module, &key, &bif_table)
            .expect("mixed fixture must project");
        assert_eq!(projection.module(), "jit_shared_callout_literals");
        assert_eq!(projection.raw_beam(), key.beam());
        assert_eq!(projection.artifact(), key.digest());
        assert_eq!(projection.source_entries().len(), module.functions.len());
        assert!(
            projection
                .source_entries()
                .windows(2)
                .all(|pair| pair[0].entry_label() < pair[1].entry_label())
        );
        assert!(
            projection
                .source_entries()
                .iter()
                .all(|entry| match entry.admission() {
                    StaticSourceEntryAdmission::Admitted(identity) => {
                        identity.entry_label() == entry.entry_label()
                    }
                    StaticSourceEntryAdmission::Rejected(_) => true,
                })
        );
        assert!(projection.object_identity().is_some());
        assert!(
            projection
                .source_entries()
                .iter()
                .any(|entry| matches!(entry.admission(), StaticSourceEntryAdmission::Admitted(_)))
        );
        assert!(
            projection
                .source_entries()
                .iter()
                .any(|entry| matches!(entry.admission(), StaticSourceEntryAdmission::Rejected(_)))
        );

        let mut projected_rejections = projection
            .source_entries()
            .iter()
            .filter_map(|entry| match entry.admission() {
                StaticSourceEntryAdmission::Rejected(_) => Some(entry.entry_label()),
                StaticSourceEntryAdmission::Admitted(_) => None,
            })
            .collect::<Vec<_>>();
        projected_rejections.sort_unstable();
        let artifact = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("mixed fixture artifact emission")
            .expect("mixed fixture has admitted definitions");
        assert_eq!(projected_rejections, artifact.manifest().rejected_entries());
    }

    #[test]
    fn offline_aot_projection_admits_exact_counters_add_tail_window() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("subsys_counters", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let function = portable_function_named(&module, "add_loop", 2);
        let projection = project_static_module_aot(&module, &key, &bif_table)
            .expect("counter fixture must project");
        let entry = projection
            .source_entries()
            .iter()
            .find(|entry| entry.function() == "add_loop" && entry.arity() == 2)
            .expect("projection accounts for add_loop/2");
        let StaticSourceEntryAdmission::Admitted(identity) = entry.admission() else {
            panic!("add_loop/2 must use exact recursive native lowering");
        };
        assert_eq!(identity.entry_label(), function.entry.0);
        assert_eq!(identity.role(), NativeFunctionRole::Entry);
        assert!(projection.definitions().iter().any(|definition| {
            definition.identity()
                == NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry)
        }));
        let artifact = emit_static_module_artifact(&module, &key, &bif_table)
            .expect("counter fixture artifact emission")
            .expect("counter fixture has admitted native definitions");
        assert!(artifact.manifest().definitions().iter().any(|definition| {
            definition.identity() == *identity && definition.entry_ordinal().is_some()
        }));
    }

    #[test]
    fn offline_aot_projection_reports_recursive_object_shape_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("rec_mutual", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);

        let first = project_static_module_aot(&module, &key, &bif_table)
            .expect("recursive fixture must project");
        let second = project_static_module_aot(&module, &key, &bif_table)
            .expect("repeated recursive projection must succeed");
        assert_eq!(first, second);
        assert!(first.object_identity().is_some());
        assert!(!first.definitions().is_empty());
        let bodies = first
            .definitions()
            .iter()
            .filter_map(|definition| {
                assert!(definition.code_size() > 0);
                assert!(definition.materials().is_empty());
                match definition.identity().role() {
                    NativeFunctionRole::FusedBody => {
                        assert_eq!(definition.catalog_ordinal(), None);
                        assert!(definition.local_contexts().is_empty());
                        Some(definition.identity())
                    }
                    NativeFunctionRole::FusedEntry => {
                        assert!(definition.catalog_ordinal().is_some());
                        assert_eq!(definition.local_contexts().len(), 1);
                        None
                    }
                    role => panic!("unexpected rec_mutual definition role {role:?}"),
                }
            })
            .collect::<BTreeSet<_>>();
        assert!(!bodies.is_empty());
        let entry_count = first
            .definitions()
            .len()
            .checked_sub(bodies.len())
            .expect("fused bodies are a definition subset");
        assert_eq!(first.relocations().len(), entry_count);
        for relocation in first.relocations() {
            let source = first
                .definitions()
                .iter()
                .find(|definition| definition.identity() == relocation.source())
                .expect("every relocation source is projected");
            assert_eq!(source.identity().role(), NativeFunctionRole::FusedEntry);
            assert_eq!(source.local_contexts(), [relocation.target()]);
            assert!(bodies.contains(&relocation.target()));
            assert!(relocation.offset() < source.code_size());
        }
    }

    #[test]
    fn real_select_cases_are_embedded_and_manifested_deterministically() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("select_arity_test", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
            .expect("select-case fixture must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("select-case plan must project exactly");

        let first = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("select-case product must emit");
        let second = emit_artifact_module_product(&plan, &module, &bif_table)
            .expect("repeated select-case product must emit");
        assert_eq!(first, second);

        let kinds = first
            .manifest
            .definitions()
            .iter()
            .flat_map(|definition| definition.materials())
            .map(|material| material.kind())
            .collect::<Vec<_>>();
        assert!(kinds.contains(&ArtifactMaterialKind::SelectCases));
        assert!(
            kinds.iter().all(|kind| matches!(
                kind,
                ArtifactMaterialKind::LiteralEtf | ArtifactMaterialKind::SelectCases
            )),
            "the real fixture must exercise only represented material families"
        );
        first
            .manifest
            .validate_object(&first.object)
            .expect("select-case product object identity");
    }

    #[test]
    fn complete_product_emission_consumes_every_canonical_recipe_shape() {
        let bif_table = BifTable::new();
        let cases = vec![
            ("ordinary local graph", s3d_graph_module(), vec![2, 4]),
            (
                "single-member fused call",
                recursion_callout_module(),
                vec![2, 4],
            ),
            (
                "shared fused body and wrappers",
                fused_pair_module(),
                vec![2, 4],
            ),
            (
                "fused tail bodies",
                tail_cycle_module("artifact_object_fused_tail", &[2, 4]),
                vec![2, 4],
            ),
            (
                "tail bodies and wrappers",
                tail_cycle_module("artifact_object_tail_wrappers", &[2, 4, 6]),
                vec![2, 4, 6],
            ),
            (
                "ordinary recursion bodies",
                non_fused_non_tail_cycle_module(),
                vec![2, 4],
            ),
        ];
        let mut recipes = BTreeSet::new();
        let mut loaded_roles = BTreeSet::new();

        for (name, module, roots) in cases {
            let (plan, first) = emit_test_artifact_graph(&module, roots.clone(), &bif_table);
            let (_, second) = emit_test_artifact_graph(&module, roots, &bif_table);
            for definition in plan.definitions.values() {
                recipes.insert(match definition.recipe {
                    ArtifactEmissionRecipe::Ordinary { .. } => "ordinary",
                    ArtifactEmissionRecipe::ListFilterRemNeZero { .. } => "list-filter",
                    ArtifactEmissionRecipe::RecursionBody { .. } => "recursion",
                    ArtifactEmissionRecipe::TailEntryWrapper { .. } => "tail-wrapper",
                    ArtifactEmissionRecipe::FusedCall { .. } => "fused-call",
                    ArtifactEmissionRecipe::FusedSharedBody { .. } => "fused-body",
                    ArtifactEmissionRecipe::FusedEntryWrapper { .. } => "fused-wrapper",
                    ArtifactEmissionRecipe::FusedTail { .. } => "fused-tail",
                });
            }
            assert_eq!(first, second, "{name} object determinism");
            assert_eq!(
                first
                    .manifest
                    .definitions()
                    .iter()
                    .map(|definition| definition.identity())
                    .collect::<Vec<_>>(),
                plan.definitions.keys().copied().collect::<Vec<_>>(),
                "{name} complete definition inventory"
            );
            for definition in first.manifest.definitions() {
                let expected_contexts = plan.definitions[&definition.identity()]
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect::<Vec<_>>();
                assert!(
                    definition.local_contexts() == expected_contexts,
                    "{name} must preserve the complete dense context inventory"
                );
            }
            let inspected = inspect_artifact_module_object(&first.object, &plan, &BTreeMap::new())
                .expect("finished object must pass exact inspection");
            assert_eq!(
                first.manifest.relocations(),
                inspected.relocations,
                "{name} manifest must record every actual ELF relocation exactly"
            );
            let expected_roles = first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity().role())
                .collect::<Vec<_>>();
            let actual_roles =
                crate::safe_artifact_loader::load_test_artifact_roles(first.clone(), name);
            assert_eq!(
                actual_roles, expected_roles,
                "{name} loader must retain the ObjectModule role inventory"
            );
            loaded_roles.extend(actual_roles);
            for relocation in first.manifest.relocations() {
                let source = first
                    .manifest
                    .definitions()
                    .iter()
                    .find(|definition| definition.identity() == relocation.source())
                    .expect("relocation source definition");
                assert!(
                    source.local_contexts().contains(&relocation.target()),
                    "{name} actual relocation must target a declared context binding"
                );
            }
        }

        let sieve = lowered_fixture_module("sieve", &bif_table);
        let key = persistent_test_key(sieve.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&sieve, &key, &bif_table).expect("sieve must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("sieve plan must project exactly");
        let first = emit_artifact_module_product(&plan, &sieve, &bif_table)
            .expect("complete sieve object must emit");
        let second = emit_artifact_module_product(&plan, &sieve, &bif_table)
            .expect("repeated complete sieve object must emit");
        assert_eq!(first, second);
        assert_eq!(
            first
                .manifest
                .definitions()
                .iter()
                .map(|definition| definition.identity())
                .collect::<Vec<_>>(),
            plan.definitions.keys().copied().collect::<Vec<_>>()
        );
        for definition in plan.definitions.values() {
            if matches!(
                definition.recipe,
                ArtifactEmissionRecipe::ListFilterRemNeZero { .. }
            ) {
                recipes.insert("list-filter");
            }
        }

        assert_eq!(
            recipes,
            BTreeSet::from([
                "ordinary",
                "list-filter",
                "recursion",
                "tail-wrapper",
                "fused-call",
                "fused-body",
                "fused-wrapper",
                "fused-tail",
            ])
        );
        assert_eq!(
            loaded_roles,
            BTreeSet::from([
                NativeFunctionRole::Entry,
                NativeFunctionRole::TailBody,
                NativeFunctionRole::TailEntry,
                NativeFunctionRole::FusedCall,
                NativeFunctionRole::FusedBody,
                NativeFunctionRole::FusedEntry,
                NativeFunctionRole::FusedTail,
            ]),
            "the private loader must exercise every admitted definition role"
        );
    }

    #[test]
    fn finished_object_rejects_a_defined_but_unbound_local_relocation() {
        let bif_table = BifTable::new();
        let module = fused_pair_module();
        let (mut plan, object) = emit_test_artifact_graph(&module, [2, 4], &bif_table);
        assert!(
            plan.definitions
                .values()
                .any(|definition| !definition.local_bindings.is_empty())
        );
        for definition in plan.definitions.values_mut() {
            definition.local_bindings.clear();
        }

        assert!(matches!(
            inspect_artifact_module_object(&object.object, &plan, &BTreeMap::new()),
            Err(ArtifactObjectError::UnboundLocalRelocation { .. })
        ));
    }

    #[test]
    fn artifact_module_object_rejects_every_unaccepted_target_dimension_before_codegen() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let accepted_key = persistent_test_key(module.metadata.source_identity);
        let changed_targets = [
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.triple = "aarch64-unknown-linux-gnu".to_owned();
                (target, ArtifactDimensionKind::TargetTriple)
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.object_format = ObjectFormat::MachO;
                (target, ArtifactDimensionKind::TargetObjectFormat)
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.endianness = Endianness::Big;
                (target, ArtifactDimensionKind::TargetEndianness)
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.pointer_width = 32;
                (target, ArtifactDimensionKind::TargetPointerWidth)
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.cpu_profile = CpuProfile::Native {
                    cpu_name: "test-cpu".to_owned(),
                };
                (target, ArtifactDimensionKind::TargetCpuProfile)
            },
            {
                let mut target = TargetSpec::baseline_x86_64_linux();
                target.isa_flags = BTreeMap::from([("has_sse3".to_owned(), "true".to_owned())]);
                (target, ArtifactDimensionKind::TargetIsaFlags)
            },
        ];
        let mut digests = BTreeSet::from([accepted_key.digest()]);

        for (target, expected) in changed_targets {
            let key = persistent_test_key_for_target(module.metadata.source_identity, target);
            assert!(
                digests.insert(key.digest()),
                "each exact target dimension must produce a distinct persistent identity"
            );
            let graph = ArtifactModulePlan::new(&module, &key, &bif_table)
                .expect("arith must plan exactly");
            let plan =
                ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
            match emit_artifact_module_product(&plan, &module, &bif_table) {
                Err(ArtifactObjectError::DimensionMismatch { kind }) => {
                    assert_eq!(kind, expected);
                }
                result => panic!("object adapter must reject {expected:?}: {result:?}"),
            }
            let error = emit_static_module_artifact(&module, &key, &bif_table)
                .expect_err("the public production seam must reject an unaccepted target");
            assert!(matches!(
                error.inner,
                StaticArtifactEmissionErrorInner::Object(
                    ArtifactObjectError::DimensionMismatch { kind }
                ) if kind == expected
            ));
        }
    }

    #[test]
    fn production_seams_revalidate_a_publicly_constructed_closed_schema() {
        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let current = persistent_test_key(module.metadata.source_identity);
        let mut dimensions = current.dimensions().clone();
        let schemas = dimensions.schemas;
        dimensions.schemas = ArtifactSchemaVersions::new(
            schemas.manifest(),
            schemas.lowering() + 1,
            schemas.helper(),
            schemas.dispatch(),
            schemas.admission(),
            schemas.deopt(),
            schemas.continuation(),
            schemas.cost(),
        );
        let key = PersistentArtifactKey::try_new(module.metadata.source_identity, dimensions)
            .expect("public key construction remains a value boundary");

        let error = emit_static_module_artifact(&module, &key, &bif_table)
            .expect_err("production emission must revalidate the closed current schema");
        assert!(matches!(
            error.inner,
            StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
                kind: ArtifactDimensionKind::LoweringSchema,
            })
        ));

        let error = project_static_module_aot(&module, &key, &bif_table)
            .expect_err("production projection must revalidate the closed current schema");
        assert!(matches!(
            error.inner,
            StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
                kind: ArtifactDimensionKind::LoweringSchema,
            })
        ));

        let mut no_definitions = lowered_fixture_module("arith", &bif_table);
        no_definitions.functions.clear();
        let error = emit_static_module_artifact(&no_definitions, &key, &bif_table)
            .expect_err("an empty plan must not bypass closed-schema validation");
        assert!(matches!(
            error.inner,
            StaticArtifactEmissionErrorInner::Object(ArtifactObjectError::DimensionMismatch {
                kind: ArtifactDimensionKind::LoweringSchema,
            })
        ));
    }

    #[test]
    fn persistent_object_entry_rejects_a_digest_only_test_plan() {
        let bif_table = BifTable::new();
        let module = s3d_graph_module();
        let graph = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x77; 32]),
            &bif_table,
            [2, 4],
        );
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("test graph must project exactly");

        assert!(matches!(
            emit_artifact_module_product(&plan, &module, &bif_table),
            Err(ArtifactObjectError::NonPersistentPlan)
        ));
    }

    #[test]
    fn final_object_inspection_rejects_machine_import_relocations() {
        use cranelift_module::Linkage as ClLink;

        let bif_table = BifTable::new();
        let module = lowered_fixture_module("arith", &bif_table);
        let key = persistent_test_key(module.metadata.source_identity);
        let graph =
            ArtifactModulePlan::new(&module, &key, &bif_table).expect("arith must plan exactly");
        let plan =
            ArtifactConsumerPlan::from_plan(&graph).expect("arith plan must project exactly");
        let definition = plan
            .definitions
            .values()
            .find(|definition| {
                matches!(definition.recipe, ArtifactEmissionRecipe::Ordinary { .. })
                    && definition.local_bindings.is_empty()
            })
            .expect("arith must contain an ordinary leaf");

        let mut backend = baseline_object_module(&key).expect("baseline object backend");
        let signature = main_sig(&backend, None);
        let imported = backend
            .declare_function("forbidden_machine_import", ClLink::Import, &signature)
            .expect("test import");
        let function_id = backend
            .declare_function(&definition.symbol, Linkage::Export, &signature)
            .expect("test definition");
        let mut context = Context::new();
        context.func =
            Function::with_name_signature(UserFuncName::user(0, function_id.as_u32()), signature);
        let imported_ref = backend.declare_func_in_func(imported, &mut context.func);
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let arguments = builder.block_params(block).to_vec();
        let call = builder.ins().call(imported_ref, &arguments);
        let status = builder.inst_results(call)[0];
        builder.ins().return_(&[status]);
        builder.finalize();
        backend
            .define_function(function_id, &mut context)
            .expect("test definition must compile");
        let bytes = backend.finish().emit().expect("test object");

        let file = object::File::parse(bytes.as_slice()).expect("test object must parse");
        let import_index = file
            .symbol_by_name("forbidden_machine_import")
            .expect("test import symbol")
            .index();
        assert!(
            file.sections().any(|section| {
                section.relocations().any(|(_, relocation)| {
                    relocation.target() == RelocationTarget::Symbol(import_index)
                })
            }),
            "the final machine object must contain the import relocation under test"
        );
        assert!(matches!(
            inspect_artifact_module_object(&bytes, &plan, &BTreeMap::new()),
            Err(ArtifactObjectError::UndefinedSymbol { symbol })
                if symbol == "forbidden_machine_import"
        ));
    }

    #[test]
    fn artifact_plan_closes_recursion_callout_with_resolved_catalog_identity() {
        let module = recursion_callout_module();
        let artifact = ArtifactKeyDigest::new([0x24; 32]);
        let plan = ArtifactModulePlan::from_roots(&module, artifact, &BifTable::new(), [2, 4]);

        assert!(plan.rejected_entries.is_empty());
        let callout = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
        let loop_entry = plan
            .definitions
            .values()
            .find(|definition| definition.identity.entry_label() == 2 && definition.catalog_entry)
            .expect("recursion loop must have one canonical catalog entry");
        assert_eq!(loop_entry.local_contexts, [callout]);
        assert_eq!(
            plan.definitions
                .keys()
                .filter(|identity| identity.entry_label() == 4)
                .count(),
            1,
            "the nonmember callout is one closed per-module definition"
        );
        assert!(plan.definitions[&callout].catalog_entry);
        assert_eq!(
            plan.definitions[&callout].recipe,
            ArtifactEmissionRecipe::Ordinary { entry_label: 4 }
        );
        assert_eq!(
            loop_entry.recipe,
            ArtifactEmissionRecipe::FusedCall {
                members: vec![2],
                selected_entry: 2,
            }
        );
    }

    #[test]
    fn artifact_plan_rejects_a_non_single_shot_recursion_callout() {
        let module = recursion_with_yielding_callout_module();
        let plan = ArtifactModulePlan::from_roots(
            &module,
            ArtifactKeyDigest::new([0x25; 32]),
            &BifTable::new(),
            [2, 4],
        );

        assert!(plan.rejected_entries.contains(&2));
        let rejection = &plan.rejection_provenance[&2];
        assert_eq!(rejection.phase(), NativeRejectionPhase::Planning);
        assert_eq!(rejection.reason(), NativeRejectionReason::UnsupportedShape);
        assert_eq!(rejection.dependency_entry_label(), Some(4));
        assert!(
            !plan
                .definitions
                .keys()
                .any(|identity| identity.entry_label() == 2)
        );
    }

    #[test]
    fn artifact_recipes_cover_non_fused_and_fused_tail_cycles() {
        let artifact = ArtifactKeyDigest::new([0x67; 32]);
        let bif_table = BifTable::new();

        let fused_tail = ArtifactModulePlan::from_roots(
            &tail_cycle_module("artifact_fused_tail", &[2, 4]),
            artifact,
            &bif_table,
            [4, 2],
        );
        assert!(fused_tail.rejected_entries.is_empty());
        assert_eq!(fused_tail.definitions.len(), 2);
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::FusedTail);
            assert_eq!(
                fused_tail.definitions[&identity].recipe,
                ArtifactEmissionRecipe::FusedTail {
                    members: vec![2, 4],
                    selected_entry: entry,
                }
            );
        }

        let tail = ArtifactModulePlan::from_roots(
            &tail_cycle_module("artifact_tail_wrappers", &[2, 4, 6]),
            artifact,
            &bif_table,
            [6, 2, 4],
        );
        assert!(tail.rejected_entries.is_empty());
        assert_eq!(tail.definitions.len(), 6);
        for entry in [2, 4, 6] {
            let body = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailBody);
            let wrapper = NativeFunctionIdentity::new(entry, NativeFunctionRole::TailEntry);
            assert_eq!(
                tail.definitions[&body].recipe,
                ArtifactEmissionRecipe::RecursionBody {
                    members: vec![2, 4, 6],
                    selected_entry: entry,
                    calling_convention: ArtifactCallConvention::Tail,
                }
            );
            assert_eq!(
                tail.definitions[&wrapper].recipe,
                ArtifactEmissionRecipe::TailEntryWrapper { body }
            );
        }

        let non_fused = ArtifactModulePlan::from_roots(
            &non_fused_non_tail_cycle_module(),
            artifact,
            &bif_table,
            [4, 2],
        );
        assert!(non_fused.rejected_entries.is_empty());
        assert_eq!(non_fused.definitions.len(), 2);
        for entry in [2, 4] {
            let identity = NativeFunctionIdentity::new(entry, NativeFunctionRole::Entry);
            assert_eq!(
                non_fused.definitions[&identity].recipe,
                ArtifactEmissionRecipe::RecursionBody {
                    members: vec![2, 4],
                    selected_entry: entry,
                    calling_convention: ArtifactCallConvention::Standard,
                }
            );
        }
    }

    #[cfg(feature = "unsafe-jit")]
    fn constant_module(module_name: &str, function_name: &str, value: i64) -> DreamModule {
        let (atom_image, [module_name, function_name]) =
            portable_atom_image([module_name, function_name]);
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_name,
                function: function_name,
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Literal(lit(value)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        offsets.insert(Label(1), 0);
        offsets.insert(Label(2), 2);
        DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(2),
            }],
            instructions,
            offsets,
        )
    }

    #[cfg(feature = "unsafe-jit")]
    fn ext_tail_caller_module(
        module_name: &str,
        function_name: &str,
        target_module: &str,
        target_function: &str,
    ) -> DreamModule {
        let (atom_image, [module_name, function_name, target_module, target_function]) =
            portable_atom_image([module_name, function_name, target_module, target_function]);
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: module_name,
                function: function_name,
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::CallExtOnly {
                arity: 0,
                dest: dreamvm_ir::ExtFunc {
                    module: target_module,
                    function: target_function,
                    arity: 0,
                    bif_slot: None,
                },
            },
        ];
        let mut offsets = dreamvm_ir::LabelOffsets::new();
        offsets.insert(Label(1), 0);
        offsets.insert(Label(2), 2);
        DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(2),
            }],
            instructions,
            offsets,
        )
    }

    #[cfg(feature = "unsafe-jit")]
    static ABI_ENTRY_OBSERVATIONS: AtomicU32 = AtomicU32::new(0);

    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    unsafe extern "C" fn observe_native_entry_abi(
        frame: *mut NativeFrame,
        code: *const CodeCtx,
    ) -> u64 {
        // SAFETY: this probe is invoked only by `execute_jit_in_epoch`, which
        // constructed the frame and supplied a binding-validated code context
        // with both allocations live for the native call.
        let frame = unsafe { &*frame.cast::<JitFrame>() };
        // SAFETY: same live entry contract as above.
        let code = unsafe { &*code.cast::<JitCodeCtx>() };
        let mut observations = 0;
        if frame
            .header
            .check(AbiRequirement {
                kind: AbiKind::NATIVE_FRAME,
                minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                minimum_layout: AbiLayout::of::<JitFrame>(),
            })
            .is_ok()
            && code
                .header
                .check(AbiRequirement {
                    kind: AbiKind::CODE_CTX,
                    minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                    minimum_layout: AbiLayout::of::<JitCodeCtx>(),
                })
                .is_ok()
        {
            observations |= 1;
        }
        if !frame.bif_table.is_null()
            && !frame.module.is_null()
            && !frame.call_stack.is_null()
            && !frame.unwind.is_null()
        {
            observations |= 2;
        }
        if frame.entry_label == 77 && frame.cont_len == 4 {
            // SAFETY: `cont_stack[..cont_len]` is initialized by the resume seam.
            let stack = unsafe { std::slice::from_raw_parts(frame.cont_stack, frame.cont_len) };
            if stack == [11, 22, 33, 44] {
                observations |= 4;
            }
        }
        if frame.legacy_abi12_reserved_0 == 0 && frame.legacy_abi12_reserved_1 == 0 {
            observations |= 8;
        }
        ABI_ENTRY_OBSERVATIONS.store(observations, Ordering::Relaxed);
        u64::from(JITFRAME_OK)
    }

    #[test]
    fn jit_scc_and_fused_roles_are_distinct_inside_one_batch_namespace() {
        let namespace = JitSymbolNamespace::fresh();
        let entry = 17;
        let roles = [
            NativeFunctionRole::Entry,
            NativeFunctionRole::TailBody,
            NativeFunctionRole::TailEntry,
            NativeFunctionRole::FusedCall,
            NativeFunctionRole::FusedBody,
            NativeFunctionRole::FusedEntry,
            NativeFunctionRole::FusedTail,
        ];
        let names: HashSet<_> = roles
            .into_iter()
            .map(|role| namespace.function_name(NativeFunctionIdentity::new(entry, role)))
            .collect();

        assert_eq!(names.len(), roles.len());
    }

    #[test]
    fn fused_body_artifact_identity_is_independent_of_scc_member_order() {
        let (_image, [member_name]) = portable_atom_image(["member"]);
        let member = |entry_label: u32| SccMember {
            func_ir: FunctionIr {
                name: member_name,
                arity: 0,
                entry: Label(entry_label),
            },
            y_depth: Vec::new(),
            cache_guarded_x_operands: false,
        };

        let requested_head_first = [member(23), member(7), member(41)];
        let different_head_first = [member(41), member(23), member(7)];
        let first_identity = canonical_fused_body_identity(&requested_head_first);
        let second_identity = canonical_fused_body_identity(&different_head_first);

        assert_eq!(first_identity, second_identity);
        assert_eq!(first_identity.entry_label(), 7);
        let artifact = ArtifactKeyDigest::new([0x5a; 32]);
        assert_eq!(
            ArtifactFunctionSymbol::new(artifact, first_identity).linker_name(),
            ArtifactFunctionSymbol::new(artifact, second_identity).linker_name()
        );
    }

    fn static_append_ext(module: &DreamModule) -> dreamvm_ir::ExtFunc {
        let bif_table = BifTable::new();
        let mut ext = dreamvm_ir::ExtFunc::new(
            module
                .atom_image
                .locus_of(&"erlang".parse().expect("valid atom"))
                .expect("erlang belongs to append image"),
            module
                .atom_image
                .locus_of(&"++".parse().expect("valid atom"))
                .expect("++ belongs to append image"),
            2,
        );
        if let Some(bif_ref) = bif_table.lookup("erlang", "++", 2) {
            ext.set_bif_ref(bif_ref);
        }
        ext
    }

    fn append_nil_window_instrs(
        module: &DreamModule,
        extra_after_restore: Vec<Instruction>,
    ) -> Vec<Instruction> {
        let mut instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(nil_lit()),
                dst: Register::X(1),
            },
            Instruction::CallExt {
                arity: 2,
                dest: static_append_ext(module),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
        ];
        instrs.extend(extra_after_restore);
        instrs.push(Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        });
        instrs
    }

    fn append_nil_frame_window_instrs(module: &DreamModule, tail_label: u32) -> Vec<Instruction> {
        vec![
            Instruction::Label { n: 2 },
            Instruction::Allocate {
                stack_need: 1,
                live: 2,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: Operand::Literal(nil_lit()),
                dst: Register::X(1),
            },
            Instruction::CallExt {
                arity: 2,
                dest: static_append_ext(module),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::CallOnly {
                label: Label(tail_label),
                arity: 2,
            },
        ]
    }

    #[test]
    fn append_nil_rhs_window_is_cacheable_when_source_is_invariant() {
        let (image, [name, _, _]) = portable_atom_image(["append_window", "erlang", "++"]);
        let module = DreamModule::with_defaults(
            image,
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = append_nil_window_instrs(&module, Vec::new());
        let window = static_append_nil_rhs_window(&module, &instrs, 1)
            .expect("append nil window should match");

        assert_eq!(window.src_x, 1);
        assert!(
            window.cacheable,
            "source X register is only clobbered inside the skipped append window"
        );
    }

    #[test]
    fn append_nil_rhs_window_rejects_cache_when_source_is_written_later() {
        let (image, [name, _, _, _]) =
            portable_atom_image(["append_window", "erlang", "++", "changed"]);
        let module = DreamModule::with_defaults(
            image,
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = append_nil_window_instrs(
            &module,
            vec![Instruction::Move {
                src: Operand::Literal(atom_lit(&module.atom_image, "changed")),
                dst: Register::X(1),
            }],
        );
        let window = static_append_nil_rhs_window(&module, &instrs, 1)
            .expect("append nil window should match");

        assert!(
            !window.cacheable,
            "a source write outside the skipped window must keep validation uncached"
        );
    }

    #[test]
    fn append_nil_rhs_frame_window_matches_self_tail_save_restore() {
        let (image, [name, _, _]) = portable_atom_image(["append_frame", "erlang", "++"]);
        let module = DreamModule::with_defaults(
            image,
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = append_nil_frame_window_instrs(&module, 2);
        let window = static_append_nil_rhs_frame_window(&module, &instrs, 1, 2, 2)
            .expect("self-tail append frame window should match");

        assert_eq!(window.append_src_x, 1);
        assert_eq!(window.end, 9);
    }

    #[test]
    fn append_nil_rhs_frame_window_requires_self_tail_backedge() {
        let (image, [name, _, _]) = portable_atom_image(["append_frame", "erlang", "++"]);
        let module = DreamModule::with_defaults(
            image,
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = append_nil_frame_window_instrs(&module, 99);

        assert!(
            static_append_nil_rhs_frame_window(&module, &instrs, 1, 2, 2).is_none(),
            "frame elision is only valid for the self-tail loop backedge"
        );
    }

    #[test]
    fn raw_ext_fixnum_summary_detects_simple_add_leaf() {
        let bif_table = BifTable::new();
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Register(Register::X(0)),
            },
            Instruction::IsInteger {
                fail: Label(1),
                src: Operand::Register(Register::X(1)),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "+"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];

        let raw = summarize_ext_raw_fixnum(&instrs, &bif_table)
            .expect("simple add leaf should get a raw ext summary");

        assert!(matches!(raw.op, IntFastOp::Add));
        assert_eq!(raw.a_x, 0);
        assert_eq!(raw.b_x, 1);
        assert_eq!(raw.dst_x, 0);
        // One reduction, the `Return`: the two `is_integer` guards and the
        // `GcBif2` are not call boundaries and charge nothing.
        assert_eq!(raw.reduction_cost, 1);
    }

    #[test]
    fn lattice_eligible_allows_nonfixnum_base_case_exit_write() {
        let bif_table = BifTable::new();
        let (image, [module_name, _]) = portable_atom_image(["lattice_exit", "done"]);
        let module = DreamModule::with_defaults(
            image,
            module_name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsLt {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(1)),
            },
            Instruction::Move {
                src: Operand::Literal(atom_lit(&module.atom_image, "done")),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(1)),
                dst: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "+"),
                a: Operand::Register(Register::X(1)),
                b: Operand::Literal(lit(1)),
                dst: Register::X(1),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
            "an exit-only non-fixnum accumulator write must not poison the \
             recursive backedge"
        );
    }

    #[test]
    fn lattice_eligible_rejects_nonfixnum_accumulator_write_reaching_backedge() {
        let bif_table = BifTable::new();
        let (image, [module_name, _]) = portable_atom_image(["lattice_backedge", "done"]);
        let module = DreamModule::with_defaults(
            image,
            module_name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::IsLt {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(1)),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::Move {
                src: Operand::Literal(atom_lit(&module.atom_image, "done")),
                dst: Register::X(1),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(1)),
                dst: Register::X(0),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            !lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
            "a non-fixnum accumulator value that can reach the self-tail \
             backedge must keep the lattice inactive"
        );
    }

    #[test]
    fn lattice_eligible_rejects_call_clobbered_accumulator_at_backedge() {
        let bif_table = BifTable::new();
        let module = empty_test_module("lattice_call");
        let instrs = vec![
            Instruction::Label { n: 2 },
            Instruction::Call {
                label: Label(100),
                arity: 1,
            },
            // Rewrite X0 after the call, but leave X1 as whatever the callee
            // may have put in the shared X bank. The backedge must reject the
            // lattice because not every accumulator is known fixnum anymore.
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: test_bif(&bif_table, "-"),
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(lit(1)),
                dst: Register::X(0),
            },
            Instruction::CallOnly {
                label: Label(2),
                arity: 2,
            },
        ];

        assert!(
            !lattice_eligible_for(&module, &instrs, 2, 2, &bif_table),
            "a native non-tail call must invalidate accumulator facts for the \
             shared X bank unless every accumulator is rewritten before the \
             self-tail backedge"
        );
    }

    #[test]
    fn cache_key_is_stable_for_one_exact_activated_identity() {
        let (image, [module_name, function_name]) = portable_atom_image(["my_mod", "my_func"]);
        let module = DreamModule::with_defaults(
            image,
            module_name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let owner = activate_test_module(module);
        let function = activated_function(&owner, function_name);

        let key_a = cache_key(owner.module(), &function, 2);
        let key_b = cache_key(owner.module(), &function, 2);

        assert_eq!(key_a, key_b);

        let mut map: HashMap<CacheKey, &'static str> = HashMap::new();
        map.insert(cache_key(owner.module(), &function, 2), "compiled");
        assert_eq!(
            map.get(&cache_key(owner.module(), &function, 2)).copied(),
            Some("compiled"),
            "one activated identity must hit the same cache entry"
        );
        assert!(
            !map.contains_key(&cache_key(owner.module(), &function, 3)),
            "different arity must not collide"
        );
    }

    /// The same `{function, arity}` in two different modules must produce
    /// distinct cache keys: a compiled body or interpreter-only mark from one
    /// module must never satisfy a lookup for a different module.
    #[test]
    fn cache_key_distinguishes_modules() {
        let (image_a, [mod_a, func_a]) = portable_atom_image(["mod_a", "foo"]);
        let (image_b, [mod_b, func_b]) = portable_atom_image(["mod_b", "foo"]);
        let module_a = DreamModule::with_defaults(
            image_a,
            mod_a,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let module_b = DreamModule::with_defaults(
            image_b,
            mod_b,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let owner_a = activate_test_module(module_a);
        let owner_b = activate_test_module(module_b);
        let func_a = activated_function(&owner_a, func_a);
        let func_b = activated_function(&owner_b, func_b);

        assert_ne!(
            cache_key(owner_a.module(), &func_a, 1),
            cache_key(owner_b.module(), &func_b, 1),
            "same function/arity in different modules must not collide"
        );
    }

    /// Different atom names must not share a cache entry even if their packed
    /// representations happen to collide (index and generation are the same).
    #[test]
    fn cache_key_distinguishes_different_atoms() {
        let (image, [module_locus, foo_locus, bar_locus]) =
            portable_atom_image(["m", "foo", "bar"]);
        let module = DreamModule::with_defaults(
            image,
            module_locus,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let owner = activate_test_module(module);
        let idx_foo = activated_function(&owner, foo_locus);
        let idx_bar = activated_function(&owner, bar_locus);

        assert_ne!(
            cache_key(owner.module(), &idx_foo, 1),
            cache_key(owner.module(), &idx_bar, 1),
            "different atoms must produce different cache keys"
        );
    }

    #[test]
    fn cache_key_distinguishes_synthetic_generations_but_preserves_one_owner() {
        let first = activate_test_module(empty_test_module("synthetic_generation_target"));
        let second = activate_test_module(empty_test_module("synthetic_generation_target"));
        let function_atom = "version".parse::<Atom>().expect("valid function atom");
        let function = AtomTable::default()
            .intern(function_atom.as_str())
            .expect("test function atom activates");

        assert_eq!(
            cache_key(first.module(), &function, 0),
            cache_key(first.module(), &function, 0)
        );
        assert_ne!(
            cache_key(first.module(), &function, 0),
            cache_key(second.module(), &function, 0)
        );
    }

    #[test]
    fn raw_beam_cache_identity_is_exact_and_same_bytes_are_reusable() {
        let atoms = AtomTable::default();
        let bif = BifTable::new();
        let lower_fixture = |name| {
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                .unwrap_or_else(|error| panic!("parse {name}: {error}"));
            lower(&repr, &bif).unwrap_or_else(|error| panic!("lower {name}: {error}"))
        };

        let first = lower_fixture("delete_reload_target");
        let same_bytes = lower_fixture("delete_reload_target");
        let changed = lower_fixture("delete_reload_target_v2");
        let version = atoms.intern("version").expect("intern version");

        assert_eq!(
            cache_key(&first, &version, 0),
            cache_key(&same_bytes, &version, 0),
            "independent module objects lowered from identical complete raw bytes may share code",
        );
        assert_ne!(
            cache_key(&first, &version, 0),
            cache_key(&changed, &version, 0),
            "different complete raw BEAM inputs must not share native code",
        );
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn static_publication_accepts_only_the_exact_current_raw_generation() {
        let bif = BifTable::new();
        let lower_fixture = |name| {
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                .unwrap_or_else(|error| panic!("parse {name}: {error}"));
            lower(&repr, &bif).unwrap_or_else(|error| panic!("lower {name}: {error}"))
        };
        let retained = lower_fixture("delete_reload_target");
        let same_generation = lower_fixture("delete_reload_target");
        let replacement = lower_fixture("delete_reload_target_v2");

        assert!(
            static_module_matches_current(&retained, Some(&same_generation)),
            "independent lowering of the exact committed bytes remains admissible"
        );
        assert!(
            !static_module_matches_current(&retained, Some(&replacement)),
            "an old artifact must not publish after a replacement commits"
        );
        assert!(
            !static_module_matches_current(&retained, None),
            "a staged first-load candidate has no committed current generation"
        );
        assert!(
            !static_module_is_current(&retained, None),
            "standalone calls cannot substitute for code-server commitment"
        );
    }

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_TEST_UNWINDS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_OLD_GENERATION_ATTEMPTS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    static RETAINED_CONCURRENT_ATTEMPTS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_unwind_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_TEST_UNWINDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_UNWIND as u64
    }

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_old_generation_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_OLD_GENERATION_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_OK as u64
    }

    #[cfg(feature = "unsafe-jit")]
    unsafe extern "C" fn retained_concurrent_entry(
        _frame: *mut NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        RETAINED_CONCURRENT_ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        JITFRAME_OK as u64
    }

    /// S3d TRANSITIVE PURITY GATE (the ratified soundness invariant): a region
    /// only forms if EVERY function in the native-call/inline tree is pure
    /// (JIT-able Tier-1 ops only). An impure op ANYWHERE -- even two callees deep
    /// -- must reject the whole region so it stays interpreter-only, because
    /// S3d's deopt re-run-from-outermost would re-execute (re-send / re-mutate)
    /// an impure op. `region_inlinable` is the gate; with an unbounded budget it
    /// is also the S3d "native-callable" check, so this pins that the recursive
    /// `unsupported_name` walk catches a `Send` buried in a transitive callee.
    #[test]
    fn region_gate_rejects_a_transitively_impure_callee() {
        use dreamvm_ir::LabelOffsets;

        let (image, [m, head, mid, bad]) = portable_atom_image(["puretree", "head", "mid", "bad"]);

        // head/0 -> Call mid/0 -> Call bad/0 -> Send (impure, two levels deep).
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m,
                function: head,
                arity: 0,
            },
            Instruction::Label { n: 2 }, // head entry
            Instruction::Call {
                arity: 0,
                label: Label(4),
            },
            Instruction::Return,
            Instruction::Label { n: 3 },
            Instruction::FuncInfo {
                module: m,
                function: mid,
                arity: 0,
            },
            Instruction::Label { n: 4 }, // mid entry
            Instruction::Call {
                arity: 0,
                label: Label(6),
            },
            Instruction::Return,
            Instruction::Label { n: 5 },
            Instruction::FuncInfo {
                module: m,
                function: bad,
                arity: 0,
            },
            Instruction::Label { n: 6 }, // bad entry
            Instruction::Send,           // <-- the impure op the gate must catch
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            image,
            m,
            vec![
                FunctionIr {
                    name: head,
                    arity: 0,
                    entry: Label(2),
                },
                FunctionIr {
                    name: mid,
                    arity: 0,
                    entry: Label(4),
                },
                FunctionIr {
                    name: bad,
                    arity: 0,
                    entry: Label(6),
                },
            ],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head_ir = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head_ir);
        let mut stack = vec![(head_ir.name, head_ir.arity)];
        // Unbounded budget == the S3d "native-callable" check (a native callee
        // may be any size, but must be pure + acyclic transitively).
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        let res = region_inlinable(
            &module,
            &label_map,
            &module.instructions[s..e],
            &mut stack,
            &mut budget,
            &no_native,
            true,
            false,
            &BifTable::new(),
        );
        assert_eq!(
            res,
            Err("Send"),
            "a Send two callees deep must reject the WHOLE region (transitive purity)"
        );

        // Sanity: the SAME tree without the impure op forms cleanly (proves the
        // rejection is caused by the impurity, not a structural walk bug).
        let mut instrs_ok = module.instructions.clone();
        // Replace the `Send` (index of bad's entry + 1) with a no-op Line.
        let bad_send_ip = *module.label_offsets.get(&Label(6)).expect("bad entry") + 1;
        assert!(matches!(instrs_ok[bad_send_ip], Instruction::Send));
        instrs_ok[bad_send_ip] = Instruction::Line { index: 0 };
        let module_ok = DreamModule::with_defaults(
            module.atom_image.clone(),
            module.name,
            module.functions.clone(),
            instrs_ok,
            module.label_offsets.clone(),
        );
        let label_map_ok: HashMap<u32, &FunctionIr> =
            module_ok.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head_ok = &module_ok.functions[0];
        let (s2, e2) = function_instruction_range(&module_ok, head_ok);
        let mut stack2 = vec![(head_ok.name, head_ok.arity)];
        let mut budget2 = usize::MAX;
        assert_eq!(
            region_inlinable(
                &module_ok,
                &label_map_ok,
                &module_ok.instructions[s2..e2],
                &mut stack2,
                &mut budget2,
                &no_native,
                true,
                false,
                &BifTable::new(),
            ),
            Ok(()),
            "the impurity-free tree must form (the gate rejects impurity, not structure)"
        );
    }

    /// A process-dictionary BIF (`erlang:get/1`) is served by the interpreter's
    /// pdict intercept, which reads the live process pdict. The JIT's
    /// `shim_bif1` has only a `BifTable` handle (no process), so it would reach
    /// the misroute stub and raise `error:dream_pdict_misroute`. The admission
    /// gate must therefore reject any region containing a pdict BIF so it stays
    /// interpreter-only. Regression: before the gate, an escript boot under
    /// `unsafe-jit` emitted `dream_pdict_misroute` for `erlang:get/1` compiled
    /// into an otherwise JIT-shaped leaf.
    #[test]
    fn region_gate_rejects_a_pdict_bif() {
        use dreamvm_ir::{LabelOffsets, Operand, Register};

        let bif_table = BifTable::new();
        let get1 = bif_table
            .lookup("erlang", "get", 1)
            .expect("erlang:get/1 is a registered BIF");

        let (image, [m, f]) = portable_atom_image(["pdictleaf", "lookup"]);

        // lookup/1: X0 = erlang:get(X0); return. A leaf (no Call), Tier-1 shaped
        // except the Bif1 targets a pdict BIF -- the gate must reject it.
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m,
                function: f,
                arity: 1,
            },
            Instruction::Label { n: 2 }, // entry
            Instruction::Bif1 {
                fail: Label(0),
                bif: get1,
                a: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            image,
            m,
            vec![FunctionIr {
                name: f,
                arity: 1,
                entry: Label(2),
            }],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head);
        let mut stack = vec![(head.name, head.arity)];
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        assert_eq!(
            region_inlinable(
                &module,
                &label_map,
                &module.instructions[s..e],
                &mut stack,
                &mut budget,
                &no_native,
                true,
                false,
                &bif_table,
            ),
            Err("Bif1-pdict"),
            "a leaf calling erlang:get/1 must stay interpreter-only (pdict intercept)"
        );
    }

    /// `Trim` renumbers Y registers in the interpreter (`op_trim` lowers
    /// `y_top` by N so old Y(N..) becomes new Y(0..)), but the JIT used to
    /// lower it as a NO-OP -- so a region that trims and then touches a Y
    /// register read the WRONG slot natively (silent value divergence, a
    /// BEAM-compat violation). The admission gate must reject any trimming
    /// region so it stays interpreter-only. Regression for the latent leaf
    /// mismatch found during the recursion-unwind Y-depth work (2026-07-02).
    #[test]
    fn region_gate_rejects_a_trimming_region() {
        use dreamvm_ir::{LabelOffsets, Operand, Register};

        let (image, [m, f]) = portable_atom_image(["trimleaf", "shifty"]);

        // shifty/1: allocate 2; Y1=X0; Y0=X0; trim 1; X0=Y0; deallocate 1;
        // return. Interp: after `trim 1`, Y0 IS the old Y1 -- the no-op JIT
        // lowering would read the old Y0 instead.
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m,
                function: f,
                arity: 1,
            },
            Instruction::Label { n: 2 }, // entry
            Instruction::Allocate {
                stack_need: 2,
                live: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(1),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::Trim {
                words: 1,
                remaining: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ];
        let mut offsets = LabelOffsets::new();
        for (i, ins) in instrs.iter().enumerate() {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            image,
            m,
            vec![FunctionIr {
                name: f,
                arity: 1,
                entry: Label(2),
            }],
            instrs,
            offsets,
        );

        let label_map: HashMap<u32, &FunctionIr> =
            module.functions.iter().map(|f| (f.entry.0, f)).collect();
        let head = &module.functions[0];
        let (s, e) = function_instruction_range(&module, head);
        let mut stack = vec![(head.name, head.arity)];
        let mut budget = usize::MAX;
        let no_native = HashSet::new();
        assert_eq!(
            region_inlinable(
                &module,
                &label_map,
                &module.instructions[s..e],
                &mut stack,
                &mut budget,
                &no_native,
                true,
                false,
                &BifTable::new(),
            ),
            Err("Trim-y-renumber"),
            "a trimming region must stay interpreter-only (Y renumbering unmodelled)"
        );
    }

}
