//! Exact current-mechanism JIT compilation and binding observation.
//!
//! The observer is deliberately nondefault and process-wide. Install it before
//! constructing scheduler hooks, stop the measured work, and then take a
//! snapshot. Compilation events are counted at the synchronous compiler owner,
//! machine bytes are counted from Cranelift's completed code buffer, and
//! binding shapes are counted where `CodeBindingGroup` owns them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cranelift_codegen::ir::{Function, InstructionData, Opcode, Value, ValueDef};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{
    BeamSourceIdentity, CompilerExecutionBindingError, CompilerExecutionIr, ExecutionStatepoint,
    SyntheticModuleGeneration,
};
use dreamvm_native_code::{
    AbiLayout, NativeDiagnosticProduct, NativeExitKind, NativeFunctionIdentity,
    NativeGuardDisposition, NativeGuardKind, NativeHelper, NativeSemanticDecision, NativeSourceId,
    NativeSourceLocation, NativeSourceSite, NativeTarget, RuntimeHelperBinding,
    SyntheticSourceKind,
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
    /// One owning X or Y home word.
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
            std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_cont_id),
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
    let fixed_x_home_words = crate::legacy_layout::X_REG_COUNT as u64;
    let fixed_x_home_bytes = fixed_x_home_words
        .checked_mul(std::mem::size_of::<dreamvm_term::Term>() as u64)
        .expect("fixed X-register slab size fits u64");
    let scratch_y_home_words = crate::compiler::JIT_Y_STACK_SLOTS as u64;
    let scratch_y_home_bytes = scratch_y_home_words
        .checked_mul(std::mem::size_of::<dreamvm_term::Term>() as u64)
        .expect("scratch Y-register slab size fits u64");
    let scratch_continuation_words = crate::compiler::JIT_CONT_STACK_SLOTS as u64;
    let scratch_continuation_bytes = scratch_continuation_words
        .checked_mul(std::mem::size_of::<usize>() as u64)
        .expect("scratch continuation slab size fits u64");
    JitCurrentNativeLayouts {
        frame: AbiLayout::of::<crate::legacy_layout::LegacyFrameLayout>(),
        register_home_word: AbiLayout::of::<dreamvm_term::Term>(),
        fixed_x_home_words,
        fixed_x_home_bytes,
        scratch_y_home_words,
        scratch_y_home_bytes,
        scratch_continuation_words,
        scratch_continuation_bytes,
        runtime_context: AbiLayout::of::<crate::legacy_layout::LegacyRuntimeLayout>(),
        code_context: AbiLayout::of::<crate::legacy_layout::LegacyCodeLayout>(),
        native_target: AbiLayout::of::<NativeTarget>(),
        helper_binding: AbiLayout::of::<RuntimeHelperBinding>(),
        entry_return_word: AbiLayout::of::<u64>(),
        status_field: AbiLayout::of::<u32>(),
    }
}

