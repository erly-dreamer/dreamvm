//! Immutable historical ABI and object-lowering observations.
//!
//! These records contain values only. They construct no live compiler, runtime
//! binding, generated entry, or process-wide observation registry.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;

use cranelift_codegen::ir::{Function, InstructionData, Opcode, Value, ValueDef};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{
    BeamSourceIdentity, CompilerExecutionBindingError, CompilerExecutionIr, ExecutionStatepoint,
    SyntheticModuleGeneration,
};
use dreamvm_native_code::{
    AbiLayout, NativeDiagnosticProduct, NativeExitKind, NativeFunctionIdentity,
    NativeGuardDisposition, NativeGuardKind, NativeHelper, NativeSemanticDecision, NativeSourceId,
    NativeSourceLocation, NativeSourceSite, SyntheticSourceKind,
};
use dreamvm_term::AtomIndex;

/// Exact runtime source and function identity for one compile request.
///
/// Raw modules use their complete BEAM digest. Synthetic modules additionally
/// retain the process-local generation discriminator used by the JIT cache.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JitCompileSourceIdentity {
    source: BeamSourceIdentity,
    synthetic_generation: Option<SyntheticModuleGeneration>,
    module: AtomIndex,
    function: AtomIndex,
    arity: u32,
    entry_label: Option<u32>,
}

impl JitCompileSourceIdentity {
    fn from_request(owner: &ActivatedExecutionModule, function: &AtomIndex, arity: u32) -> Self {
        let module = owner.module();
        let source = module.metadata.source_identity;
        let synthetic_generation = match source {
            BeamSourceIdentity::RawBeam(_) => None,
            BeamSourceIdentity::Synthetic => Some(module.metadata.synthetic_generation),
        };
        let entry_label = module
            .functions
            .iter()
            .find(|candidate| {
                candidate.arity == arity
                    && owner
                        .atom(candidate.name)
                        .is_some_and(|name| name == function)
            })
            .map(|candidate| candidate.entry.0);
        Self {
            source,
            synthetic_generation,
            module: owner
                .atom(module.name)
                .expect("activated module covers its portable module name")
                .clone(),
            function: function.clone(),
            arity,
            entry_label,
        }
    }

    /// Return the raw-BEAM or synthetic source class.
    pub const fn source(&self) -> BeamSourceIdentity {
        self.source
    }

    /// Return the process-local synthetic generation, when the source is
    /// synthetic.
    pub const fn synthetic_generation(&self) -> Option<SyntheticModuleGeneration> {
        self.synthetic_generation
    }

    /// Return the requested module atom.
    pub fn module(&self) -> &AtomIndex {
        &self.module
    }

    /// Return the requested function atom.
    pub fn function(&self) -> &AtomIndex {
        &self.function
    }

    /// Return the requested arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Return the source entry label, or `None` when the request did not name a
    /// function present in the module.
    pub const fn entry_label(&self) -> Option<u32> {
        self.entry_label
    }

    fn sort_key(&self) -> String {
        format!(
            "{:?}:{:?}:{}:{}/{}:{:?}",
            self.source,
            self.synthetic_generation,
            self.module.atom().as_str(),
            self.function.atom().as_str(),
            self.arity,
            self.entry_label,
        )
    }
}

/// Per-source compile and emitted-text evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitCompileSourceSnapshot {
    /// Exact requested source generation and function.
    pub identity: JitCompileSourceIdentity,
    /// Synchronous compiler jobs started for this request.
    pub jobs_started: u64,
    /// Jobs which returned a compiled entry.
    pub jobs_succeeded: u64,
    /// Jobs rejected because the current lowering does not support the region.
    pub unsupported_jobs: u64,
    /// Jobs whose requested function was absent.
    pub missing_function_jobs: u64,
    /// Jobs rejected while binding portable identity or material coordinates.
    pub binding_failure_jobs: u64,
    /// Jobs rejected by definition, finalization, or a poisoned backend.
    pub backend_failure_jobs: u64,
    /// Observed diagnostic jobs whose evidence could not be represented.
    pub diagnostic_failure_jobs: u64,
    /// Cranelift definitions emitted while serving these jobs.
    pub emitted_definitions: u64,
    /// Exact completed machine-code buffer bytes for those definitions.
    pub emitted_text_bytes: u64,
    /// Distinct scheduler-local compilers which started this request.
    pub scheduler_compilers: u64,
    /// Distinct direct, non-scheduler compilers which started this request.
    pub direct_compilers: u64,
}

/// One emitted helper callsite in a selected native definition.
///
/// This is static compiler work. It says that the call exists in the emitted
/// CLIF. It does not claim that a particular execution reached the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitNativeHelperCallsite {
    /// Source retained on the helper call, when lowering assigned one.
    pub source: Option<NativeSourceLocation>,
    /// Stable runtime helper selected by the callsite.
    pub helper: NativeHelper,
}

/// One source-resolved semantic guard decision made by current lowering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitNativeGuardSite {
    /// Exact source which owns the guard decision.
    pub source: NativeSourceLocation,
    /// Guard family.
    pub kind: NativeGuardKind,
    /// Whether current lowering emits or elides the runtime guard.
    pub disposition: NativeGuardDisposition,
}

/// One source-resolved semantic exit decision made by current lowering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitNativeSemanticExitSite {
    /// Exact source which owns the exit decision.
    pub source: NativeSourceLocation,
    /// Semantic exit family.
    pub kind: NativeExitKind,
}

/// Why generated code materializes register or exit state at one emitted site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitNativePublicationKind {
    /// Make one raw SSA lattice value coherent with its X-register home.
    LatticeXHomeSynchronization,
    /// Materialize an activation before moving it into the unwind buffer.
    UnwindMaterialization,
    /// Publish process-owned typed-recursion resume state.
    NativeRecursionYield,
    /// Publish a process-aware interpreter resume boundary.
    ProcessExit,
}

/// A tracked `JitFrame` field or reached state owner used by publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JitNativeFrameField {
    /// Logical Y-register depth.
    YLen,
    /// Logical BEAM-stack occupancy.
    StackWords,
    /// Reduction budget.
    Fcalls,
    /// Continuation-stack depth.
    ContinuationLen,
    /// Typed-recursion resume entry label.
    NativeResumeLabel,
    /// Typed-recursion pending continuation id.
    NativeResumeContinuation,
    /// Typed-recursion raw X0 value.
    NativeResumeX0,
    /// Typed-recursion raw Y0 value.
    NativeResumeY0,
    /// Typed-recursion live Y depth.
    NativeResumeYLen,
    /// Typed-recursion source instruction pointer.
    NativeResumeIp,
    /// Process-aware interpreter resume instruction pointer.
    ProcessResumeIp,
    /// Process-aware scheduler step tag.
    ProcessStepTag,
    /// Heap-owned unwind buffer reached through the frame.
    UnwindBuffer,
}

/// One emitted register/context publication site.
///
/// Word counts are exact when lowering supplied a compile-time constant. A
/// `None` count means the emitted site carries a runtime value, not zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitNativePublicationSite {
    /// Source retained on the publication plumbing, when assigned.
    pub source: Option<NativeSourceLocation>,
    /// Publication family.
    pub kind: JitNativePublicationKind,
    /// X-register home words made current at this site.
    pub x_words: Option<u32>,
    /// Y-register home words made current or moved at this site.
    pub y_words: Option<u32>,
    /// Concrete frame fields published at this site.
    pub frame_fields: Vec<JitNativeFrameField>,
}

/// Return status statically visible at one emitted CLIF return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitNativeReturnStatus {
    /// Successful native completion.
    Ok,
    /// Interpreter replay or deoptimization.
    Deopt,
    /// Exception status.
    Exception,
    /// Reserved native return status.
    Return,
    /// Reduction yield.
    Yield,
    /// Recursion unwind.
    Unwind,
    /// Defensive interpreter-only bail.
    Bail,
    /// Typed-recursion suspension.
    NativeRecursionYield,
    /// Process-aware interpreter exit.
    ProcessExit,
    /// Status forwarded from a helper or another native definition.
    Dynamic,
    /// A constant status outside the current `JitFrame` catalog.
    UnknownConstant(u64),
}

/// One emitted native return site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitNativeReturnSite {
    /// Source retained on the return, when assigned.
    pub source: Option<NativeSourceLocation>,
    /// Statically visible return status.
    pub status: JitNativeReturnStatus,
}