/// Stopped-boundary aggregate of current-mechanism JIT work and ownership.
///
/// Event totals are monotonic between resets. Current fields are gauges. A
/// snapshot locks the source and ownership ledger, but it is intended to be
/// taken only after the measured schedulers have stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JitCodeObservationSnapshot {
    /// Scheduler-local compiler owners constructed while observation was active.
    pub scheduler_compilers_created: u64,
    /// Direct compiler owners constructed outside a scheduler hook.
    pub direct_compilers_created: u64,
    /// Observed compiler owners which have dropped.
    pub compilers_dropped: u64,
    /// Scheduler-owned synchronous compile jobs started.
    pub scheduler_compile_jobs_started: u64,
    /// Direct synchronous compile jobs started.
    pub direct_compile_jobs_started: u64,
    /// Process-aware compile jobs among all started jobs.
    pub process_compile_jobs_started: u64,
    /// Compile jobs which returned a compiled entry.
    pub compile_jobs_succeeded: u64,
    /// Compile jobs rejected as unsupported by the current lowering.
    pub compile_jobs_unsupported: u64,
    /// Compile jobs whose function was absent.
    pub compile_jobs_missing_function: u64,
    /// Compile jobs rejected while binding portable identity or material.
    pub compile_jobs_binding_failure: u64,
    /// Compile jobs which failed in the compiler backend.
    pub compile_jobs_backend_failure: u64,
    /// Compile jobs which failed only while collecting opt-in diagnostics.
    pub compile_jobs_diagnostic_failure: u64,
    /// Completed Cranelift definitions emitted by observed JIT jobs.
    pub emitted_definitions: u64,
    /// Exact completed machine-code bytes emitted by observed JIT jobs.
    pub emitted_text_bytes: u64,
    /// Definitions reclaimed when their scheduler-local compiler dropped.
    pub compiler_reclaimed_definitions: u64,
    /// Text bytes reclaimed when their scheduler-local compiler dropped.
    pub compiler_reclaimed_text_bytes: u64,
    /// Calls bypassed before hotness reached the compile threshold.
    pub cold_call_bypasses: u64,
    /// Calls bypassed by the native machine-stack headroom guard.
    pub stack_headroom_bypasses: u64,
    /// Process-aware calls bypassed by the current process observability gate.
    pub process_context_bypasses: u64,
    /// Calls resolved to a cached permanent interpreter-only decision.
    pub interpreter_only_cache_hits: u64,
    /// Retained-static catalog binding attempts.
    pub static_binding_attempts: u64,
    /// Retained-static attempts with no exact catalog candidate.
    pub static_binding_absent: u64,
    /// Retained-static attempts rejected by current binding policy.
    pub static_binding_non_native: u64,
    /// Retained-static graphs installed successfully.
    pub static_binding_installed: u64,
    /// Retained-static attempts discarded because their epoch changed.
    pub static_binding_epoch_retries: u64,
    /// Scheduler cache clears caused by a VM or code-load epoch transition.
    pub epoch_cache_clears: u64,
    /// Binding groups constructed at the exact owner boundary.
    pub binding_groups_created: u64,
    /// Binding groups whose final owner dropped.
    pub binding_groups_reclaimed: u64,
    /// Code contexts constructed in binding groups.
    pub binding_contexts_created: u64,
    /// Code contexts reclaimed with binding groups.
    pub binding_contexts_reclaimed: u64,
    /// Material table entries retained by constructed binding groups.
    pub binding_material_entries_created: u64,
    /// Material table entries reclaimed with binding groups.
    pub binding_material_entries_reclaimed: u64,
    /// Dispatch-slot references retained by constructed binding groups.
    pub binding_dispatch_slots_created: u64,
    /// Dispatch-slot references reclaimed with binding groups.
    pub binding_dispatch_slots_reclaimed: u64,
    /// Local-context edges retained by constructed binding groups.
    pub binding_local_context_edges_created: u64,
    /// Local-context edges reclaimed with binding groups.
    pub binding_local_context_edges_reclaimed: u64,
    /// Epoch-owner references retained by constructed binding groups.
    pub binding_epoch_owners_created: u64,
    /// Epoch-owner references reclaimed with binding groups.
    pub binding_epoch_owners_reclaimed: u64,
    /// External binding-owner edges retained by constructed binding groups.
    pub binding_external_owner_edges_created: u64,
    /// External binding-owner edges reclaimed with binding groups.
    pub binding_external_owner_edges_reclaimed: u64,
    /// Finalized dynamic entry bindings published in the live registry.
    pub native_entry_bindings_published: u64,
    /// Published dynamic entry bindings removed from the live registry.
    pub native_entry_bindings_reclaimed: u64,
    /// Compiler owners currently alive.
    pub live_compilers: u64,
    /// Definitions still retained by live scheduler-local JIT modules.
    pub compiler_retained_definitions: u64,
    /// Exact text bytes still retained by live scheduler-local JIT modules.
    pub compiler_retained_text_bytes: u64,
    /// Callable dynamic cache roots across observed scheduler hooks.
    pub dynamic_cache_roots: u64,
    /// Demoted dynamic cache roots retained in scheduler graveyards.
    pub retired_cache_roots: u64,
    /// Permanent interpreter-only cache roots across scheduler hooks.
    pub interpreter_only_cache_roots: u64,
    /// Current linked-static binding roots across scheduler hooks.
    pub static_binding_roots: u64,
    /// Current linked-static fallback roots across scheduler hooks.
    pub static_fallback_roots: u64,
    /// Binding groups currently alive.
    pub live_binding_groups: u64,
    /// Code contexts currently alive in binding groups.
    pub live_binding_contexts: u64,
    /// Material table entries currently alive in binding groups.
    pub live_binding_material_entries: u64,
    /// Dispatch-slot references currently alive in binding groups.
    pub live_binding_dispatch_slots: u64,
    /// Local-context edges currently alive in binding groups.
    pub live_binding_local_context_edges: u64,
    /// Epoch-owner references currently alive in binding groups.
    pub live_binding_epoch_owners: u64,
    /// External binding-owner edges currently alive in binding groups.
    pub live_binding_external_owner_edges: u64,
    /// Dynamic entry bindings currently published in the live registry.
    pub live_native_entry_bindings: u64,
    /// Distinct exact source requests observed since reset.
    pub distinct_compile_sources: u64,
    /// Distinct scheduler-compiler and source pairs observed since reset.
    pub scheduler_source_pairs: u64,
    /// Sources requested by more than one scheduler-local compiler.
    pub cross_scheduler_duplicate_sources: u64,
    /// Redundant scheduler/source pairs after the first compiler per source.
    pub cross_scheduler_redundant_source_pairs: u64,
    /// Deterministically ordered per-source evidence.
    pub sources: Vec<JitCompileSourceSnapshot>,
}