/// Stores emitted directly to one tracked `JitFrame` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitNativeFrameFieldStores {
    /// Frame field selected by its portable Rust layout offset.
    pub field: JitNativeFrameField,
    /// CLIF store instructions targeting this field.
    pub stores: u64,
}

/// Exact static work for one selected native definition.
///
/// Every count uses emitted definitions or CLIF operations as its denominator.
/// Dynamic native entries and helper invocations are intentionally absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitCurrentNativeDefinitionSnapshot {
    /// Exact native entry label and definition role.
    pub definition: NativeFunctionIdentity,
    /// Live-JIT or exact static-artifact product which emitted the definition.
    pub product: NativeDiagnosticProduct,
    /// Completed machine-code buffer bytes.
    pub machine_bytes: u64,
    /// CLIF blocks submitted to the backend.
    pub clif_blocks: u64,
    /// CLIF instructions submitted to the backend.
    pub clif_instructions: u64,
    /// CLIF instructions carrying a valid source-table entry.
    pub source_attributed_instructions: u64,
    /// CLIF instructions with no source-table entry.
    pub unattributed_instructions: u64,
    /// Typed helper callsites in deterministic emission order.
    pub helper_calls: Vec<JitNativeHelperCallsite>,
    /// Source-resolved emitted and elided semantic guard decisions.
    pub semantic_guards: Vec<JitNativeGuardSite>,
    /// Source-resolved semantic exit decisions.
    pub semantic_exits: Vec<JitNativeSemanticExitSite>,
    /// Direct calls to another native definition.
    pub direct_native_calls: u64,
    /// All emitted indirect calls.
    pub indirect_calls: u64,
    /// Indirect calls not emitted through the typed helper catalog.
    pub other_indirect_calls: u64,
    /// CLIF instructions which may read memory.
    pub memory_load_instructions: u64,
    /// CLIF instructions which may write memory.
    pub memory_store_instructions: u64,
    /// Instructions attributed to reduction accounting.
    pub reduction_instructions: u64,
    /// Independent interrupt-poll sites emitted by the current backend.
    pub interrupt_checks: u64,
    /// Native return sites.
    pub returns: Vec<JitNativeReturnSite>,
    /// CLIF trap instructions.
    pub traps: u64,
    /// Full-register-file publication sites. The home-based current ABI emits
    /// none; partial sites remain explicit below.
    pub full_register_publications: u64,
    /// Partial home synchronization and exit materialization sites.
    pub partial_publications: Vec<JitNativePublicationSite>,
    /// Stores targeting tracked frame fields, excluding helper-internal work
    /// and unrelated private ABI fields.
    pub frame_field_stores: Vec<JitNativeFrameFieldStores>,
    /// Explicit Cranelift IR stack slots.
    pub clif_stack_slots: u64,
    /// Backend-reported machine stack slots.
    pub machine_stack_slots: u64,
    /// Backend-reported frame-to-frame-pointer offset.
    pub frame_to_fp_offset: u32,
}

/// Portable byte layouts used by the current native boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitCurrentNativeLayouts {
    /// Complete private invocation frame layout.
    pub frame: AbiLayout,
    /// One data-only 64-bit X or Y home word in the historical ABI.
    pub register_home_word: AbiLayout,
    /// Minimum process-owned X-home words required by current native code.
    pub fixed_x_home_words: u64,
    /// Minimum process-owned X-home bytes required outside `JitFrame`.
    pub fixed_x_home_bytes: u64,
    /// Recycled scratch Y-home words reserved by one live native entry.
    pub scratch_y_home_words: u64,
    /// Recycled scratch Y-home payload bytes reserved by one live native entry.
    pub scratch_y_home_bytes: u64,
    /// Recycled continuation words reserved by one live native entry.
    pub scratch_continuation_words: u64,
    /// Recycled continuation payload bytes reserved by one live native entry.
    pub scratch_continuation_bytes: u64,
    /// VM-scoped runtime context layout.
    pub runtime_context: AbiLayout,
    /// Module-generation code context layout.
    pub code_context: AbiLayout,
    /// Published entry and context pair layout.
    pub native_target: AbiLayout,
    /// One dense runtime-helper table entry.
    pub helper_binding: AbiLayout,
    /// Generated native entry return word.
    pub entry_return_word: AbiLayout,
    /// Concrete status field in `JitFrame`.
    pub status_field: AbiLayout,
}