/// Failure to install the one process-wide JIT code observer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitCodeObservationError {
    /// Another observer remains active.
    Busy,
}

impl fmt::Display for JitCodeObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("a JIT code observer is already active"),
        }
    }
}

impl std::error::Error for JitCodeObservationError {}

/// RAII owner of the single current-mechanism JIT code observer.
///
/// Install this before constructing scheduler hooks. Hooks or direct compilers
/// which already exist cannot be discovered retroactively.
#[must_use = "dropping the observer releases the process-wide observation slot"]
pub struct JitCodeObservation {
    state: Arc<ObservationState>,
}

impl JitCodeObservation {
    /// Install the one active observer.
    ///
    /// # Errors
    ///
    /// Returns [`JitCodeObservationError::Busy`] while another owner remains
    /// active.
    pub fn install() -> Result<Self, JitCodeObservationError> {
        let state = Arc::new(ObservationState::default());
        state.enabled.store(true, Ordering::Relaxed);
        let mut active = ACTIVE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active.is_some() {
            return Err(JitCodeObservationError::Busy);
        }
        *active = Some(Arc::clone(&state));
        Ok(Self { state })
    }

    /// Snapshot aggregate and exact per-source evidence.
    pub fn snapshot(&self) -> JitCodeObservationSnapshot {
        self.state.snapshot()
    }

    /// Reset event and per-source totals while retaining current ownership
    /// gauges.
    ///
    /// Call this only while the measured schedulers are stopped. Compiler,
    /// cache, binding, and text gauges continue to describe objects which were
    /// already live at the reset boundary.
    pub fn reset(&self) {
        self.state.reset();
    }
}