/// Backend quantities the current observation seam cannot report portably.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitCurrentNativeUnavailable {
    /// Physical register assignments after backend allocation.
    BackendRegisterAssignments,
    /// Physical spill bytes introduced after CLIF lowering.
    BackendPhysicalSpillBytes,
    /// Backend stack-map bytes and root locations.
    BackendStackMapBytes,
    /// Cranelift arena committed and reserved bytes.
    BackendArenaBytes,
    /// Rust and Cranelift allocator headers and spare capacity.
    AllocatorOverheadBytes,
    /// Dynamic helper invocation counts for helpers without a focused runtime
    /// wrapper probe.
    DynamicHelperInvocations,
}

/// Deterministic stopped-boundary packet for one selected real function.
///
/// Semantic statepoints use VM-neutral execution facts. Definitions describe
/// static emitted work only. Runtime entry and outcome counts stay in the
/// separate [`dreamvm_native_code::NativeBoundarySnapshot`] denominator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitCurrentNativeObservationPacket {
    /// Exact source generation and selected function.
    pub identity: JitCompileSourceIdentity,
    /// VM-neutral execution instructions in the canonical function range.
    pub execution_instructions: u64,
    /// Reachable VM-neutral execution instructions.
    pub reachable_execution_instructions: u64,
    /// Exact logical statepoint sites.
    pub semantic_statepoints: Vec<ExecutionStatepoint>,
    /// Source-level outcomes still unresolved by semantic analysis.
    pub unresolved_outcomes: u64,
    /// Selected emitted definitions.
    pub definitions: Vec<JitCurrentNativeDefinitionSnapshot>,
    /// Current portable boundary layouts.
    pub layouts: JitCurrentNativeLayouts,
    /// Quantities deliberately reported as unavailable rather than estimated.
    pub unavailable: Vec<JitCurrentNativeUnavailable>,
}

/// Failure to join current emitted work with VM-neutral execution facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JitCurrentNativeObservationError {
    /// Execution facts do not bind to the supplied VM-local module.
    Binding(CompilerExecutionBindingError),
    /// The selected diagnostic entry and execution facts name different
    /// functions.
    FunctionMismatch,
    /// The observed diagnostic compile retained no selected definition work.
    MissingDefinition,
}

impl fmt::Display for JitCurrentNativeObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Binding(error) => write!(f, "compiler execution binding failed: {error}"),
            Self::FunctionMismatch => {
                f.write_str("selected native definition does not match compiler execution facts")
            }
            Self::MissingDefinition => {
                f.write_str("observed diagnostic compile retained no selected native definition")
            }
        }
    }
}

impl std::error::Error for JitCurrentNativeObservationError {}

impl From<CompilerExecutionBindingError> for JitCurrentNativeObservationError {
    fn from(error: CompilerExecutionBindingError) -> Self {
        Self::Binding(error)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingNativePublicationSite {
    pub source: Option<NativeSourceId>,
    pub kind: JitNativePublicationKind,
    pub x_words: Option<u32>,
    pub y_words: Option<u32>,
    pub frame_fields: Vec<JitNativeFrameField>,
}

#[derive(Default, Debug)]
pub(crate) struct CurrentNativeLoweringObservation {
    helper_calls: Vec<(Option<NativeSourceId>, NativeHelper)>,
    publications: Vec<PendingNativePublicationSite>,
}

impl CurrentNativeLoweringObservation {
    pub(crate) fn record_helper(&mut self, source: Option<NativeSourceId>, helper: NativeHelper) {
        self.helper_calls.push((source, helper));
    }

    pub(crate) fn record_publication(&mut self, publication: PendingNativePublicationSite) {
        self.publications.push(publication);
    }
}

pub(crate) fn capture_current_native_definition(
    function: &Function,
    definition: NativeFunctionIdentity,
    product: NativeDiagnosticProduct,
    sources: &[NativeSourceSite],
    decisions: &[NativeSemanticDecision],
    lowering: &CurrentNativeLoweringObservation,
    machine_bytes: usize,
    machine_stack_slots: usize,
    frame_to_fp_offset: u32,
) -> Result<JitCurrentNativeDefinitionSnapshot, String> {
    let mut clif_blocks = 0_u64;
    let mut clif_instructions = 0_u64;
    let mut source_attributed_instructions = 0_u64;
    let mut direct_native_calls = 0_u64;
    let mut indirect_calls = 0_u64;
    let mut memory_load_instructions = 0_u64;
    let mut memory_store_instructions = 0_u64;
    let mut reduction_instructions = 0_u64;
    let mut returns = Vec::new();
    let mut traps = 0_u64;
    let mut frame_store_counts: HashMap<JitNativeFrameField, u64> = HashMap::new();

    let entry = function
        .layout
        .entry_block()
        .ok_or_else(|| "observed native definition has no entry block".to_owned())?;
    let frame = *function
        .dfg
        .block_params(entry)
        .first()
        .ok_or_else(|| "observed native definition has no frame parameter".to_owned())?;

    for block in function.layout.blocks() {
        clif_blocks += 1;
        for inst in function.layout.block_insts(block) {
            clif_instructions += 1;
            let source = resolve_instruction_source(function, inst, sources)?;
            if source.is_some() {
                source_attributed_instructions += 1;
            }
            if matches!(
                source,
                Some(NativeSourceLocation::Synthetic {
                    kind: SyntheticSourceKind::Reduction,
                    ..
                })
            ) {
                reduction_instructions += 1;
            }

            let data = &function.dfg.insts[inst];
            let opcode = data.opcode();
            match opcode {
                Opcode::Call | Opcode::ReturnCall | Opcode::TryCall => {
                    direct_native_calls += 1;
                }
                Opcode::CallIndirect | Opcode::ReturnCallIndirect | Opcode::TryCallIndirect => {
                    indirect_calls += 1
                }
                Opcode::Return => returns.push(JitNativeReturnSite {
                    source,
                    status: return_status(function, inst),
                }),
                _ => {}
            }
            if data.trap_code().is_some() || opcode == Opcode::Debugtrap {
                traps += 1;
            }
            if opcode.can_load() {
                memory_load_instructions += 1;
            }
            if opcode.can_store() {
                memory_store_instructions += 1;
            }
            if let InstructionData::Store { args, offset, .. } = data
                && args[1] == frame
                && let Some(field) = frame_field_for_offset(i32::from(*offset))
            {
                *frame_store_counts.entry(field).or_default() += 1;
            }
        }
    }

    let helper_calls = lowering
        .helper_calls
        .iter()
        .map(|(source, helper)| {
            Ok(JitNativeHelperCallsite {
                source: resolve_source_id(*source, sources)?,
                helper: *helper,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut semantic_guards = Vec::new();
    let mut semantic_exits = Vec::new();
    for decision in decisions {
        match decision {
            NativeSemanticDecision::Guard {
                source,
                kind,
                disposition,
            } => semantic_guards.push(JitNativeGuardSite {
                source: resolve_source_id(Some(*source), sources)?
                    .ok_or_else(|| "semantic guard has no source".to_owned())?,
                kind: *kind,
                disposition: *disposition,
            }),
            NativeSemanticDecision::Exit { source, kind } => {
                semantic_exits.push(JitNativeSemanticExitSite {
                    source: resolve_source_id(Some(*source), sources)?
                        .ok_or_else(|| "semantic exit has no source".to_owned())?,
                    kind: *kind,
                });
            }
            _ => {}
        }
    }
    let helper_call_count = u64::try_from(helper_calls.len())
        .map_err(|_| "helper-call count does not fit u64".to_owned())?;
    let other_indirect_calls = indirect_calls
        .checked_sub(helper_call_count)
        .ok_or_else(|| {
            "typed helper inventory exceeds emitted indirect-call inventory".to_owned()
        })?;
    let partial_publications = lowering
        .publications
        .iter()
        .map(|publication| {
            Ok(JitNativePublicationSite {
                source: resolve_source_id(publication.source, sources)?,
                kind: publication.kind,
                x_words: publication.x_words,
                y_words: publication.y_words,
                frame_fields: publication.frame_fields.clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut frame_field_stores = frame_store_counts
        .into_iter()
        .map(|(field, stores)| JitNativeFrameFieldStores { field, stores })
        .collect::<Vec<_>>();
    frame_field_stores.sort_by_key(|stores| stores.field);

    Ok(JitCurrentNativeDefinitionSnapshot {
        definition,
        product,
        machine_bytes: u64::try_from(machine_bytes)
            .map_err(|_| "machine-code size does not fit u64".to_owned())?,
        clif_blocks,
        clif_instructions,
        source_attributed_instructions,
        unattributed_instructions: clif_instructions - source_attributed_instructions,
        helper_calls,
        semantic_guards,
        semantic_exits,
        direct_native_calls,
        indirect_calls,
        other_indirect_calls,
        memory_load_instructions,
        memory_store_instructions,
        reduction_instructions,
        interrupt_checks: 0,
        returns,
        traps,
        full_register_publications: 0,
        partial_publications,
        frame_field_stores,
        clif_stack_slots: u64::try_from(
            function.sized_stack_slots.len() + function.dynamic_stack_slots.len(),
        )
        .map_err(|_| "CLIF stack-slot count does not fit u64".to_owned())?,
        machine_stack_slots: u64::try_from(machine_stack_slots)
            .map_err(|_| "machine stack-slot count does not fit u64".to_owned())?,
        frame_to_fp_offset,
    })
}

fn resolve_instruction_source(
    function: &Function,
    inst: cranelift_codegen::ir::Inst,
    sources: &[NativeSourceSite],
) -> Result<Option<NativeSourceLocation>, String> {
    let source = NativeSourceId::from_cranelift_bits(function.srcloc(inst).bits());
    resolve_source_id(source, sources)
}

fn resolve_source_id(
    source: Option<NativeSourceId>,
    sources: &[NativeSourceSite],
) -> Result<Option<NativeSourceLocation>, String> {
    source
        .map(|source| {
            sources
                .get(source.index())
                .filter(|site| site.id() == source)
                .map(|site| site.origin())
                .ok_or_else(|| {
                    format!(
                        "native source id {} is outside its definition table",
                        source.index()
                    )
                })
        })
        .transpose()
}

fn return_status(function: &Function, inst: cranelift_codegen::ir::Inst) -> JitNativeReturnStatus {
    let Some(&value) = function.dfg.inst_args(inst).first() else {
        return JitNativeReturnStatus::Dynamic;
    };
    let Some(status) = constant_u64(function, value) else {
        return JitNativeReturnStatus::Dynamic;
    };
    match status {
        0 => JitNativeReturnStatus::Ok,
        1 => JitNativeReturnStatus::Deopt,
        2 => JitNativeReturnStatus::Exception,
        3 => JitNativeReturnStatus::Return,
        4 => JitNativeReturnStatus::Yield,
        5 => JitNativeReturnStatus::Unwind,
        6 => JitNativeReturnStatus::Bail,
        7 => JitNativeReturnStatus::NativeRecursionYield,
        8 => JitNativeReturnStatus::ProcessExit,
        status => JitNativeReturnStatus::UnknownConstant(status),
    }
}

fn constant_u64(function: &Function, value: Value) -> Option<u64> {
    match function.dfg.value_def(value) {
        ValueDef::Result(inst, _) => match function.dfg.insts[inst] {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => Some(imm.bits() as u64),
            _ => None,
        },
        ValueDef::Union(left, right) => {
            let left = constant_u64(function, left)?;
            (constant_u64(function, right)? == left).then_some(left)
        }
        ValueDef::Param(_, _) => None,
    }
}

fn frame_field_for_offset(offset: i32) -> Option<JitNativeFrameField> {
    let offset = usize::try_from(offset).ok()?;
    let fields = [
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_len),
            JitNativeFrameField::YLen,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, stack_words),
            JitNativeFrameField::StackWords,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, fcalls),
            JitNativeFrameField::Fcalls,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_len),
            JitNativeFrameField::ContinuationLen,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_label),
            JitNativeFrameField::NativeResumeLabel,
        ),
        (
            std::mem::offset_of!(
                crate::legacy_layout::LegacyFrameLayout,
                native_resume_cont_id
            ),
            JitNativeFrameField::NativeResumeContinuation,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_x0),
            JitNativeFrameField::NativeResumeX0,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y0),
            JitNativeFrameField::NativeResumeY0,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y_len),
            JitNativeFrameField::NativeResumeYLen,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_ip),
            JitNativeFrameField::NativeResumeIp,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, process_resume_ip),
            JitNativeFrameField::ProcessResumeIp,
        ),
        (
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, process_step_tag),
            JitNativeFrameField::ProcessStepTag,
        ),
    ];
    fields
        .into_iter()
        .find_map(|(field_offset, field)| (field_offset == offset).then_some(field))
}