impl Drop for JitCodeObservation {
    fn drop(&mut self) {
        self.state.enabled.store(false, Ordering::Relaxed);
        let mut active = ACTIVE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active
            .as_ref()
            .is_some_and(|state| Arc::ptr_eq(state, &self.state))
        {
            active.take();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompilerOwner {
    Scheduler,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileKind {
    Leaf,
    Process,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileOutcome {
    Succeeded,
    Unsupported,
    MissingFunction,
    BindingFailure,
    BackendFailure,
    DiagnosticFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(feature = "unsafe-jit")]
pub(crate) enum CompileBypass {
    Cold,
    StackHeadroom,
    ProcessContext,
    InterpreterOnlyCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(feature = "unsafe-jit")]
pub(crate) enum StaticBindingOutcome {
    Absent,
    NonNative,
    Installed,
    EpochRetry,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BindingShape {
    pub contexts: u64,
    pub material_entries: u64,
    pub dispatch_slots: u64,
    pub local_context_edges: u64,
    pub epoch_owners: u64,
    pub external_owner_edges: u64,
}

#[derive(Default)]
struct ObservationState {
    enabled: AtomicBool,
    next_compiler_id: AtomicU64,
    inner: Mutex<ObservationInner>,
}

#[derive(Default)]
struct ObservationInner {
    totals: ObservationTotals,
    compilers: HashMap<u64, CompilerState>,
    sources: HashMap<JitCompileSourceIdentity, SourceState>,
    entry_bindings: HashSet<usize>,
    binding_live: BindingShape,
    binding_groups_live: u64,
}

#[derive(Default)]
struct ObservationTotals {
    scheduler_compilers_created: u64,
    direct_compilers_created: u64,
    compilers_dropped: u64,
    scheduler_compile_jobs_started: u64,
    direct_compile_jobs_started: u64,
    process_compile_jobs_started: u64,
    compile_jobs_succeeded: u64,
    compile_jobs_unsupported: u64,
    compile_jobs_missing_function: u64,
    compile_jobs_binding_failure: u64,
    compile_jobs_backend_failure: u64,
    compile_jobs_diagnostic_failure: u64,
    emitted_definitions: u64,
    emitted_text_bytes: u64,
    compiler_reclaimed_definitions: u64,
    compiler_reclaimed_text_bytes: u64,
    cold_call_bypasses: u64,
    stack_headroom_bypasses: u64,
    process_context_bypasses: u64,
    interpreter_only_cache_hits: u64,
    static_binding_attempts: u64,
    static_binding_absent: u64,
    static_binding_non_native: u64,
    static_binding_installed: u64,
    static_binding_epoch_retries: u64,
    epoch_cache_clears: u64,
    binding_groups_created: u64,
    binding_groups_reclaimed: u64,
    binding_created: BindingShape,
    binding_reclaimed: BindingShape,
    native_entry_bindings_published: u64,
    native_entry_bindings_reclaimed: u64,
}

struct CompilerState {
    owner: CompilerOwner,
    retained_definitions: u64,
    retained_text_bytes: u64,
    dynamic_cache_roots: u64,
    retired_cache_roots: u64,
    interpreter_only_cache_roots: u64,
    static_binding_roots: u64,
    static_fallback_roots: u64,
}

#[derive(Default)]
struct SourceState {
    jobs_started: u64,
    jobs_succeeded: u64,
    unsupported_jobs: u64,
    missing_function_jobs: u64,
    binding_failure_jobs: u64,
    backend_failure_jobs: u64,
    diagnostic_failure_jobs: u64,
    emitted_definitions: u64,
    emitted_text_bytes: u64,
    scheduler_compilers: HashSet<u64>,
    direct_compilers: HashSet<u64>,
}

static ACTIVE_OBSERVER: Mutex<Option<Arc<ObservationState>>> = Mutex::new(None);

impl ObservationState {
    fn active() -> Option<Arc<Self>> {
        let active = ACTIVE_OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        active
            .as_ref()
            .filter(|state| state.enabled.load(Ordering::Relaxed))
            .map(Arc::clone)
    }

    fn snapshot(&self) -> JitCodeObservationSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let mut sources: Vec<_> = inner
            .sources
            .iter()
            .map(|(identity, source)| JitCompileSourceSnapshot {
                identity: identity.clone(),
                jobs_started: source.jobs_started,
                jobs_succeeded: source.jobs_succeeded,
                unsupported_jobs: source.unsupported_jobs,
                missing_function_jobs: source.missing_function_jobs,
                binding_failure_jobs: source.binding_failure_jobs,
                backend_failure_jobs: source.backend_failure_jobs,
                diagnostic_failure_jobs: source.diagnostic_failure_jobs,
                emitted_definitions: source.emitted_definitions,
                emitted_text_bytes: source.emitted_text_bytes,
                scheduler_compilers: source.scheduler_compilers.len() as u64,
                direct_compilers: source.direct_compilers.len() as u64,
            })
            .collect();
        sources.sort_by_key(|source| source.identity.sort_key());

        let scheduler_source_pairs = sources
            .iter()
            .map(|source| source.scheduler_compilers)
            .sum();
        let cross_scheduler_duplicate_sources = sources
            .iter()
            .filter(|source| source.scheduler_compilers > 1)
            .count() as u64;
        let cross_scheduler_redundant_source_pairs = sources
            .iter()
            .map(|source| source.scheduler_compilers.saturating_sub(1))
            .sum();
        let compiler_retained_definitions = inner
            .compilers
            .values()
            .map(|compiler| compiler.retained_definitions)
            .sum();
        let compiler_retained_text_bytes = inner
            .compilers
            .values()
            .map(|compiler| compiler.retained_text_bytes)
            .sum();
        let dynamic_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.dynamic_cache_roots)
            .sum();
        let retired_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.retired_cache_roots)
            .sum();
        let interpreter_only_cache_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.interpreter_only_cache_roots)
            .sum();
        let static_binding_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.static_binding_roots)
            .sum();
        let static_fallback_roots = inner
            .compilers
            .values()
            .map(|compiler| compiler.static_fallback_roots)
            .sum();
        let totals = &inner.totals;
        JitCodeObservationSnapshot {
            scheduler_compilers_created: totals.scheduler_compilers_created,
            direct_compilers_created: totals.direct_compilers_created,
            compilers_dropped: totals.compilers_dropped,
            scheduler_compile_jobs_started: totals.scheduler_compile_jobs_started,
            direct_compile_jobs_started: totals.direct_compile_jobs_started,
            process_compile_jobs_started: totals.process_compile_jobs_started,
            compile_jobs_succeeded: totals.compile_jobs_succeeded,
            compile_jobs_unsupported: totals.compile_jobs_unsupported,
            compile_jobs_missing_function: totals.compile_jobs_missing_function,
            compile_jobs_binding_failure: totals.compile_jobs_binding_failure,
            compile_jobs_backend_failure: totals.compile_jobs_backend_failure,
            compile_jobs_diagnostic_failure: totals.compile_jobs_diagnostic_failure,
            emitted_definitions: totals.emitted_definitions,
            emitted_text_bytes: totals.emitted_text_bytes,
            compiler_reclaimed_definitions: totals.compiler_reclaimed_definitions,
            compiler_reclaimed_text_bytes: totals.compiler_reclaimed_text_bytes,
            cold_call_bypasses: totals.cold_call_bypasses,
            stack_headroom_bypasses: totals.stack_headroom_bypasses,
            process_context_bypasses: totals.process_context_bypasses,
            interpreter_only_cache_hits: totals.interpreter_only_cache_hits,
            static_binding_attempts: totals.static_binding_attempts,
            static_binding_absent: totals.static_binding_absent,
            static_binding_non_native: totals.static_binding_non_native,
            static_binding_installed: totals.static_binding_installed,
            static_binding_epoch_retries: totals.static_binding_epoch_retries,
            epoch_cache_clears: totals.epoch_cache_clears,
            binding_groups_created: totals.binding_groups_created,
            binding_groups_reclaimed: totals.binding_groups_reclaimed,
            binding_contexts_created: totals.binding_created.contexts,
            binding_contexts_reclaimed: totals.binding_reclaimed.contexts,
            binding_material_entries_created: totals.binding_created.material_entries,
            binding_material_entries_reclaimed: totals.binding_reclaimed.material_entries,
            binding_dispatch_slots_created: totals.binding_created.dispatch_slots,
            binding_dispatch_slots_reclaimed: totals.binding_reclaimed.dispatch_slots,
            binding_local_context_edges_created: totals.binding_created.local_context_edges,
            binding_local_context_edges_reclaimed: totals.binding_reclaimed.local_context_edges,
            binding_epoch_owners_created: totals.binding_created.epoch_owners,
            binding_epoch_owners_reclaimed: totals.binding_reclaimed.epoch_owners,
            binding_external_owner_edges_created: totals.binding_created.external_owner_edges,
            binding_external_owner_edges_reclaimed: totals.binding_reclaimed.external_owner_edges,
            native_entry_bindings_published: totals.native_entry_bindings_published,
            native_entry_bindings_reclaimed: totals.native_entry_bindings_reclaimed,
            live_compilers: inner.compilers.len() as u64,
            compiler_retained_definitions,
            compiler_retained_text_bytes,
            dynamic_cache_roots,
            retired_cache_roots,
            interpreter_only_cache_roots,
            static_binding_roots,
            static_fallback_roots,
            live_binding_groups: inner.binding_groups_live,
            live_binding_contexts: inner.binding_live.contexts,
            live_binding_material_entries: inner.binding_live.material_entries,
            live_binding_dispatch_slots: inner.binding_live.dispatch_slots,
            live_binding_local_context_edges: inner.binding_live.local_context_edges,
            live_binding_epoch_owners: inner.binding_live.epoch_owners,
            live_binding_external_owner_edges: inner.binding_live.external_owner_edges,
            live_native_entry_bindings: inner.entry_bindings.len() as u64,
            distinct_compile_sources: sources.len() as u64,
            scheduler_source_pairs,
            cross_scheduler_duplicate_sources,
            cross_scheduler_redundant_source_pairs,
            sources,
        }
    }

    fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.totals = ObservationTotals::default();
        inner.sources.clear();
    }
}