pub(crate) fn build_current_native_packet(
    owner: &ActivatedExecutionModule,
    execution: &CompilerExecutionIr,
    selected: NativeFunctionIdentity,
    definitions: &[JitCurrentNativeDefinitionSnapshot],
) -> Result<JitCurrentNativeObservationPacket, JitCurrentNativeObservationError> {
    let module = owner.module();
    let binding = execution.bind(module)?;
    if selected.entry_label() != binding.function().entry.0
        || definitions
            .iter()
            .any(|definition| definition.definition != selected)
    {
        return Err(JitCurrentNativeObservationError::FunctionMismatch);
    }
    if definitions.is_empty() {
        return Err(JitCurrentNativeObservationError::MissingDefinition);
    }

    Ok(JitCurrentNativeObservationPacket {
        identity: JitCompileSourceIdentity::from_request(
            owner,
            owner
                .atom(binding.function().name)
                .expect("bound execution function belongs to its activated owner"),
            binding.function().arity,
        ),
        execution_instructions: execution.instructions().len() as u64,
        reachable_execution_instructions: execution
            .instructions()
            .iter()
            .filter(|instruction| instruction.is_reachable())
            .count() as u64,
        semantic_statepoints: execution.statepoints().cloned().collect(),
        unresolved_outcomes: execution.unresolved_outcomes().len() as u64,
        definitions: definitions.to_vec(),
        layouts: current_native_layouts(),
        unavailable: vec![
            JitCurrentNativeUnavailable::BackendRegisterAssignments,
            JitCurrentNativeUnavailable::BackendPhysicalSpillBytes,
            JitCurrentNativeUnavailable::BackendStackMapBytes,
            JitCurrentNativeUnavailable::BackendArenaBytes,
            JitCurrentNativeUnavailable::AllocatorOverheadBytes,
            JitCurrentNativeUnavailable::DynamicHelperInvocations,
        ],
    })
}