/// Compiler registration retained until the compiler itself drops.
pub(crate) struct CompilerObservation {
    state: Arc<ObservationState>,
    compiler_id: u64,
}

impl CompilerObservation {
    pub(crate) fn attach(owner: CompilerOwner) -> Option<Self> {
        let state = ObservationState::active()?;
        let compiler_id = state.next_compiler_id.fetch_add(1, Ordering::Relaxed);
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match owner {
            CompilerOwner::Scheduler => inner.totals.scheduler_compilers_created += 1,
            CompilerOwner::Direct => inner.totals.direct_compilers_created += 1,
        }
        let prior = inner.compilers.insert(
            compiler_id,
            CompilerState {
                owner,
                retained_definitions: 0,
                retained_text_bytes: 0,
                dynamic_cache_roots: 0,
                retired_cache_roots: 0,
                interpreter_only_cache_roots: 0,
                static_binding_roots: 0,
                static_fallback_roots: 0,
            },
        );
        assert!(prior.is_none(), "compiler observation identity reused");
        drop(inner);
        Some(Self { state, compiler_id })
    }

    pub(crate) fn begin_compile(
        &self,
        owner: &ActivatedExecutionModule,
        function: &AtomIndex,
        arity: u32,
        kind: CompileKind,
    ) -> CompileObservationScope {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return CompileObservationScope::disabled();
        }
        let identity = JitCompileSourceIdentity::from_request(owner, function, arity);
        {
            let mut inner = self
                .state
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let owner = inner
                .compilers
                .get(&self.compiler_id)
                .expect("live compiler retains its observation registration")
                .owner;
            match owner {
                CompilerOwner::Scheduler => inner.totals.scheduler_compile_jobs_started += 1,
                CompilerOwner::Direct => inner.totals.direct_compile_jobs_started += 1,
            }
            if kind == CompileKind::Process {
                inner.totals.process_compile_jobs_started += 1;
            }
            let source = inner.sources.entry(identity.clone()).or_default();
            source.jobs_started += 1;
            match owner {
                CompilerOwner::Scheduler => {
                    source.scheduler_compilers.insert(self.compiler_id);
                }
                CompilerOwner::Direct => {
                    source.direct_compilers.insert(self.compiler_id);
                }
            }
        }
        CompileObservationScope::enter(ScopedCompile {
            state: Arc::clone(&self.state),
            compiler_id: self.compiler_id,
            identity,
        })
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_bypass(&self, bypass: CompileBypass) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match bypass {
            CompileBypass::Cold => inner.totals.cold_call_bypasses += 1,
            CompileBypass::StackHeadroom => inner.totals.stack_headroom_bypasses += 1,
            CompileBypass::ProcessContext => inner.totals.process_context_bypasses += 1,
            CompileBypass::InterpreterOnlyCache => {
                inner.totals.interpreter_only_cache_hits += 1;
            }
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_static_attempt(&self) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        self.state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .totals
            .static_binding_attempts += 1;
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_static_outcome(&self, outcome: StaticBindingOutcome) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match outcome {
            StaticBindingOutcome::Absent => inner.totals.static_binding_absent += 1,
            StaticBindingOutcome::NonNative => inner.totals.static_binding_non_native += 1,
            StaticBindingOutcome::Installed => inner.totals.static_binding_installed += 1,
            StaticBindingOutcome::EpochRetry => inner.totals.static_binding_epoch_retries += 1,
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn record_epoch_clear(&self) {
        if self.state.enabled.load(Ordering::Relaxed) {
            self.state
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .totals
                .epoch_cache_clears += 1;
        }
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn set_dynamic_cache(&self, active: usize, retired: usize, interpreter_only: usize) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let compiler = inner
            .compilers
            .get_mut(&self.compiler_id)
            .expect("live compiler retains its observation registration");
        compiler.dynamic_cache_roots = active as u64;
        compiler.retired_cache_roots = retired as u64;
        compiler.interpreter_only_cache_roots = interpreter_only as u64;
    }

    #[cfg(feature = "unsafe-jit")]
    pub(crate) fn set_static_cache(&self, active: usize, fallback: usize) {
        if !self.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let compiler = inner
            .compilers
            .get_mut(&self.compiler_id)
            .expect("live compiler retains its observation registration");
        compiler.static_binding_roots = active as u64;
        compiler.static_fallback_roots = fallback as u64;
    }
}

impl Drop for CompilerObservation {
    fn drop(&mut self) {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(compiler) = inner.compilers.remove(&self.compiler_id) {
            inner.totals.compilers_dropped += 1;
            inner.totals.compiler_reclaimed_definitions += compiler.retained_definitions;
            inner.totals.compiler_reclaimed_text_bytes += compiler.retained_text_bytes;
        }
    }
}

#[derive(Clone)]
struct ScopedCompile {
    state: Arc<ObservationState>,
    compiler_id: u64,
    identity: JitCompileSourceIdentity,
}

thread_local! {
    static COMPILE_SCOPES: RefCell<Vec<Option<ScopedCompile>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct CompileObservationScope {
    index: Option<usize>,
    scoped: Option<ScopedCompile>,
    finished: bool,
}

impl CompileObservationScope {
    fn disabled() -> Self {
        Self {
            index: None,
            scoped: None,
            finished: false,
        }
    }

    fn enter(scoped: ScopedCompile) -> Self {
        let index = COMPILE_SCOPES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            let index = scopes.len();
            scopes.push(Some(scoped.clone()));
            index
        });
        Self {
            index: Some(index),
            scoped: Some(scoped),
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self, outcome: CompileOutcome) {
        if self.finished {
            return;
        }
        let Some(scoped) = self.scoped.as_ref() else {
            return;
        };
        let mut inner = scoped
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match outcome {
            CompileOutcome::Succeeded => inner.totals.compile_jobs_succeeded += 1,
            CompileOutcome::Unsupported => inner.totals.compile_jobs_unsupported += 1,
            CompileOutcome::MissingFunction => inner.totals.compile_jobs_missing_function += 1,
            CompileOutcome::BindingFailure => inner.totals.compile_jobs_binding_failure += 1,
            CompileOutcome::BackendFailure => inner.totals.compile_jobs_backend_failure += 1,
            CompileOutcome::DiagnosticFailure => {
                inner.totals.compile_jobs_diagnostic_failure += 1;
            }
        }
        let source = inner
            .sources
            .get_mut(&scoped.identity)
            .expect("compile source was registered at job start");
        match outcome {
            CompileOutcome::Succeeded => source.jobs_succeeded += 1,
            CompileOutcome::Unsupported => source.unsupported_jobs += 1,
            CompileOutcome::MissingFunction => source.missing_function_jobs += 1,
            CompileOutcome::BindingFailure => source.binding_failure_jobs += 1,
            CompileOutcome::BackendFailure => source.backend_failure_jobs += 1,
            CompileOutcome::DiagnosticFailure => source.diagnostic_failure_jobs += 1,
        }
        self.finished = true;
    }
}

impl Drop for CompileObservationScope {
    fn drop(&mut self) {
        if self.scoped.is_some() && !self.finished {
            self.finish(CompileOutcome::BackendFailure);
        }
        let Some(index) = self.index else {
            return;
        };
        COMPILE_SCOPES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            if let Some(scope) = scopes.get_mut(index) {
                scope.take();
            }
            while scopes.last().is_some_and(Option::is_none) {
                scopes.pop();
            }
        });
    }
}

pub(crate) fn record_emitted_definition(machine_bytes: usize) {
    COMPILE_SCOPES.with(|scopes| {
        let scopes = scopes.borrow();
        let Some(scoped) = scopes.last().and_then(Option::as_ref) else {
            return;
        };
        if !scoped.state.enabled.load(Ordering::Relaxed) {
            return;
        }
        let machine_bytes = u64::try_from(machine_bytes).expect("machine-code size fits u64");
        let mut inner = scoped
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.emitted_definitions += 1;
        inner.totals.emitted_text_bytes += machine_bytes;
        let compiler = inner
            .compilers
            .get_mut(&scoped.compiler_id)
            .expect("emitted definition retains its compiler owner");
        compiler.retained_definitions += 1;
        compiler.retained_text_bytes += machine_bytes;
        let source = inner
            .sources
            .get_mut(&scoped.identity)
            .expect("emitted definition retains its compile source");
        source.emitted_definitions += 1;
        source.emitted_text_bytes += machine_bytes;
    });
}

/// Drop token stored in the exact binding-group owner.
pub(crate) struct BindingGroupObservation {
    state: Arc<ObservationState>,
    shape: BindingShape,
}

pub(crate) fn record_binding_group(shape: BindingShape) -> Option<BindingGroupObservation> {
    let state = ObservationState::active()?;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.binding_groups_created += 1;
        add_shape(&mut inner.totals.binding_created, shape);
        inner.binding_groups_live += 1;
        add_shape(&mut inner.binding_live, shape);
    }
    Some(BindingGroupObservation { state, shape })
}