fn current_native_layouts() -> JitCurrentNativeLayouts {
    // Historical object inspection describes eight-byte tagged words, not
    // a live term owner or an executable register-home capability.
    let fixed_x_home_words = crate::legacy_layout::X_REG_COUNT as u64;
    let fixed_x_home_bytes = fixed_x_home_words
        .checked_mul(std::mem::size_of::<u64>() as u64)
        .expect("fixed X-register slab size fits u64");
    let scratch_y_home_words = crate::legacy_layout::LEGACY_Y_STACK_WORDS as u64;
    let scratch_y_home_bytes = scratch_y_home_words
        .checked_mul(std::mem::size_of::<u64>() as u64)
        .expect("scratch Y-register slab size fits u64");
    let scratch_continuation_words = crate::legacy_layout::LEGACY_CONT_STACK_WORDS as u64;
    let scratch_continuation_bytes = scratch_continuation_words
        .checked_mul(std::mem::size_of::<usize>() as u64)
        .expect("scratch continuation slab size fits u64");
    JitCurrentNativeLayouts {
        frame: AbiLayout::of::<crate::legacy_layout::LegacyFrameLayout>(),
        register_home_word: AbiLayout::of::<u64>(),
        fixed_x_home_words,
        fixed_x_home_bytes,
        scratch_y_home_words,
        scratch_y_home_bytes,
        scratch_continuation_words,
        scratch_continuation_bytes,
        runtime_context: AbiLayout::of::<crate::legacy_layout::LegacyRuntimeLayout>(),
        code_context: AbiLayout::of::<crate::legacy_layout::LegacyCodeLayout>(),
        native_target: AbiLayout::of::<crate::legacy_layout::LegacyTargetLayout>(),
        helper_binding: AbiLayout::of::<crate::legacy_layout::LegacyHelperBindingLayout>(),
        entry_return_word: AbiLayout::of::<u64>(),
        status_field: AbiLayout::of::<u32>(),
    }
}