impl Drop for BindingGroupObservation {
    fn drop(&mut self) {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        inner.totals.binding_groups_reclaimed += 1;
        add_shape(&mut inner.totals.binding_reclaimed, self.shape);
        inner.binding_groups_live = inner
            .binding_groups_live
            .checked_sub(1)
            .expect("live binding-group count underflow");
        subtract_shape(&mut inner.binding_live, self.shape);
    }
}

fn add_shape(target: &mut BindingShape, value: BindingShape) {
    target.contexts += value.contexts;
    target.material_entries += value.material_entries;
    target.dispatch_slots += value.dispatch_slots;
    target.local_context_edges += value.local_context_edges;
    target.epoch_owners += value.epoch_owners;
    target.external_owner_edges += value.external_owner_edges;
}

fn subtract_shape(target: &mut BindingShape, value: BindingShape) {
    target.contexts = target
        .contexts
        .checked_sub(value.contexts)
        .expect("live binding-context count underflow");
    target.material_entries = target
        .material_entries
        .checked_sub(value.material_entries)
        .expect("live binding-material count underflow");
    target.dispatch_slots = target
        .dispatch_slots
        .checked_sub(value.dispatch_slots)
        .expect("live binding-slot count underflow");
    target.local_context_edges = target
        .local_context_edges
        .checked_sub(value.local_context_edges)
        .expect("live binding-edge count underflow");
    target.epoch_owners = target
        .epoch_owners
        .checked_sub(value.epoch_owners)
        .expect("live binding-epoch-owner count underflow");
    target.external_owner_edges = target
        .external_owner_edges
        .checked_sub(value.external_owner_edges)
        .expect("live external-binding-owner count underflow");
}

pub(crate) fn record_native_entry_binding_published(code_ptr: *const u8) {
    let state = COMPILE_SCOPES.with(|scopes| {
        scopes
            .borrow()
            .last()
            .and_then(Option::as_ref)
            .filter(|scoped| scoped.state.enabled.load(Ordering::Relaxed))
            .map(|scoped| Arc::clone(&scoped.state))
    });
    let Some(state) = state else {
        return;
    };
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let inserted = inner.entry_bindings.insert(code_ptr as usize);
    assert!(
        inserted,
        "observed native entry binding was published twice"
    );
    inner.totals.native_entry_bindings_published += 1;
}

pub(crate) fn record_native_entry_binding_reclaimed(code_ptr: *const u8) {
    let Some(state) = ObservationState::active() else {
        return;
    };
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if inner.entry_bindings.remove(&(code_ptr as usize)) {
        inner.totals.native_entry_bindings_reclaimed += 1;
    }
}
