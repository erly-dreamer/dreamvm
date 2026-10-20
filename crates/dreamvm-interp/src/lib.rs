//! Execute BEAM bytecode for one process at a time.
//!
//! This crate is the interpreter: it reduces lowered `DreamModule` instructions
//! against a process's registers and call stack, charging reductions and
//! returning a typed outcome when the process finishes, yields, parks, traps,
//! or raises. The scheduler drives the dispatcher and acts on each outcome.
//!
//! Most application authors do not use this crate directly. The embedding API
//! lives in `dreamvm-native` (`Vm`, `Node`); the scheduler that owns run queues
//! and process lifecycle lives in `dreamvm-sched`. This crate is for runtime
//! integrations that drive the instruction loop themselves, and for focused
//! tools and tests that run a single function without a full scheduler.
//!
//! # Driving execution
//!
//! Runtime integrations construct a resident [`ProcessImpl`] under its term
//! scope, then drive [`Dispatcher`] with the activated module generation and
//! call-scoped [`ProcessBifCtx`]. Scheduler-dependent outcomes require the
//! scheduler to retain and resume that resident. Application embedding should
//! use `Vm` from `dreamvm-native`.
//!
//! # Background: the BEAM dispatch loop
//!
//! BEAM code is a flat stream of instructions operating on a fixed set of
//! registers per process. The interpreter fetches each instruction, reads and
//! writes registers and the call stack, and advances the instruction pointer.
//! A reduction budget bounds how long a process may run before it yields back
//! to the scheduler. Operations that cannot complete synchronously (mailbox
//! waits, asynchronous BIFs, code loading) return a typed outcome that parks
//! the process until the scheduler can resume it.
//!
//! # Main entry points
//!
//! - [`ProcessImpl`] (aliased as [`Process`]): the execution state of one BEAM
//!   process: registers, call stack, catch frames, mailbox cursor, and
//!   reduction counter.
//! - [`Dispatcher`]: drives the instruction loop for a process slot and returns
//!   a [`DispatchStep`] outcome each time the process leaves the loop.
//! - [`ProcessBifCtx`]: call-scoped resident operations plus scheduler-owned
//!   VM services (code server, ETS, ports, timers, tracing) lent to the slot
//!   for one drive.
//!   This boundary also completes `ets:internal_request_all/0`: ETS supplies
//!   the directory snapshot, then the interpreter mints its request ref and
//!   queues the scheduler-count replies into the caller's mailbox.
//! - [`run`]: drives an existing process without preemption. Operations that
//!   park still require scheduler support.
//! - [`InterpError`]: the typed error at the public boundary.
//!
//! # Bit-syntax match failures
//!
//! A dynamic field size in `bs_get_binary2`, `bs_get_integer2`,
//! `bs_get_float2`, or `bs_skip_bits2` follows BEAM pattern-matching rules.
//! A non-small value, a negative value, or a `size * unit` product that does
//! not fit one machine word makes the pattern fail and selects its next
//! clause. It does not raise an interpreter error. Binary construction is a
//! different operation: an invalid construction size raises `badarg` or
//! `system_limit`, matching OTP.
//!
//! # Related crates
//!
//! - `dreamvm-native`: the public embedding API (`Vm`, `Node`).
//! - `dreamvm-sched`: owns run queues, process lifecycle, and the scheduler
//!   drive loop that invokes [`Dispatcher`].
//! - `dreamvm-ir`: defines the instruction set this crate executes.
//! - `dreamvm-loader`: parses and validates `.beam` files into modules.
//! - `dreamvm-gc`: collects garbage at the heap-handoff points the dispatcher
//!   yields to.
//! - `dreamvm-jit-cranelift`: offline object inspection uses the canonical
//!   interpreter cost model; generated code has no runtime entry here.
//!
//! # Runtime stance
//!
//! The interpreter is safe Rust (`unsafe_code = "forbid"`) and runs on the
//! scheduler thread. It is not sans-io: it mutates process state and calls into
//! scheduler-owned services through [`ProcessBifCtx`]. Generated executable
//! hooks and parked native frames are not part of this runtime boundary.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, RwLock};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_term::BifResolver as _;

use dreamvm_bif_traits::NifLoadTermDocumentSession as OwnedTermDocumentSession;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, NativeOutcome as SelectedNativeOutcome,
    NifLoadTermDocument, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope,
    TermScopeBackend,
};

use dreamvm_code_server::ActivatedModuleOperandRef;
use dreamvm_code_server::{
    ActivatedExecutionModule, CallableGenerationAdmission, CallableGenerationLease,
    CallablePurgeToken, PendingOnLoadExecutionLease, PrepareCallablePurge,
};

use dreamvm_error::{
    ExceptionFlags, OwnedExceptionTermRole, ResidentException, ResidentExceptionInstallMetadata,
};

use dreamvm_ets::{
    ResidentAcTabHostKey, ResidentAcTabHostQueryStep, ResidentEtsBinaryInfoCursor,
    ResidentEtsBinaryInfoProgress, ResidentEtsBinaryInfoRejection, ResidentEtsCreateFailure,
    ResidentEtsCreateOptions, ResidentEtsCreateRequest, ResidentEtsDeleteReceipt,
    ResidentEtsDirectorySnapshot, ResidentEtsHashTableQueryRoute,
    ResidentEtsHashTableSelectedRoute, ResidentEtsInfoItem, ResidentEtsInfoValue,
    ResidentEtsOrderedTableQueryStep, ResidentEtsPreparedCreate, ResidentEtsPublicHandle,
    ResidentEtsRawKeyCursor, ResidentEtsRawKeyRejection, ResidentEtsRegistry, ResidentEtsTable,
    ResidentEtsTableLookup, SelectedTraceBodyOutcome, SelectedTraceCallOpcode,
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceMatchCompileWorkspace,
    SelectedTraceMatchEvaluationWorkspace, SelectedTraceMatchProgram,
    SelectedTraceProgramNodeShape, SelectedTraceSemanticOperation, SelectedTraceSemanticRequest,
    SelectedTraceValueRecipeOpcode, SelectedTraceValueShape,
};
use dreamvm_ir::{
    BsConstructSegment, BsFieldFlags, BsMatchCommand, BsStartMode, DreamModule, ExtFunc, FReg,
    Instruction, Label, ModuleAtomIndex, ModuleValue, Operand, Register,
};

use dreamvm_ir::{ModuleTermIndex, PortableModuleTermRef};
#[cfg(feature = "test-observability")]
use dreamvm_native_code::{
    NativeBoundaryEvent, NativeBoundaryScope, NativeFunctionIdentity, NativeFunctionRole,
    NativeSourceLocation, SharedNativeDefinitionIdentity, enter_native_boundary_callsite_lazy,
    record_native_boundary_event,
};
use dreamvm_persistent_term::PersistentTermTable;
#[cfg(test)]
use dreamvm_process::ProcessTable;
use dreamvm_process::{DebugFuture, LocalPidKey, ProcessServices, ResidentOps};

use dreamvm_term::{
    ActivatedModuleLiteralSelection, ActivatedModuleLiteralSemanticCapability,
    ActivatedModuleLiteralTermRef, BinaryBuilder, BuiltTerm, CanonicalMapBuildBudget,
    ExecutionWord, LexicalFconvF64, LexicalFunctionArityArgument, LexicalTermClass,
    ModuleLiteralValueBatchPreparationRejection, OwnedBinaryBytes, OwnedBitstringBytes, OwnedTerm,
    PreparedGetMapElementsSelectionBatch, PreparedLexicalSemanticOperandRef,
    PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
    PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceProgress,
    PreparedLexicalSemanticWorkspaceRejection, PreparedMapUpdateCandidateSemanticProgress,
    PreparedMapUpdateCandidateSemanticWorkspace, PreparedMapUpdateFlatPromotion,
    PreparedMapUpdatePointRoute, PreparedMapUpdateResidentRootSet,
    PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanReceipt,
    PreparedMapUpdateSemanticPlanRejection, PreparedMapUpdateSourceKind,
    PreparedModuleLiteralValueBatch, PreparedResidentBinaryMatchSource,
    PreparedResidentBinaryMatchValue, PreparedTermBuildPlan, RegionSetExactImmediate,
    RegionSetExactProbe, RegionSetFunMetadata, RegionSetListItem, RegionSetListVisit,
    RegionSetPinnedTerm, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
    RegionSetTermRef, RegionSetWritableAppendMode, ResidentBinaryMatchFlags, SchedulerTermLease,
    TermBuilder,
};
use dreamvm_term::{AtomIndex, BifRef, Pid};
use erly_symbols::Atom;
use thiserror::Error;
mod error;
mod intercept;
mod resident;
pub use dispatch::bit_syntax::ResidentBinaryMatchRequest;
use dispatch::bit_syntax::{
    BinaryMatchDestinations, PreparedResidentBinaryMatchPlan, ResidentBinaryMatchAnswer,
    ResidentBinaryMatchOperation, publish_vm_match_cursor,
};
pub use error::InterpError;
use intercept::decode::{
    SelectedSendDesignator, SelectedVirtualFileTimeOption, classify_selected_trace_pattern_source,
    decode_selected_atom_list, decode_selected_boolean, decode_selected_charlist,
    decode_selected_charlist_ref, decode_selected_code_paths, decode_selected_integer_list_ref,
    decode_selected_pid, decode_selected_prepared_code_handles, decode_selected_send_designator,
    decode_selected_term_string, decode_selected_trace_pattern_flag,
    decode_selected_trace_pattern_meta_flag, decode_selected_trace_pattern_subject,
    decode_selected_virtual_file_time_option,
};
pub use intercept::service_intercepts::{
    InitArgs, InitStartedGate, ProcessCodeScan, resolve_dream_root, scan_process_code,
};
use intercept::service_intercepts::{
    InitGetArgumentAnswer, NetKernelResultAnswer, SystemInfoSequentialTracerAnswer, do_hibernate0,
    do_hibernate3, resolve_hibernate3, runtime_bif_may_intercept,
};
#[cfg(test)]
use intercept::service_intercepts::{code_module_status, read_module_for_code_api};
pub use resident::call_trace::{
    OwnedTracePatternStateRetirement, SelectedCallTraceRetirement, SelectedCallTraceScalarResult,
    SelectedTracePatternCompileHolder, SelectedTracePatternCompileOwner,
};
use resident::call_trace::{
    SelectedCallTraceEvaluationHolder, SelectedCallTraceEvaluationOwner, SelectedCallTraceInput,
    SelectedCallTraceInputFailure, SelectedCallTracePendingEmission, SelectedCallTracePrimitive,
    SelectedCallTracePurpose, SelectedCallTraceSource, SelectedTracePatternCompileState,
    SelectedTracePatternDispatch, SelectedTracePatternPlan,
};
pub use resident::data_ops::{
    PreparedUpdateRecordMaterializationTarget, PutRecordMaterializationFailure,
    PutRecordMaterializationRequest, SelectValMaterializationFailure,
    SelectValMaterializationRequest, UpdateRecordMaterializationFailure,
    UpdateRecordMaterializationRequest,
};
use resident::data_ops::{PutRecordBuildRecipe, PutRecordMaterializationKind};
pub use resident::ets::{
    ResidentEtsAction, ResidentEtsClearRetirementOwner, ResidentEtsClearRetirementState,
    ResidentEtsCounterCommitProgress, ResidentEtsDetachSource, ResidentEtsFailure,
    ResidentEtsHeirDataProjection, ResidentEtsOperation, ResidentEtsRequest,
};
use resident::ets::{
    ResidentEtsBinaryInfoStart, ResidentEtsCandidateContinuation, ResidentEtsCounter,
    ResidentEtsCounterOperation, ResidentEtsCounterPhase, ResidentEtsCounterSourceRetirement,
    ResidentEtsDeleteRoute, ResidentEtsElementProjection, ResidentEtsEndpointCompare,
    ResidentEtsEndpointMode, ResidentEtsEndpointStep, ResidentEtsFoldCursor,
    ResidentEtsFoldSentinel, ResidentEtsHolder, ResidentEtsInsertRoute, ResidentEtsMatchResultStep,
    ResidentEtsPagePattern, ResidentEtsPagination, ResidentEtsPaginationRequest,
    ResidentEtsPointRetirement, ResidentEtsSetOptionsPhase, ResidentEtsSetOptionsSource,
    ResidentEtsStage, ResidentEtsTerminal, parse_resident_ets_create_options,
    parse_resident_ets_page_header, parse_resident_ets_set_option, resolve_resident_ets_locator,
    retire_resident_ets_source_stage, selected_public_ets_operation,
};
#[cfg(test)]
use resident::exception::ResidentExceptionRootSelectionKind;
#[cfg(feature = "test-observability")]
pub use resident::exception::test_resident_catch_handler_builds_value;
pub use resident::exception::{
    OwnedUncaughtException, ResidentCaughtExceptionFromTerminal, ResidentExceptionFromMark,
    ResidentExceptionMaterializationFailure, ResidentExceptionMaterializationRequest,
    ResidentExceptionRootSelection, ResidentExceptionUncaughtTerminal,
    ResidentExceptionUnwindDisposition, ResidentExceptionUnwindFailure,
    ResidentExceptionUnwindRequest,
};
use resident::exception::{
    PendingResidentExceptionMaterialization, PendingResidentExceptionUnwind,
    ResidentCallFunExceptionKind, ResidentExceptionUnwindTarget, ResidentStacktraceFrame,
    normalize_captured_boot_tail,
};
use resident::introspect::{
    ModuleInfoDispatchSite, ModuleInfoKey, ResidentModuleInfoCohort, prepare_module_info_literals,
};
pub use resident::introspect::{
    ModuleInfoMaterializationRequest, PreparedResidentModuleInfoTarget,
    ResidentIntrospectSourcePartition, ResidentModuleInfoResultPartition,
    SelectedIntrospectDictionarySnapshot, SelectedIntrospectExecutionSnapshot,
    SelectedIntrospectParsedKey, SelectedIntrospectParsedRequest,
    prepare_process_dictionary_introspection,
};
pub use resident::lexical::SchedulerInfo;
use resident::lexical::{
    charge_lexical_semantic_work, map_map_update_semantic_plan_failure, resident_lexical_word,
    shared_selected_equality, with_lexical_operand,
};
pub use resident::map::{
    GetMapElementsFailureSettlement, GetMapElementsSemanticRootAdmission,
    GetMapElementsSettlementAction, GetMapElementsSettlementFailure,
    GetMapElementsSettlementRequest, MapUpdateActivatedOperandAdmission,
    MapUpdateFailureSettlement, MapUpdateSemanticRootAdmission, MapUpdateSettlementAction,
    MapUpdateSettlementFailure, MapUpdateSettlementProgress, MapUpdateSettlementRequest,
    ResidentMapUpdateOperation,
};
use resident::map::{
    GetMapElementsOpcodeProgress, MapUpdateSemanticRootFulfillmentState,
    ResidentGetMapElementsHolder, ResidentMapQueryBifOperation, ResidentMapQueryKind,
    ResidentMapUpdateCompletion, ResidentMapUpdateExceptionKind, ResidentMapUpdateHolder,
    ResidentMapUpdateOperandLocus, ResidentMapUpdateSelection, ResidentMapUpdateStage,
};
pub use resident::nif_init::{
    ResidentCodeMutationRetirement, ResidentNifInitCallback, ResidentNifInitEffect,
    ResidentNifInitFailure, ResidentNifInitProgressStage, ResidentNifInitRequest,
    ResidentNifInitResultReceipt, ResidentNifInitTerminal, ResidentTraceRetirement,
};
use resident::nif_init::{ResidentNifInitHolder, ResidentNifInitStage, ResidentTraceSource};
pub use resident::persistent_term::{
    PreparedResidentPersistentTermPointTarget, ResidentPersistentTermAction,
    ResidentPersistentTermFailure, ResidentPersistentTermOperation,
    ResidentPersistentTermPointSources, ResidentPersistentTermRequest,
};
use resident::persistent_term::{
    ResidentPersistentTermHolder, ResidentPersistentTermReadySources, ResidentPersistentTermStage,
};
pub use resident::port::{
    ArmedResidentPortSettlementRequest, PreparedResidentPortArgumentDetach,
    PreparedResidentPortArgumentPin, ResidentPortCallRecipe, ResidentPortSettlementRequest,
    ResidentPortTarget, ResidentYieldingPortableHashAdvance, prepare_classic_birth_recipe,
};
use resident::port::{
    ResidentCompletedReturnHolder, ResidentPortSourceHolder, ResidentPortSourceStage,
    ResidentYieldingPortableHash, selected_port_bang_operation, selected_socket_backend_wrapper,
};
use resident::send::{
    SelectedSendHolder, SelectedSendOptionsHolder, SelectedSendOptionsStep, SelectedSendReturnRole,
    SelectedSendSite, SelectedSendState,
};
pub use resident::stateless_bif::{
    PreparedResidentStatelessBifTarget, ResidentBifTarget, ResidentInitNotificationRetirement,
    ResidentStatelessBifFailure, ResidentStatelessBifInvocation, ResidentStatelessBifOnceTerminal,
    ResidentStatelessBifRequest, ResidentStatelessBifSite, ResidentStatelessBifStagedTerminal,
    ResidentStatelessBifTermBackend,
};
use resident::stateless_bif::{
    ResidentInitNotification, ResidentStatelessBifCallBackend, ResidentStatelessBifCohort,
    ResidentStatelessBifInlineAdmission, ResidentStatelessBifTerminal, TraceSessionSourceSlots,
};
use resident::writable::{
    ResidentWritableBuildFailure, ResidentWritableConstructionHolder,
    ResidentWritableConstructionStage, ResidentWritableFailureOffender,
    ResidentWritableOperandLocus, visit_resident_writable_segment_operands,
};
pub use resident::writable::{
    WritableConstructionActivatedSource, WritableConstructionBuildResultPartition,
    WritableConstructionFinishDisposition, WritableConstructionLeadingAppend,
    WritableConstructionPhaseOne, WritableConstructionPostAppendOutcome,
    WritableConstructionPreparation, WritableConstructionSettlementFailure,
    WritableConstructionSettlementRequest, WritableInitializationFailure,
    WritableInitializationRequest,
};
pub use resident::yielding::{
    PreparedYieldingBuildTarget, PreparedYieldingMapSnapshotBatch, PreparedYieldingMapSnapshotStep,
    YieldingBuildResultPartition, YieldingMapSnapshotBatchResultPartition,
    YieldingMapSnapshotReservation, YieldingMapSnapshotResultPartition,
    YieldingMapSnapshotSemanticRootAdmission, YieldingSemanticPairReservation,
    YieldingSemanticPairRootAdmission, YieldingSemanticPairRootAdmissionOutcome,
    YieldingSemanticPairRootPairAdmission,
};
use resident::yielding::{
    PreparedYieldingBuildTargetKind, ResidentYieldingBif, ResidentYieldingBifOrigin,
    ResidentYieldingMapSnapshotSlab, ResidentYieldingMapSnapshotSlot,
    ResidentYieldingParkedPurpose, ResidentYieldingTraceChange, ResidentYieldingTraceChangePurpose,
};
pub use resident_owner_transfer::custody::{
    ArmedResidentPortSettlementRequestTransfer, InterpErrorForward, InterpErrorInverse,
    InterpErrorTransfer, PreparedResidentStatelessBifTargetTransfer,
    ProcessImplOwnerRestoreRejection, ProcessImplOwnerRollbackStorage, ProcessImplOwnerTransfer,
    ProcessImplOwnerTransferStorage, ResidentCodeMutationRetirementForward,
    ResidentCodeMutationRetirementInverse, ResidentCodeMutationRetirementTransfer,
    ResidentEtsClearRetirementOwnerForward, ResidentEtsClearRetirementOwnerInverse,
    ResidentEtsClearRetirementOwnerTransfer, ResidentPortSettlementRequestTransfer,
    ResidentProcessBifCallTransfer, ResidentStatelessBifRequestRestoreStorage,
    ResidentStatelessBifRequestTransfer, ResidentStatelessBifRequestTransferStorage,
    WritableConstructionSettlementRequestTransfer, WritableInitializationRequestTransfer,
};

#[doc(hidden)]
pub type ProcessWord = ExecutionWord;

// The original operand walk borrows a pure resolver for literal immediates.
type LiteralImmediateResolver<'resolver> = dyn Fn(&ModuleValue) -> Option<ProcessWord> + 'resolver;

#[cfg(feature = "test-observability")]
fn enter_external_callsite(
    module: &ExecutionModuleDispatchBorrow,
    ip: usize,
    dest: &ExtFunc,
) -> Option<NativeBoundaryScope> {
    Some(enter_native_boundary_callsite_lazy(|| {
        let function = module.function_at_ip(ip)?;
        let definition = SharedNativeDefinitionIdentity::new(
            module.metadata.source_identity,
            NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry),
        );
        let offset = u64::try_from(ip).expect("BEAM instruction offset must fit u64");
        Some((
            definition,
            NativeSourceLocation::BeamInstruction { offset },
            module.atom(dest.module).atom().as_str(),
            module.atom(dest.function).atom().as_str(),
            dest.arity,
        ))
    }))
}

mod code_service;
mod resident_owner_transfer;
mod selected_native_entry;
#[doc(hidden)]
pub use dreamvm_native_statepoint::TermControlPlan;
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub use selected_native_entry::with_native_scoped_caller_admission_refusal;
pub use selected_native_entry::{
    NativeBinaryStep, NativeExternalCallerRetirement, NativeIntegerBank, NativeIntegerBankResume,
    NativeIntegerFrame, NativeIntegerParent, NativeIntegerSlot, NativeLocalCallContextLoan,
    NativeLocalCallEntryMode, NativeLocalCallEntryProbe, NativeLocalCallEntryRefusal,
    NativeLocalCallEntryRequest, NativeLocalCallKind, NativeLocalCallLoan, NativeLocalCallReader,
    NativeTermControlInvocationEscape, NativeTermControlInvocationScope, NativeTermControlLoan,
    NativeTermControlResult, NativeTermControlStep, NativeTermReturnRequest,
};
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
pub use selected_native_entry::{
    NativePreparedCallExtOutcome, NativePreparedCountersAddScope,
    NativePreparedEffectLoopCalloutKind, NativePreparedEffectLoopCalloutOutcome,
    NativePreparedEffectLoopEntryReceipt, NativePreparedEffectLoopLoan,
    NativePreparedEffectLoopSourceReceipt, with_native_prepared_counters_add_scope,
};

mod selected_atomic_load;
mod selected_atomic_load_input;
mod selected_process_flag;
#[doc(hidden)]
pub use code_service::BootLoadOrigin;

mod selected_rustler_call;

use selected_rustler_call::ResidentRustlerCallHolder;

pub use selected_rustler_call::{ResidentRustlerCallCompletion, ResidentRustlerCallInvocation};
// Not gated on `test-observability`. `ProcessBifCtx` names this module in a
// field that scheduler crates fill in with a struct literal, and a struct's
// field set may not depend on a feature its constructors cannot observe. See
// the `code_service_observation` field for the full reasoning.
#[doc(hidden)]
pub mod code_service_observation;
pub mod cpu_topology;
mod dispatch;
mod dispatch_gates;
use dispatch_gates::{DispatchGateParts, DispatchGates};
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub mod dispatch_observation;
mod dispatch_trace;
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub mod map_update_observation;

mod selected_receive_trace_match;

mod selected_call_trace;

/// Runtime settlement of canonical TRACE evaluator requests over detached input.
/// The original call or message transaction owns progress and publication.
#[doc(hidden)]
pub mod selected_trace_expression {
    pub use super::selected_call_trace::{
        ExpressionBuild, ExpressionBuildTransfer, ExpressionContext, ExpressionPrimitive, Failure,
        Progress, SourceCache, SourceRequest, SourceRequestTransfer,
    };
}
mod selected_trace_primitive;
#[doc(hidden)]
pub use selected_trace_primitive::{invoke_selected_trace_primitive, start_selected_trace_action};

mod selected_match_spec_test;
use selected_match_spec_test::{
    MatchSpecDiagnosticPhase, MatchSpecDiagnosticRender, SelectedMatchSpecOwner,
    SelectedMatchSpecStage,
};
pub use selected_match_spec_test::{
    SelectedMatchSpecExpressionBuild, SelectedMatchSpecSourceFailure,
    SelectedMatchSpecSourceRequest, SelectedMatchSpecTerminalBuild,
    SelectedMatchSpecTerminalBuildKind,
};

mod selected_ets_cold_holder;
mod selected_stateless_cold_holder;
use selected_ets_cold_holder::ResidentEtsOwner;
use selected_stateless_cold_holder::{
    ResidentStatelessBifOwner, StatelessRetirement, StatelessVacantStorage,
};
mod selected_ets_counter;
mod selected_ets_delete;
mod selected_ets_fix_operation;

mod selected_ets_fixation;
mod selected_ets_insert;
mod selected_ets_page_bounds;

mod selected_init_loaded;

mod selected_config_fd;

#[doc(hidden)]
pub use selected_config_fd::{InitConfigFdSourceAction, InitConfigFdStatus};

/// Cache host facts needed by `erlang:system_info/1` before BEAM work starts.
#[doc(hidden)]
pub fn warm_host_system_info() {
    dispatch::runtime_system_info::warm_host_system_info();
}

/// The build type reported by this compiled interpreter.
///
/// Compatibility launchers use this value so their executable-selection
/// checks cannot drift from `erlang:system_info(emu_type)` under custom Cargo
/// profiles.
pub use dispatch::runtime_system_info::compiled_emulator_type;
/// Prepare the cached detected CPU topology for a rooted destination build.
#[doc(hidden)]
pub use dispatch::runtime_system_info::prepare_detected_cpu_topology;
/// Prepare the cached detected internal CPU topology for a rooted destination build.
#[doc(hidden)]
pub use dispatch::runtime_system_info::prepare_detected_internal_cpu_topology;
/// Prepare host information directly for the selected caller heap.
#[doc(hidden)]
pub use dispatch::runtime_system_info::prepare_system_info_host;
/// Prepare interpreter-owned version and term word ABI metadata.
#[doc(hidden)]
pub use dispatch::runtime_system_info::prepare_system_info_identity;

/// Prepare an immutable native diagnostic page for the exact caller heap.
#[doc(hidden)]
pub use dispatch::runtime_native_info::{
    SelectedNativeInfoBuild, SelectedNativeInfoMetadata, prepare_selected_native_info_page,
    resume_selected_native_info_lens, resume_selected_native_info_page,
};

#[doc(hidden)]
pub use code_service::{
    AtomicLoadInput, CodeService, CodeServiceBinary, CodeServiceHandle, CodeServiceOperation,
    ModuleStatusRequest, RELEASE_INSTALL_CHECK_MARKER, RELEASE_INSTALL_CONTINUE,
    RELEASE_INSTALL_MISMATCH,
};
#[doc(hidden)]
pub use code_service::{
    LOAD_BINARY_PURGE_REQUIRED_MARKER, LoadBinaryPurgeClient, LoadBinaryPurgeDecision,
    LoadBinaryPurgeService, load_binary_purge_control,
};

use dispatch_trace::{
    DispatchOutcome, TracePidGuard, trace as trace_dispatch, trace_call_ext_intercept,
};

pub use dispatch_trace::{trace_autoload_entry, trace_autoload_error, trace_autoload_exit};

#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub use dispatch::binary::{
    BsMatchObservability, BsMatchObservabilityEvent, bs_match_observability_snapshot,
    record_bs_match_observability, reset_bs_match_observability,
};
#[cfg(test)]
use intercept::service_intercepts::derive_otp_root_from_code_path;
#[cfg(test)]
use intercept::service_intercepts::dispatch_net_kernel;
#[cfg(test)]
use resident::call_trace::selected_trace_pattern_call_cost_already_paid;
#[cfg(test)]
use resident::lexical::classify_resident_lexical_capacity_reservation;
#[cfg(test)]
use resident::lexical::shared_selected_semantic_pair;

/// The ERTS version string DREAM reports -- the single source of truth behind
/// `erlang:system_info(version)` (the `version` arm of
/// `dispatch::runtime_system_info`). Exposed so non-interpreter surfaces that
/// must speak the same ERTS version (e.g. the CLI's ERTS BREAK-menu `(v)ersion`
/// key, which mirrors `erts/emulator/beam/break.c::do_break`) read it here
/// rather than hardcoding a second copy that drifts on the next OTP bump.
pub fn pinned_erts_version() -> &'static str {
    dispatch::runtime_system_info::PINNED_ERTS_VERSION
}

#[cfg(feature = "test-observability")]
std::thread_local! {
    static TEST_NEXT_DIRECT_PORT_CALL_ARM_REFUSAL: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(feature = "test-observability")]
fn take_test_direct_port_call_arm_refusal() -> bool {
    TEST_NEXT_DIRECT_PORT_CALL_ARM_REFUSAL.with(|armed| armed.replace(false))
}

/// Refuse the next valid direct-port call immediately before its continuation
/// credit would be armed.
///
/// This test-only seam leaves invalid requests unable to consume the one-shot
/// and changes no terminal, tail latch, or request ownership before refusal.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_arm_direct_port_call_refusal() {
    TEST_NEXT_DIRECT_PORT_CALL_ARM_REFUSAL.with(|armed| {
        assert!(
            !armed.replace(true),
            "a direct-port call arm refusal is already armed"
        );
    });
}

/// The full OTP release DREAM's compatibility surface targets.
pub fn pinned_otp_version() -> &'static str {
    dispatch::runtime_system_info::PINNED_OTP_VERSION
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentActivatedOperandOwner {
    Execution,
    Definition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResidentActivatedOperandCoordinate {
    owner: ResidentActivatedOperandOwner,
    value: ModuleValue,
}

fn prepare_resident_module_literal_batch<I>(
    execution_owner: &ExecutionModuleDispatchBorrow,
    definition_owner: Option<&ExecutionModuleDispatchBorrow>,
    coordinates: I,
    lease: &SchedulerTermLease,
) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection>
where
    I: ExactSizeIterator<Item = ResidentActivatedOperandCoordinate>,
{
    let coordinate_count = coordinates.len();
    if coordinate_count == 0 {
        return Ok(PreparedModuleLiteralValueBatch::empty());
    }
    let mut selections = Vec::<ActivatedModuleLiteralSelection<'_>>::new();
    selections
        .try_reserve_exact(coordinate_count)
        .map_err(|_| ModuleLiteralValueBatchPreparationRejection::Storage)?;
    if selections.capacity() != coordinate_count {
        return Err(ModuleLiteralValueBatchPreparationRejection::Storage);
    }
    for coordinate in coordinates {
        let owner = match coordinate.owner {
            ResidentActivatedOperandOwner::Execution => execution_owner,
            ResidentActivatedOperandOwner::Definition => {
                definition_owner.ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)?
            }
        };
        selections.push(
            owner
                .activated_module()
                .operand(&coordinate.value)
                .map_err(|_| ModuleLiteralValueBatchPreparationRejection::InvalidRole)?
                .into_selection(),
        );
    }
    ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        selections, lease,
    )
}

enum ResidentRecordFieldSource {
    Existing(ProcessWord),
    Activated {
        owner: ResidentActivatedOperandOwner,
        value: ModuleValue,
    },
}

// ---------------------------------------------------------------------------
// ProcessBifCtx
// ---------------------------------------------------------------------------

/// Scheduler-provided facts about the process currently running this slot.
///
/// These are sampled once at schedule-in while the scheduler holds the exact
/// resident lease. The dispatcher can then take the ordinary no-work path
/// without cloning its pid and reprobing resident state at slot entry. `None`
/// on `ProcessBifCtx` means "constructed/non-scheduler context"; in that case
/// the dispatcher uses the semantic resident-operation fallback for test and
/// direct-call paths.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunningSlotContext {
    /// Apply an already-installed direct-kill signal before any bytecode.
    ///
    /// Selected semantic Service keeps ordinary ingress behind its same-IP
    /// barrier, but a high-priority terminal prefix may dominate. The
    /// scheduler sets this only after that prefix has been committed into the
    /// resident signal queue.
    pub drain_high_priority_signals_before_dispatch: bool,

    /// Whether this process had system-task code checks waiting for its
    /// interpreter-owned execution state at schedule-in.
    pub pending_system_code_checks: bool,
    /// Whether this process was resuming a parked `code:purge` / `soft_purge`
    /// live-frame scan at schedule-in.
    pub pending_purge_scan: bool,
    /// Whether the parked purge is hard. The signal-interrupt path leaves exits
    /// queued for this case so the caller-owned completion state cannot be
    /// abandoned before every victim is reaped.
    pub pending_hard_purge: bool,
}

impl RunningSlotContext {
    /// Whether any scheduler-entry rare work is pending for this slot.
    #[inline]
    pub fn has_rare_entry_work(self) -> bool {
        let pending_introspect = false;
        pending_introspect || self.pending_system_code_checks || self.pending_purge_scan
    }
}

/// Stable identity of the process running the current scheduler slot.
///
/// The safe-Rust analog of OTP's `c_p`: the scheduler installs the running
/// pid plus its packed local key once at slot construction, and the hot
/// receive/send ops read current-process state through short ResidentOps
/// borrows of the validated current projection.
///
/// No `&mut Process`, `&mut Inbox`, `NonNull`, or raw process pointer is
/// cached here: the scheduler's scoped resident capability owns the mutable
/// borrow, so only the identity is stable here. Every access re-borrows the
/// process through the scheduler's current resident scope. Generic pid
/// operations retain ordinary routing for peers.
///
/// The pid is held as a per-slot borrow, not an owned clone: the scheduler
/// already owns the running pid for the slot's duration, so borrowing it avoids
/// a VM-domain `Arc` bump on every slot (including pure-compute slots that never
/// touch send/receive) and enforces that the identity cannot outlive the slot.
/// Consumers reach the slot pid at its `'a` lifetime
/// in the receive/send handlers; the rare site that
/// needs an owned pid (`op_send`'s sender identity) clones on demand.
#[derive(Clone, Debug)]
pub struct CurrentProcessSlot<'a> {
    /// Full pid of the running process (node atom + id/serial/creation),
    /// borrowed from the scheduler for the slot's duration.
    pub pid: &'a dreamvm_term::Pid,
    /// Packed local pid key. Non-optional: a process running a scheduler slot
    /// is always local to this node, so its key is always derivable -- the
    /// "no current process" case is the outer `Option<CurrentProcessSlot>` being
    /// `None` (constructed / non-scheduler contexts), not a missing key. Keeping
    /// this flat lets the hot current-process lookups branch once (present vs
    /// absent), matching the pre-slot `Option<LocalPidKey>` cost.
    pub key: &'a LocalPidKey,
}

/// A pending message-wake accumulated during a slot and drained by the
/// scheduler after `run_one`.
///
/// `preflipped` carries the classified-wake hint from the resident-local fast
/// send: when the delivering path already found
/// the target parked in `receive`, flipped it to `Runnable`, and read its
/// scheduler priority, it records `Some(prio)` here so the scheduler enqueues it
/// without re-entering resident state. `None` means every non-fast wake producer
/// (monitor / port / debugger / worker shims and the slow send path) -- leaves
/// the drain resolves eligibility and the status transition through the owner.
///
/// A single ordered `Vec<Wake>` (rather than two parallel channels) keeps wake
/// ordering byte-identical to the pre-classification `Vec<Pid>` drain: a slot
/// that mixes preflipped and plain wakes drains them in exact push order.
#[derive(Clone, Debug)]
pub struct Wake {
    /// The process to (re-)enqueue.
    pub pid: dreamvm_term::Pid,
    /// `Some(priority)` iff the delivering path preflipped the target to
    /// `Runnable` and read this priority; `None` leaves the drain to resolve it.
    pub preflipped: Option<dreamvm_process::ProcessPriority>,
}

impl Wake {
    /// A wake whose eligibility the scheduler resolves at drain time.
    #[inline]
    pub fn plain(pid: dreamvm_term::Pid) -> Self {
        Self {
            pid,
            preflipped: None,
        }
    }

    /// A wake the delivering path already flipped to `Runnable`, carrying the
    /// priority it read so the drain enqueues without a second table lookup.
    #[inline]
    pub fn preflipped(pid: dreamvm_term::Pid, prio: dreamvm_process::ProcessPriority) -> Self {
        Self {
            pid,
            preflipped: Some(prio),
        }
    }
}

/// Borrowed production or owned test binding for narrow process services.
#[doc(hidden)]
pub enum ProcessServicesCtx<'a> {
    /// Production slot borrowing the handle rooted by runtime assembly.
    Borrowed(&'a ProcessServices),
    /// Unit-test context that owns its narrow service handle.
    #[cfg(test)]
    Owned(ProcessServices),
}

impl std::ops::Deref for ProcessServicesCtx<'_> {
    type Target = ProcessServices;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(services) => services,
            #[cfg(test)]
            Self::Owned(services) => services,
        }
    }
}

impl<'a> From<&'a ProcessServices> for ProcessServicesCtx<'a> {
    fn from(services: &'a ProcessServices) -> Self {
        Self::Borrowed(services)
    }
}

/// Interpreter-owned native entries that exist only in the ordered intercept
/// chain rather than in one of the BIF dispatch tables.
///
/// This descriptor list is both the admission authority used by
/// [`Dispatcher::run_intercept_chain`] and the enumerable inventory used to
/// construct a VM's hidden native-entry catalog. Keeping those two consumers
/// on the same rows prevents direct process entry from drifting away from the
/// ordinary `CallExt` intercept surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeEntryInterceptKind {
    Apply2,
    Apply3,
    Send,
}

#[derive(Debug, Clone, Copy)]
struct NativeEntryIntercept {
    module: &'static str,
    function: &'static str,
    arity: u32,
    kind: NativeEntryInterceptKind,
}

const NATIVE_ENTRY_INTERCEPTS: [NativeEntryIntercept; 5] = [
    NativeEntryIntercept {
        module: "erlang",
        function: "apply",
        arity: 2,
        kind: NativeEntryInterceptKind::Apply2,
    },
    NativeEntryIntercept {
        module: "erlang",
        function: "apply",
        arity: 3,
        kind: NativeEntryInterceptKind::Apply3,
    },
    NativeEntryIntercept {
        module: "erlang",
        function: "send",
        arity: 2,
        kind: NativeEntryInterceptKind::Send,
    },
    NativeEntryIntercept {
        module: "erlang",
        function: "send",
        arity: 3,
        kind: NativeEntryInterceptKind::Send,
    },
    NativeEntryIntercept {
        module: "erlang",
        function: "!",
        arity: 2,
        kind: NativeEntryInterceptKind::Send,
    },
];

fn native_entry_intercept_kind(
    module: &str,
    function: &str,
    arity: u32,
) -> Option<NativeEntryInterceptKind> {
    NATIVE_ENTRY_INTERCEPTS
        .iter()
        .find(|entry| entry.module == module && entry.function == function && entry.arity == arity)
        .map(|entry| entry.kind)
}

/// Iterate the exact intercept-only MFA surface admitted by the interpreter.
///
/// Rows retain their ordinary intercept-chain precedence. Catalog construction
/// uses only their identities; execution re-enters the same `CallExt` funnel,
/// where this authority selects the body in the declared order.
#[doc(hidden)]
pub fn iter_native_entry_intercept_mfas() -> impl Iterator<Item = (&'static str, &'static str, u32)>
{
    NATIVE_ENTRY_INTERCEPTS
        .iter()
        .map(|entry| (entry.module, entry.function, entry.arity))
        .chain(
            SELECTED_PUBLIC_ETS_ENTRIES
                .iter()
                .flat_map(|&(function, arities, _)| {
                    arities.iter().filter_map(move |&arity| {
                        dreamvm_bif_erlang::is_canonical_bif("ets", function, arity)
                            .then_some(("ets", function, arity))
                    })
                }),
        )
}

#[cfg(test)]
mod native_entry_intercept_inventory_tests;

// One descriptor source for ordinary selected ETS dispatch and native
// process-entry admission. Only canonical OTP BIFs enter the native catalog;
// higher-level BEAM wrappers keep their original loaded entry generation.
const SELECTED_PUBLIC_ETS_ENTRIES: &[(&str, &[u32], ResidentEtsOperation)] = &[
    ("new", &[2], ResidentEtsOperation::New),
    ("all", &[0], ResidentEtsOperation::All),
    (
        "internal_request_all",
        &[0],
        ResidentEtsOperation::InternalRequestAll,
    ),
    ("info", &[1, 2], ResidentEtsOperation::Info),
    ("whereis", &[1], ResidentEtsOperation::Whereis),
    ("rename", &[2], ResidentEtsOperation::Rename),
    ("setopts", &[2], ResidentEtsOperation::SetOptions),
    ("safe_fixtable", &[2], ResidentEtsOperation::Fixation),
    ("first", &[1], ResidentEtsOperation::RawFirst),
    ("last", &[1], ResidentEtsOperation::RawLast),
    ("next", &[2], ResidentEtsOperation::RawNext),
    ("prev", &[2], ResidentEtsOperation::RawPrevious),
    ("slot", &[2], ResidentEtsOperation::Slot),
    ("first_lookup", &[1], ResidentEtsOperation::FirstLookup),
    ("last_lookup", &[1], ResidentEtsOperation::LastLookup),
    ("next_lookup", &[2], ResidentEtsOperation::NextLookup),
    ("prev_lookup", &[2], ResidentEtsOperation::PreviousLookup),
    ("delete", &[1], ResidentEtsOperation::DeleteTable),
    (
        "internal_delete_all",
        &[2],
        ResidentEtsOperation::ClearObjects,
    ),
    ("lookup", &[2], ResidentEtsOperation::Lookup),
    ("lookup_element", &[3], ResidentEtsOperation::LookupElement),
    (
        "lookup_element",
        &[4],
        ResidentEtsOperation::LookupElementDefault,
    ),
    ("member", &[2], ResidentEtsOperation::Member),
    ("take", &[2], ResidentEtsOperation::Take),
    ("delete", &[2], ResidentEtsOperation::DeleteKey),
    ("delete_object", &[2], ResidentEtsOperation::DeleteObject),
    ("update_element", &[3], ResidentEtsOperation::UpdateElement),
    (
        "update_element",
        &[4],
        ResidentEtsOperation::UpdateElementDefault,
    ),
    ("update_counter", &[3], ResidentEtsOperation::UpdateCounter),
    (
        "update_counter",
        &[4],
        ResidentEtsOperation::UpdateCounterDefault,
    ),
    ("give_away", &[3], ResidentEtsOperation::GiveAway),
    ("insert", &[2], ResidentEtsOperation::Insert),
    ("insert_new", &[2], ResidentEtsOperation::InsertNew),
    ("foldl", &[3], ResidentEtsOperation::FoldLeft),
    ("foldr", &[3], ResidentEtsOperation::FoldRight),
    ("match_object", &[2], ResidentEtsOperation::MatchObject),
    ("match_object", &[1, 3], ResidentEtsOperation::Select),
    ("match", &[2], ResidentEtsOperation::Match),
    ("match", &[1, 3], ResidentEtsOperation::Select),
    ("select", &[1, 2, 3], ResidentEtsOperation::Select),
    (
        "select_reverse",
        &[1, 2, 3],
        ResidentEtsOperation::SelectReverse,
    ),
    ("select_replace", &[2], ResidentEtsOperation::SelectReplace),
    (
        "match_spec_compile",
        &[1],
        ResidentEtsOperation::CompileMatchSpec,
    ),
    ("match_spec_run_r", &[3], ResidentEtsOperation::RunMatchSpec),
    (
        "is_compiled_ms",
        &[1],
        ResidentEtsOperation::IsCompiledMatchSpec,
    ),
    ("select_count", &[2], ResidentEtsOperation::SelectCount),
    (
        "internal_select_delete",
        &[2],
        ResidentEtsOperation::SelectDelete,
    ),
];

/// Read-only lookup into one VM's hidden activated native-entry catalog.
///
/// The scheduler owns the immutable catalog. The interpreter receives only
/// this canonical MFA query, never table enumeration, raw portable modules, or
/// loaded-code registry authority.
#[doc(hidden)]
pub trait NativeEntryLookup: Send + Sync {
    /// Resolve an exact canonical MFA to its activated module and entry IP.
    fn lookup_native_entry(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Option<(Arc<ActivatedExecutionModule>, usize)>;
}

/// Scheduler-owned context threaded into process-aware BIF dispatch.
///
/// Carries resident-process authority and the calling process's narrower slot
/// services. Passed into `dispatch_loop` as `Option<&mut ProcessBifCtx>` so
/// callers that do not need process BIFs (for example unit tests and
/// `call_function`) can pass `None` and pay no overhead.
pub struct ProcessBifCtx<'a> {
    /// Call-scoped semantic resident effects for this scheduler slot.
    pub resident_ops: ResidentOps<'a>,
    /// Sole call-scoped lender for selected process-BIF argument reads.
    ///
    /// This is the same current-process scope bound into `resident_ops`, not a
    /// second heap or compatibility authority. Its dynamic borrow excludes a
    /// lexical argument view from overlapping semantic heap mutation.
    #[doc(hidden)]
    pub term_context: Option<&'a dreamvm_process::ProcessTermContext<'a>>,
    /// Task-cold semantic workspace joined to this exact scheduler lease.
    ///
    /// The Task-owned workspace and the RunLease-local one-read flag stay
    /// inside the process-BIF context so a non-suspending inline import
    /// reborrows the same authority instead of constructing a nested semantic
    /// session. No replayable read receipt is stored. Standalone contexts
    /// retain `None` and fail closed when selected bytecode requests a
    /// semantic read.
    #[doc(hidden)]
    pub lexical_semantics: Option<ProcessBifLexicalSemantics<'a>>,
    /// VM identity and registered-name authority for this slot.
    ///
    /// Production contexts borrow the handle rooted by the scheduler kernel,
    /// so building a context performs no shared-handle clones. This capability
    /// cannot inspect resident state, liveness, routing, or wake queues.
    #[doc(hidden)]
    pub services: ProcessServicesCtx<'a>,
    /// Exact VM trace and sequential-trace registries for this scheduler slot.
    ///
    /// Selected trace consumers require this explicit capability. Constructed
    /// contexts keep `None` and fail closed instead of consulting ambient TLS.
    #[doc(hidden)]
    pub vm_registries: Option<&'a dreamvm_bif_erlang::VmRegistries>,
    /// Identity of the process running this interpreter slot (pid + packed
    /// local key). `None` in constructed / non-scheduler contexts (unit tests,
    /// direct `call_function`), where the hot ops fall back to the interpreter
    /// process's own pid.
    pub current_process: Option<CurrentProcessSlot<'a>>,
    /// Slot-local facts about the currently running process.
    pub running_slot: Option<RunningSlotContext>,
    /// Table of process-aware BIF bodies.
    pub process_bif_table: &'a ProcessBifTable,
    /// VM-private activated native-entry lookup for direct MFA re-entry.
    ///
    /// Production scheduler slots always provide this. Constructed contexts
    /// may omit it, in which case hibernate resolution can enter only ordinary
    /// loaded bytecode.
    #[doc(hidden)]
    pub native_entry_lookup: Option<&'a dyn NativeEntryLookup>,
    /// Atom table shared between the scheduler and ProcessState.
    ///
    /// Required by the signal drain loop to construct EXIT and DOWN message
    /// terms (`{'EXIT', From, Reason}` and `{'DOWN', Ref, process, Pid,
    /// Reason}`). Carried here rather than as a separate parameter so the
    /// `dispatch_loop` signature stays stable.
    pub atom_table: &'a AtomTable,
    /// VM-owned prepared loader state. Kept as an explicit handle because
    /// `finish_loading/1` may execute after the prepare call's scheduler context
    /// has unwound or on a sibling scheduler.
    pub prepared_code: Arc<dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry>,
    /// Nomination by the actual selected native execution consumer.
    #[doc(hidden)]
    pub native_local_entry_probe: Option<&'a dyn NativeLocalCallEntryProbe>,

    /// Code-generation epoch owned by this VM and shared by all scheduler slots.
    pub code_load_epoch: Arc<CodeLoadEpoch>,

    /// Selected per-VM ETS owner used by resident table transactions.
    ///
    /// The selected dispatcher never lends this owner to a raw `Term` BIF.
    /// It retains exact table publications while scheduler-owned detach and
    /// import transactions settle one operation.
    #[doc(hidden)]
    pub resident_ets_registry: Option<Arc<ResidentEtsRegistry>>,
    /// The per-scheduler port table, required for port BIF dispatch.
    ///
    /// When `Some`, the dispatch loop intercepts `erlang:open_port/2`,
    /// `erlang:port_command/2`, `erlang:port_close/1`, `erlang:port_connect/2`,
    /// and `erlang:port_info/1,2` and routes them into this port table via
    /// the `dreamvm_port::ops::*` functions. `None` declines the intercept, so
    /// the call falls through to ordinary MFA dispatch.
    ///
    /// The scheduler holds the authoritative `PortTable` and borrows it into
    /// each slot's `ProcessBifCtx`. Same-layer
    /// DAG edge (both layer 7); `dreamvm-port` does not depend on `dreamvm-interp`.
    ///
    /// OTP: `open_port`, `port_command`, etc. are BIFs dispatched from
    /// `erts/preloaded/src/erlang.erl`; the C BEAM's `io.c` / `erl_port.c`
    /// handle them. DREAM's equivalent is `dreamvm_port::ops::*`.
    pub port_table: Option<&'a mut dreamvm_port::PortTable>,
    /// Module table for cross-module `call_ext`/`call_ext_only` dispatch.
    ///
    /// When `Some`, the dispatch loop resolves non-BIF external calls by
    /// looking up the target module in this table and calling into it
    /// directly (same `ProcessImpl`, switching execution to the target
    /// module's instruction stream via a `ReturnFrame` save/restore).
    ///
    /// When `None`, cross-module user-code calls take the `process`-stashed
    /// module table instead; with neither, the call raises `error:undef`.
    ///
    /// The `Arc` is cloned by the scheduler when constructing `ProcessBifCtx`
    /// so all processes on the same scheduler share the same module table
    /// (same as the atom table sharing pattern).
    ///
    /// OTP: the BEAM emulator has `code_ix` (current/old generation) plus
    /// a per-module export table. DREAM's immutable `ModuleDispatchTable` is
    /// the single-generation equivalent, with module-keyed shared buckets.
    pub module_table: Option<Arc<ModuleDispatchTable>>,
    /// The node's runtime code server + search path (D1b).
    ///
    /// When `Some`, the dispatch loop intercepts `code:*` external calls
    /// (`ensure_loaded/1`, `load_file/1`, `which/1`, `get_path/0`,
    /// `add_path/1`, `add_paths/1`, `add_pathz/1`, `priv_dir/1`, `lib_dir/1`)
    /// and routes them into this Rust registry -- the analogue of the `ets:*`
    /// and `application_controller:*` interceptions. `None` disables the
    /// interception (unit-test call paths with no code server).
    ///
    /// OTP runs `code` as the `code_server` gen_server; DREAM intercepts the
    /// `code:*` API as native BIFs over the same registry the auto-load hook
    /// uses, so a `code:ensure_loaded/1` call and an implicit
    /// undefined-function auto-load share one code path + module table.
    ///
    /// Threaded as flat borrows so the lifetimes stay covariant like the other
    /// `Option<&'a _>` fields. `None` disables the `code:*` interception.
    ///
    /// Chunk 4 of `docs/design/scheduler/scheduler-environment-decomposition.md`: each
    /// BIF that mutates the code server acquires the mutex per-operation (not
    /// per-slot).
    ///
    /// Chunk 8: holds an owned `Arc<Mutex<CodeServer>>` clone rather than an
    /// `&'a Mutex` borrow -- a cheap `Arc::clone` at ctx-build with no `'a` tie
    /// to the shared `Environment`. `&Arc<Mutex<_>>` derefs to `&Mutex<_>` so
    /// `.lock()` resolves transparently.
    pub code_server: Option<Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    /// The ordered `ebin` search dirs for the `code:*` BIFs (paired with
    /// `code_server`). `Some` together with `code_server` or both `None`.
    ///
    /// Chunk 4 of `docs/design/scheduler/scheduler-environment-decomposition.md`:
    /// read-only accesses (which/where_is_file/get_path) take a read guard;
    /// mutations (add_path*/set_path) take the write guard per-operation.
    ///
    /// Chunk 8: holds an owned `Arc<RwLock<CodePath>>` clone rather than an
    /// `&'a RwLock` borrow -- a cheap `Arc::clone` at ctx-build with no `'a` tie
    /// to the shared `Environment`. `&Arc<RwLock<_>>` derefs to `&RwLock<_>` so
    /// `.read()` / `.write()` resolve transparently.
    pub code_path: Option<Arc<RwLock<dreamvm_code_server::CodePath>>>,
    /// Scheduler-owned execution service for code-path I/O, BEAM decoding,
    /// lowering, and generation publication. Scheduled slots install it;
    /// constructed interpreter contexts may leave it absent and use the
    /// synchronous compatibility path.
    #[doc(hidden)]
    pub code_service: Option<CodeServiceHandle>,
    /// VM-local aggregate observer for trapped and compatibility code paths.
    ///
    /// `None` in ordinary builds, and every recording site that reads it is
    /// still compiled out without `test-observability`. The *field* is
    /// deliberately ungated: `ProcessBifCtx` is filled in by a struct literal
    /// in `dreamvm-sched`, and Cargo gives that crate no way to `cfg` on this
    /// crate's features. Gating the declaration made the struct's shape depend
    /// on `dreamvm-interp/test-observability` while the only constructor was
    /// gated on `dreamvm-sched/test-observability`; any dependent that turned
    /// on the first without the second (the AOT link probe does exactly that,
    /// via `dreamvm-jit-cranelift/test-observability`) failed to build
    /// `dreamvm-sched` with a missing-field error. Keep it unconditional.
    ///
    /// It remains separate from `code_service` so constructed contexts can
    /// exercise and classify the synchronous compatibility path without
    /// installing a scheduler service.
    #[doc(hidden)]
    pub code_service_observation: Option<Arc<code_service_observation::CodeServiceObservation>>,
    /// The parsed command-line flags and plain arguments read back by
    /// `init:get_argument/1`, `init:get_arguments/0`, and
    /// `init:get_plain_arguments/0`.
    ///
    /// `None` for unit-test call paths that never set flags; the dispatcher
    /// then sees only the substrate-owned entries (`root -> [<otp_root>]` when
    /// derivable from the code path, `user -> ["dreamvm_user_io"]`). `mode` is
    /// NOT synthesised -- OTP lists only flags the operator passed, so a bare
    /// boot reports `init:get_argument(mode) -> error` (read as `interactive`).
    /// With `Some(args)` the dispatcher additionally honours every flag the
    /// operator passed on the command line, including an explicit `-mode`.
    ///
    /// Chunk 7 of `docs/design/scheduler/scheduler-environment-decomposition.md`:
    /// holds `Arc<InitArgs>` rather than `&'a InitArgs`. The slot-build
    /// site clones the Arc from `Environment::init_args` under a brief
    /// read lock, then drops the lock. This is the field that required the
    /// slot-long `RwLockReadGuard<InitArgs>` before Chunk 7 -- that guard
    /// is now gone. Callers that need `Option<&InitArgs>` use
    /// `ctx.init_args.as_deref()`.
    pub init_args: Option<Arc<InitArgs>>,
    /// Interactive boot-completion gate for this exact VM.
    ///
    /// The scheduler clones the VM-owned handle into every slot. The `init`
    /// intercept therefore never consults process-wide or thread-local state,
    /// and sibling schedulers observe the same explicit ordering transition.
    pub init_started_gate: Arc<InitStartedGate>,
    /// Modules whose *current* code generation was removed this slot by
    /// `code:delete/1` (the `curr` -> `old` promotion that empties `curr`).
    /// Drained by the scheduler at slot end into `Scheduler::unregister_module`
    /// so the authoritative dispatch table drops them too.
    ///
    /// `code:delete` despliches the module from this slot's snapshot eagerly and
    /// this list propagates the same removal to the scheduler's table at the
    /// slot boundary.
    ///
    /// Only `code:delete` populates this: it is the sole operation that empties
    /// `curr`. `code:purge`/`soft_purge` free only the OLD generation; the
    /// current code stays dispatchable, so they never desplice (OTP semantics).
    pub deleted_modules: Vec<AtomIndex>,
    /// Pending halt request from `init:stop/{0,1}` or `init:reboot/0`.
    ///
    /// When the intercepted `init:stop(N)` / `init:stop()` / `init:reboot()`
    /// call sets this to `Some(code)`, the scheduler drains it at slot end
    /// and surfaces `RunResult::HaltRequested(code)`. The daemon maps it to
    /// the OS exit code.
    ///
    /// Convention: `code >= 0` is an `init:stop(N)` exit code (0 for
    /// `stop/0`); `code < 0` (specifically -1) signals `init:reboot/0`
    /// (daemon exits with code 1 so heart / systemd restarts the node).
    ///
    /// `None` means no halt was requested this slot.
    pub halt_request: Option<&'a mut Option<i32>>,
    /// Set by the selected `erlang:halt/0,1,2` intercept when the
    /// flush=true integer-status path arms the drain: the *calling* process must
    /// terminate AT the halt site (no bytecode after `halt` runs), matching OTP's
    /// `halt_2` -> `erts_halt`, which never returns to its caller.
    ///
    /// `halt_request` (above) arms the VM-wide drain so *other* processes' pending
    /// io flushes before the OS exit; this flag is the orthogonal per-caller fate:
    /// the runtime-BIF intercept sites read it after dispatch and, when set,
    /// finalize the slot as a process exit (`DispatchStep::Halt`) instead of
    /// returning the BIF's `ok` and advancing past the call. Reset to `false`
    /// after each slot build; the intercept consumes it.
    ///
    /// Distinct from `halt_request` because `init:stop/{0,1}` and `init:reboot/0`
    /// also arm `halt_request` but are genuinely async (their caller DOES return
    /// `ok` and runs on, per OTP `init.erl`); only `erlang:halt` stops the caller.
    pub halt_caller: bool,
    /// Per-VM persistent-term store (Chain S Phase 1).
    pub persistent_term_table: Option<Arc<PersistentTermTable>>,
    /// Native-import diagnostics for this VM. Code loads update this state and
    /// `dreamvm:native_info` reads the same handle.
    pub native_imports: Option<Arc<dreamvm_nif::imports::NativeImportState>>,
    /// Per-VM scheduler configuration (Chain S Phase 1).
    pub scheduler_info: Option<SchedulerInfo>,
}

#[doc(hidden)]
pub struct ProcessBifLexicalSemantics<'a> {
    workspace: &'a mut PreparedLexicalSemanticWorkspace,
    read_used_this_lease: &'a mut bool,
    zero_charge_lexical_root_admissions: &'a mut usize,
}

impl Default for SchedulerInfo {
    fn default() -> Self {
        Self {
            scheduler_count: 1,
            online_count: 1,
            scheduler_id: 1,
            smp_support: false,
            // OTP default: ERTS_DE_BUSY_LIMIT = 1024*1024 bytes.
            // Source: erts/emulator/beam/dist.h line 213.
            dist_buf_busy_limit: 1_048_576,
        }
    }
}

// ---------------------------------------------------------------------------
// SchedulingPolicy trait family
//
// Zero-cost abstraction over per-pool scheduler knobs. The dispatcher and
// process are generic over `P: SchedulingPolicy`; each pool instantiates its
// own monomorphized copy. All constants are compile-time; no vtable, no runtime
// branching on policy. Codegen on the default `LatencyPolicy` path is identical
// to the v0.1 hand-written single-policy version.
//
// `LatencyPolicy` is the only policy; the trait keeps its knobs compile-time.
// ---------------------------------------------------------------------------

/// Per-instruction cost model.
///
/// Const-foldable by design. Every impl should return compile-time constants
/// (or simple arithmetic on them) so the compiler can fold the reduction
/// decrement to a single immediate.
pub trait CostModel: Send + Sync + 'static {
    /// The reduction cost of executing one IR instruction.
    ///
    /// Returns a `u32`; 0 means free (cooperative/no-preempt pools can return
    /// 0 here and the compiler eliminates the decrement entirely).
    fn cost(op: &Instruction) -> u32;
}

/// When to check the reduction budget.
///
/// Compile-time specialised per pool; the check site is a simple `bool`
/// predicate on `fcalls` that the compiler inlines at every call boundary.
pub trait YieldStrategy: Send + Sync + 'static {
    /// Return `true` if the process should yield to the scheduler.
    ///
    /// Called after every cost decrement. The pool's `ALLOW_PREEMPTION` const
    /// guards whether this is ever called at all; when `false` the call site
    /// is dead code and the compiler removes it.
    fn should_yield(fcalls: i32) -> bool;
}

/// Placeholder GC strategy associated type.
///
/// This marker keeps the `SchedulingPolicy` shape stable so downstream crates
/// can bind `type GcStrategy = DefaultGc` without an API change.
pub trait GcStrategy: Send + Sync + 'static {}

/// The complete per-process scheduling policy.
///
/// Every associated constant is compile-time; every associated type is a
/// zero-sized marker or a const-only trait. The dispatcher is generic over
/// `P: SchedulingPolicy`; each interpreter process has a monomorphized copy.
///
/// Zero-cost discipline: NEVER add runtime state to this trait. Policy is
/// compile-time identity, not runtime data.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Per-instruction cost model. Const-foldable per process.
    type CostModel: CostModel;

    /// Yield-check strategy. Inlined at every call boundary; dead code when
    /// `ALLOW_PREEMPTION = false`.
    type YieldStrategy: YieldStrategy;

    /// GC strategy for interpreter processes. Bind to [`DefaultGc`] for the
    /// standard generational collector.
    type GcStrategy: GcStrategy;

    /// Initial reduction budget per scheduler slot.
    ///
    /// `LatencyPolicy` uses 4000, matching BEAM's `CONTEXT_REDS`. Throughput
    /// pools use larger values (e.g., 40000). Cooperative pools use `i32::MAX`.
    const SLOT_BUDGET: i32;

    /// Whether the dispatcher inserts preemption checks.
    ///
    /// When `false`, all yield checks are elided by the compiler. Set to
    /// `false` for cooperative/OS-thread pools.
    const ALLOW_PREEMPTION: bool;

    /// BIF cost scaling: numerator of the `raw_cost * NUMER / DENOM` factor
    /// applied in the macro-generated BIF wrapper.
    ///
    /// - `LatencyPolicy`: 1 (identity, DENOM = 1).
    /// - A free-cost pool: set NUMERATOR = 0 (saturating_mul yields 0;
    ///   DENOM stays 1 or any nonzero value -- division never fires).
    const COST_MULTIPLIER_NUMERATOR: u32;

    /// BIF cost scaling: denominator. Must always be > 0.
    ///
    /// To express a zero-cost pool, set NUMERATOR = 0 (saturating_mul yields 0
    /// regardless of denominator). Do NOT use DENOMINATOR = 0 -- that relies on
    /// checked_div protection and conflates "free pool" with "divide-by-zero."
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

/// Instructions one slot may dispatch before yielding regardless of reductions.
///
/// [`StandardCost`] charges a reduction per call, matching OTP. That leaves one
/// shape uncharged on both VMs: a backward branch with no call in the cycle,
/// which decrements nothing and therefore never exhausts a slot. The Erlang and
/// Elixir compilers cannot emit it (Erlang's only iteration construct is
/// recursion, so every loop closes through a call), and C BEAM has the same
/// hole for the same reason. DREAM does not rely on the input being
/// compiler-generated: a wedged scheduler thread would take every other process
/// on that scheduler down with it, and the resilience contract asks for a
/// defined state on bytecode the loader accepted.
///
/// So the slot also ends after this many dispatched instructions. The counter
/// is not `fcalls`: it charges no reduction, so `process_info(P, reductions)`,
/// `statistics(reductions)` and a process's scheduler share are exactly what
/// they were, and any BEAM-observable count stays OTP's. It is a bound on how
/// long one slot may run, not a cost.
///
/// The cap is far above what real code reaches between calls. The widest loop
/// body in the reduction differential dispatches on the order of ten
/// instructions per call, so a function would have to run tens of thousands of
/// consecutive call-free instructions to notice this at all; only a genuine
/// call-free cycle runs forever into it.
///
/// It does bound a slot even when the budget would allow more, and a caller
/// that seeds an artificially large `fcalls` can see that: a `fib(25)` at a
/// hundred-million-reduction budget ends its slot here rather than on the
/// counter. Integer native loops compile acyclic regions and self-tail loops,
/// whose backedge charges a reduction.
const SLOT_STEP_CAP: u32 = 500_000;

// ---------------------------------------------------------------------------
// Standard cost model: one reduction per call boundary.
// ---------------------------------------------------------------------------

/// BEAM's call-boundary cost model: only calls and returns charge a reduction.
///
/// A reduction on the BEAM is one *call*, not one instruction. Ordinary
/// instructions (arithmetic, moves, guard tests, guard BIFs, tuple, list, map
/// and binary construction, `try`/`catch` bookkeeping) reach the next
/// instruction without touching the reduction counter, however many of them a
/// function body contains.
///
/// # Where OTP charges
///
/// The pinned OTP 29 runs the `jit` emulator flavor
/// (`erlang:system_info(emu_flavor)`), so its accounting is the authority.
/// `a.dec(FCALLS)` appears at four places in `erts/emulator/beam/jit/x86/`:
///
/// - function *ingress*, `i_test_yield` in `instr_common.cpp`. `ops.tab`
///   introduces it as "Handles yielding on function ingress (rather than on
///   each call)": a tail call (`emit_i_call_only`) is a bare `jmp` charging
///   nothing, and the callee's prologue pays for it.
/// - `return`, `emit_return_do` in `instr_call.cpp`.
/// - a BIF call, `emit_call_light_bif_shared` in `instr_bif.cpp`.
/// - a NIF call, `emit_call_nif_yield_helper` in `instr_bif.cpp`.
///
/// The interpreted emulator reaches the same totals from the other end, with
/// `FCALLS--` appearing five times in its whole instruction set: the four
/// `DISPATCH` / `DISPATCH_EXPORT` / `DISPATCH_FUN` / `DISPATCH_RETURN` arms in
/// `emu/macros.tab`, and `loop_rec_end` in `emu/msg_instrs.tab`.
///
/// DREAM has no ingress instruction, so it charges at the call site instead.
/// That is observably equivalent for a running process: every call charged
/// here reaches a function whose prologue would have charged on OTP.
///
/// # What is charged elsewhere
///
/// Work-proportional cost is not part of this model on either VM. OTP adds it
/// as an explicit bump inside the operation: `ERTS_VBUMP_REDS(p, 4)` for a
/// send plus one per `ERTS_MSG_COPY_WORDS_PER_REDUCTION` words copied
/// (`erl_message.c`), one per non-matching message scanned in `loop_rec_end`,
/// and the collector's own cost out of `erts_garbage_collect_nobump`. DREAM
/// mirrors each at its own site: `op_send`, `op_loop_rec_end`, the collector,
/// and the `#[bif]` macro's post-body `raw_cost` charge. None of them belong
/// here.
pub struct StandardCost;

impl CostModel for StandardCost {
    /// Per-instruction reduction cost: 1 for a call or a return, 0 otherwise.
    #[inline(always)]
    fn cost(op: &Instruction) -> u32 {
        match op {
            // Local and external calls, tail and non-tail. DREAM lowers
            // `call_last` / `call_ext_last` into a `Deallocate` plus a
            // `CallOnly` / `CallExtOnly`, so the tail forms arrive here as the
            // `Only` arms and the `Deallocate` charges nothing.
            Instruction::Call { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            // Fun calls: OTP's `DISPATCH_FUN` arm.
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            // `apply/2,3`: OTP's plain `DISPATCH` arm.
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            // OTP's `DISPATCH_RETURN` arm.
            | Instruction::Return
            // The send opcode enters the same ordinary BIF-call boundary.
            | Instruction::Send => 1,
            // Everything else reaches the next instruction without touching
            // the counter, exactly as OTP's `Goto(dis_next)` does.
            _ => 0,
        }
    }
}

// Original provider identity selects entry policy independently of body work.
fn select_original_entry_debit(
    authored: u32,
    direct: bool,
    recording: bool,
    target: Option<dreamvm_bif_erlang::SavedCallDispatch>,
) -> u32 {
    match target {
        Some(dreamvm_bif_erlang::SavedCallDispatch::Heavy) => 0,
        Some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary) if !direct || recording => 0,
        _ => authored,
    }
}

fn original_mfa_entry_dispatch(
    bif_table: &dreamvm_bif_erlang::BifTable,
    module: &Atom,
    function: &Atom,
    arity: u32,
) -> Option<dreamvm_bif_erlang::SavedCallDispatch> {
    if let Some(bif) = bif_table.resolve_bif(module, function, arity) {
        return bif_table.saved_call_dispatch(bif);
    }
    // Send is an original native-entry intercept, not an inventory row.
    // Reuse its actual descriptor rather than a second MFA naming list.
    matches!(
        native_entry_intercept_kind(module.as_str(), function.as_str(), arity),
        Some(NativeEntryInterceptKind::Send)
    )
    .then_some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary)
}

// ---------------------------------------------------------------------------
// Yield strategies
// ---------------------------------------------------------------------------

/// Yield at every call boundary when `fcalls` reaches zero.
///
/// Matches BEAM's cooperative preemption model: the reduction counter is
/// checked at every function call; when it hits zero the process yields.
pub struct AtCallBoundary;

impl YieldStrategy for AtCallBoundary {
    #[inline(always)]
    fn should_yield(fcalls: i32) -> bool {
        fcalls <= 0
    }
}

// ---------------------------------------------------------------------------
// GC strategy placeholders
// ---------------------------------------------------------------------------

/// Default generational copying collector.
///
/// `LatencyPolicy` binds this.
pub struct DefaultGc;
impl GcStrategy for DefaultGc {}

// ---------------------------------------------------------------------------
// LatencyPolicy: BEAM-compatible default
// ---------------------------------------------------------------------------

/// BEAM-compatible latency policy.
///
/// - Slot budget: 4000 (matches `CONTEXT_REDS` in `erl_vm.h`).
/// - Yield at every call boundary.
/// - BIF cost scaling: 1/1 (identity).
///
/// This is the default pool policy.
pub struct LatencyPolicy;

impl SchedulingPolicy for LatencyPolicy {
    type CostModel = StandardCost;
    type YieldStrategy = AtCallBoundary;
    type GcStrategy = DefaultGc;

    const SLOT_BUDGET: i32 = 4000;
    const ALLOW_PREEMPTION: bool = true;
    const COST_MULTIPLIER_NUMERATOR: u32 = 1;
    const COST_MULTIPLIER_DENOMINATOR: u32 = 1;
}

// ---------------------------------------------------------------------------
// InterpError
// ---------------------------------------------------------------------------

/// Scalar lifecycle of a parked hibernate continuation.
///
/// The existing register and stack owners retain all continuation values.
/// Only the MFA form overrides introspection with `erlang:hibernate/3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum HibernateParkKind {
    /// Retain the caller of `erlang:hibernate/0`.
    Caller,
    /// Resume the replacement MFA of `erlang:hibernate/3`.
    Mfa,
}

/// The continuation contract a hibernate request carries across the
/// interpreter-to-scheduler handoff.
///
/// Both forms run the same hibernate collection and park operation. They differ
/// only in the continuation that becomes observable after a message wakes the
/// process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum HibernateContinuation {
    /// `erlang:hibernate/0`: retain the current call and higher-order BIF
    /// continuation, then return `ok` to the caller after wake.
    ResumeCaller {
        /// Instruction after the hibernate call.
        resume_ip: usize,
    },
    /// `erlang:hibernate/3`: abandon the complete current continuation and
    /// enter the requested MFA from an empty stack after wake.
    ResumeMfa {
        /// Entry instruction of the target MFA.
        resume_ip: usize,
        /// Arity of the target MFA and live X-register prefix.
        arity: usize,
    },
}

impl HibernateContinuation {
    /// Instruction at which the process resumes after wake.
    #[must_use]
    pub fn resume_ip(self) -> usize {
        match self {
            Self::ResumeCaller { resume_ip } | Self::ResumeMfa { resume_ip, .. } => resume_ip,
        }
    }

    /// Exact live X-register prefix required by this continuation.
    #[must_use]
    pub fn live_x(self) -> usize {
        match self {
            Self::ResumeCaller { .. } => 1,
            Self::ResumeMfa { arity, .. } => arity,
        }
    }
}

/// Why one selected trace-pattern source could not enter its compiler.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTracePatternSourceFailure {
    /// The request no longer names the live compile holder.
    #[error("stale selected trace-pattern source request")]
    StaleRequest,
    /// The source argument is absent from the retained call frame.
    #[error("selected trace-pattern source argument is unavailable")]
    SourceUnavailable,
    /// The source could not be detached into its exact owned carrier.
    #[error("selected trace-pattern source detach failed")]
    Detach,
}

/// Move-only request for the exact selected `trace_pattern` source.
#[doc(hidden)]
#[must_use = "a selected trace-pattern source request must install or terminate"]
pub struct SelectedTracePatternSourceRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

/// Scalar request for the retained call argument source.
#[doc(hidden)]
pub struct SelectedCallTraceSourceRequest {
    primitive_result: bool,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    tracee: Pid,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Why one selected call-trace event could not reach its exact tracer route.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedCallTraceEmissionFailure {
    /// The request no longer names the live call boundary.
    #[error("stale selected call-trace emission request")]
    StaleRequest,
    /// The immutable program changed before its event was published.
    #[error("selected call-trace program generation changed")]
    ProgramGeneration,
    /// Checked source storage exceeds the selected representation's capacity.
    #[error("selected call-trace source exceeds storage capacity")]
    SourceResource,
    /// The exact tracer route could not publish the prepared event.
    #[error("selected call-trace route publication failed")]
    Publication,
}

/// One move-only scheduler request for a destination-built call event.
#[doc(hidden)]
#[must_use = "a selected call-trace request must publish or terminate"]
pub struct SelectedCallTraceEmissionRequest {
    meta_probe: bool,
    meta_removal: Option<(u64, Arc<dreamvm_trace::registry::MfaKey>, u64)>,
    provider_generation: u64,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

/// Why one selected send transaction could not preserve OTP publication order.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSendFailure {
    /// The request no longer names the unchanged send instruction.
    #[error("stale selected send request")]
    StaleRequest,
    /// The immutable message-pattern provider changed before source detach.
    #[error("selected send trace provider generation changed")]
    ProgramGeneration,
    /// The accepted selected surface has no bounded matcher for this route.
    #[error("selected send message match program is unsupported")]
    UnsupportedPattern,
    /// The exact source cohort could not detach.
    #[error("selected send source detach failed")]
    Detach,
    /// A destination trace or payload publication failed after preparation.
    #[error("selected send publication failed")]
    Publication,
}

/// Move-only request for one same-IP selected send transaction.
#[doc(hidden)]
#[must_use = "a selected send request must settle or terminate"]
pub struct SelectedSendRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

/// Scalar policy frozen by one selected `erlang:send/3` options scan.
///
/// The parser retains its resident cursor separately. Once complete, this
/// rootless value follows the already-classified destination through every
/// scheduler retry, so neither options nor the target are read twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedSendPolicy {
    pub noconnect: bool,
    pub nosuspend: bool,
    pub priority: bool,
}

/// Rootless destination identity frozen by one selected BEAM `send` opcode.
///
/// Registered names are resolved exactly once in the lexical instruction
/// slot. The scheduler may retry destination admission, source detachment,
/// tracing, or publication without consulting the mutable name registry
/// again. No resident word, borrowed view, or VM capability enters this
/// carrier.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedSendTarget {
    /// Direct local or external process identity.
    Pid(Pid),
    /// Direct ordinary or magic-reference alias identity.
    Alias(dreamvm_term::Ref),
    /// Bare local registered process name and the exact resolved process.
    Registered { name: Atom, target: Pid },
    /// Authored local `{Name, Node}` target and its frozen process resolution.
    ///
    /// `None` retains OTP's silent drop for a missing local tuple name.
    LocalRegistered {
        name: Atom,
        node: Atom,
        target: Option<Pid>,
    },
    /// Authored remote `{Name, Node}` target.
    RemoteRegistered { name: Atom, node: Atom },
    /// Missing bare registered name. OTP traces this authored atom before
    /// raising `badarg`; the scheduler therefore settles it as a trace-only
    /// terminal rather than rejecting it during lexical classification.
    MissingRegistered { name: Atom },
    /// Arbitrary non-tuple target. OTP traces the exact authored value before
    /// raising `badarg`, so the holder retains only this named X0 role while
    /// the complete running inventory keeps the resident word authoritative.
    InvalidTraceable {
        role: SelectedSendAuthoredTargetRole,
    },
    /// One resolved local port plus the authored trace identity and decoded
    /// port signal. The mutable name registry is never consulted again.
    Port {
        port: dreamvm_term::Port,
        authored: dreamvm_process::ResidentSendTraceTarget,
        operation: dreamvm_port::ResidentPortBang,
    },
}

/// Named resident role used only by the invalid-target send terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSendAuthoredTargetRole {
    TargetArgument,
}

/// Move-only request for one selected runtime debugger delivery.
///
/// The debugger envelope remains in the resident stateless-BIF holder until
/// the scheduler detaches its payload and ordinary trace roles under the
/// complete running root inventory. The request carries no process word.
#[doc(hidden)]
#[must_use = "a runtime debugger send must settle or retire"]
pub struct RuntimeDebuggerSendRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

/// Move-only selected classic-inet ownership transfer admitted by one caller.
#[doc(hidden)]
#[must_use = "an admitted inet ownership transfer must start or retire"]
pub struct SelectedInetControlRequest {
    /// Scheduler-local old owner that admitted the transfer.
    pub caller: Pid,
    /// Proposed new controlling process.
    pub new_owner: Pid,
    /// Exact live provider authority before reader quiescence.
    pub source: Box<dyn dreamvm_resources::inet_control::SelectedInetControlSource>,
    /// Sole completion producer paired with `final_trap`.
    pub ack: dreamvm_resources::inet_control::SelectedInetControlAck,
    /// Exact caller wait that returns `ok` or `{error, Reason}`.
    pub final_trap: dreamvm_error::TrapFuture,
    /// Instruction selected by the normal BIF trap continuation law.
    pub resume_ip: usize,
}

impl core::fmt::Debug for SelectedInetControlRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedInetControlRequest")
            .field("caller", &self.caller)
            .field("new_owner", &self.new_owner)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

impl core::fmt::Debug for SelectedSendRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedSendRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

impl core::fmt::Debug for RuntimeDebuggerSendRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RuntimeDebuggerSendRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

impl SelectedCallTraceEmissionRequest {
    // Preserve move-only interpreter requests without an allocation on refusal.
    #[allow(clippy::result_large_err)]
    fn prepare(holder: &SelectedCallTraceEvaluationHolder) -> Result<Self, InterpError> {
        let pending = holder.pending_emission.as_ref().expect("retained emission");
        let meta_removal = if pending.meta_probe {
            let mut module = String::new();
            let mut function = String::new();
            for (output, source) in [
                (&mut module, holder.module.as_str()),
                (&mut function, holder.function.as_str()),
            ] {
                output.try_reserve_exact(source.len()).map_err(|_| {
                    InterpError::SelectedTraceSemanticService {
                        resume_ip: holder.resume_ip,
                        allocation_retry: true,
                    }
                })?;
                output.push_str(source);
            }
            Some((
                holder.routes[holder.next_route].session_id,
                Arc::new(dreamvm_trace::registry::MfaKey {
                    module,
                    function,
                    arity: holder.arity,
                }),
                holder.routes[holder.next_route]
                    .meta_revision
                    .expect("meta probe retains exact row identity"),
            ))
        } else {
            None
        };
        Ok(Self {
            meta_probe: pending.meta_probe,
            meta_removal,
            provider_generation: holder.provider_generation,
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Borrow the pre-admitted exact row identity for a status removal.
    #[doc(hidden)]
    #[must_use]
    pub fn meta_removal(&self) -> Option<(u64, &dreamvm_trace::registry::MfaKey, u64)> {
        self.meta_removal
            .as_ref()
            .map(|(session, key, revision)| (*session, key.as_ref(), *revision))
    }

    /// Lend the same immutable portable identity to its post-lease probe.
    #[doc(hidden)]
    #[must_use]
    pub fn meta_probe_row(&self) -> Option<(u64, Arc<dreamvm_trace::registry::MfaKey>, u64)> {
        self.meta_removal
            .as_ref()
            .map(|(session, key, revision)| (*session, Arc::clone(key), *revision))
    }

    /// Whether this retained request probes meta status before match evaluation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_meta_probe(&self) -> bool {
        self.meta_probe
    }
}

impl core::fmt::Debug for SelectedCallTraceEmissionRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedCallTraceEmissionRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

impl core::fmt::Debug for SelectedTracePatternSourceRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedTracePatternSourceRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// PortBangStep -- outcome of a port-directed send
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// DispatchStep -- outcome of a single dispatch_instr call
// ---------------------------------------------------------------------------

/// The outcome of a single `Dispatcher::dispatch_instr` call.
///
/// Most opcode arms return `Continue` (implicit fall-through to the next
/// instruction). The remaining variants are terminal -- they leave the
/// dispatch loop at most once per slot -- and `finalize_step` maps each to the
/// matching scheduler `Result`. Async-BIF traps surface directly as
/// `Err(InterpError::Trapped { future })` without going through a
/// `DispatchStep` variant.
///
/// The enum is deliberately payload-free (every variant is a plain
/// discriminant or carries only `Copy` scalars), so it is `Copy` and has NO
/// drop glue. That is required for the hot loop: a `DispatchStep` local
/// going out of scope on the common `Continue` path compiles to nothing,
/// where a `Term`/`Vec`-carrying variant forces a `drop_in_place` call on
/// every opcode. Profiling interpreted workloads measured that drop path at
/// roughly 2-5% of execution time. Terminal
/// payloads that are NOT `Copy` do not ride on this enum: the halt result is
/// read back from `x_regs[0]`, and the hibernate/auto-load cases return
/// `Err(InterpError::_)` directly (they carry a `Vec<Term>` / an `Arc`-backed
/// atom). See `finalize_step`, `do_hibernate3`'s caller, and the autoload
/// site.
#[derive(Debug, Clone, Copy)]
pub enum DispatchStep {
    /// Advance to the next iteration of the dispatch trampoline.
    Continue,
    /// The process executed a `return` with an empty call stack (or popped
    /// the `apply_fun` sentinel): the final result is in `x_regs[0]`, which
    /// `finalize_step` reads back (it is not carried on the variant, keeping
    /// the enum drop-free).
    Halt,
    /// The `erlang:halt/0,1,2` (flush=true integer path) caller is terminating
    /// at the halt site WITHOUT signal propagation.
    ///
    /// Distinct from `Halt` (which is normal process exit and DOES propagate
    /// signals): OTP's `erts_halt` bypasses `erts_do_exit_process` entirely,
    /// so no DOWN signals reach monitors and no EXIT signals reach links.
    /// Used by `terminate_caller_at_halt_site` and the halt-caller intercept
    /// sites; the scheduler arm maps it to `Err(InterpError::HaltCalled)`.
    HaltCaller,
    /// Reduction-boundary yield: the process surrendered its scheduler slot.
    Yield {
        /// IP to resume at on the next scheduler slot.
        resume_ip: usize,
    },
    /// The process parked on a receive (empty mailbox, no timeout).
    Wait {
        /// IP to resume at when a message arrives (the `LoopRec` label).
        resume_ip: usize,
    },
    /// The process parked on a receive with a finite timeout.
    WaitTimeout {
        /// IP to resume at when a message arrives (the `LoopRec` label).
        resume_ip: usize,
        /// IP to resume at when the timer fires (the `timeout` opcode).
        timeout_ip: usize,
        /// Relative timeout in monotonic milliseconds.
        timeout_ms: u64,
    },
}

/// Result of the shared local tail-call gates when a selected term loop may
/// keep its original invocation at the exact same callable entry.
pub(crate) enum NativeTermCallOnlyStep {
    /// The native loop must leave before the ordinary operation has effects.
    Declined,
    /// Continue the canonical ordinary tail-call route.
    Dispatch(DispatchStep),
    /// The canonical gates declined and the same sealed entry may be resumed.
    SameEntry { target_ip: usize },
}

// Load-bearing for per-opcode dispatch cost: the hot `Continue` path must pay
// nothing to drop a `DispatchStep`. This fails to compile if a future change
// adds a droppable payload (a `Term`, `Vec`, `Arc`-backed atom, ...) to any
// variant -- route such a payload through a process field or a direct
// `Err(InterpError::_)` return instead. (The `derive(Copy)` above already
// enforces this, but the explicit assert documents WHY the enum must stay
// scalar.)
const _: () = assert!(!std::mem::needs_drop::<DispatchStep>());

#[allow(clippy::large_enum_variant)]
enum DispatchStop {
    Step(DispatchStep),
    Error(InterpError),
}

#[allow(
    clippy::large_enum_variant,
    reason = "completed move-only invocation must leave the lender without allocating"
)]
enum InlineStatelessBifSettlement {
    Direct,
    Replay,
    Pending(ResidentStatelessBifInvocation),
    Declined,
}

// ---------------------------------------------------------------------------
// ReturnFrame
// ---------------------------------------------------------------------------

/// Sentinel `return_ip` pushed by `apply_fun` to mark the inner dispatch_loop's
/// stack boundary.
///
/// When the closure body executes `Return` (with an otherwise-empty inner
/// call_stack), it pops this sentinel; the `Return` handler then exits the
/// recursive `dispatch_loop` cleanly instead of falling through into the
/// outer caller's bytecode (which would happen if we let `Return` pop the
/// next outer frame).
///
/// Why this is necessary: `apply_fun` reuses the caller's `ProcessImpl`,
/// including `call_stack`. Without a barrier, a closure that ends in
/// `Return` would pop the outer frame and the inner loop would keep
/// executing in the outer context -- corrupting the calling HO BIF.
///
/// Picked as `usize::MAX` because that value cannot be a real `return_ip`
/// (a module's instruction stream is bounded well below `usize::MAX`).
pub const APPLY_FUN_RETURN_SENTINEL: usize = usize::MAX;

/// Resume-IP marker for a synthetic *trace return frame* inserted at a local
/// tail call (`call_only` / `call_last`) whose callee match-spec ran the
/// `{return_trace}` / `{exception_trace}` action.
///
/// A tail call pushes no return frame, so without this there is nowhere to
/// hang the [`ReturnTraceMark`] that fires `return_from` on the callee's
/// return. OTP grows the stack with a `return_trace` continuation pointer at
/// exactly this seam (`erts_call_trace` -> the BEAM `return_trace` trampoline,
/// counted by `p->return_trace_frames`, `erl_trace.c`). DREAM mirrors it:
/// the tail-call site pushes a frame carrying ONLY the mark with this sentinel
/// `return_ip`. On `Return` (and the BIF-tail `tail_return_step`), the
/// dispatcher fires `return_from` from the mark, then immediately re-returns
/// through the *real* caller frame below it -- so the trace frame is invisible
/// to control flow and the tail call's semantics (no extra y-frame, lands at
/// the original caller) are preserved.
///
/// Picked as `usize::MAX - 1` for the same reason as
/// [`APPLY_FUN_RETURN_SENTINEL`]: it cannot be a real `return_ip`.
pub const TAIL_TRACE_RETURN_SENTINEL: usize = usize::MAX - 1;

/// The one owner of the module currently executing in an activation slot.
///
/// The wrapper, variants, and constructors are private. Scheduler observations
/// use narrow borrowed module or exact old-code predicates. Only interpreter
/// resolution can turn a code-server lease into an execution owner, and a raw
/// module Arc cannot be attached to a lease later.
struct ExecutionModuleOwner {
    record: Arc<ExecutionModuleOwnerRecord>,
}

struct ExecutionModuleOwnerRecord {
    kind: ExecutionModuleOwnerKind,
}

impl ExecutionModuleOwnerRecord {
    fn matches_old_code(&self, old: &dreamvm_code_server::OldCodeScanIdentity) -> bool {
        match &self.kind {
            ExecutionModuleOwnerKind::Activated(module) => old.matches_direct_module(module),
            ExecutionModuleOwnerKind::Callable(lease) => old.matches_callable_lease(lease),
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => {
                old.matches_pending_on_load_lease(lease)
            }
        }
    }
}

/// Private continuation handle retained by one catch/try frame.
///
/// Cloning the opaque owner record keeps its single underlying callable lease
/// alive without cloning the lease or exposing a raw module owner. The handle
/// can mint only the move-only execution owner used when unwind enters this
/// exact handler generation.
struct ExecutionModuleCatchOwner(Arc<ExecutionModuleOwnerRecord>);

impl ExecutionModuleCatchOwner {
    fn same_owner(&self, owner: &ExecutionModuleOwner) -> bool {
        Arc::ptr_eq(&self.0, &owner.record)
    }

    fn execution_owner(&self) -> ExecutionModuleOwner {
        ExecutionModuleOwner {
            record: Arc::clone(&self.0),
        }
    }

    fn references_scan_identity(&self, old: &dreamvm_code_server::OldCodeScanIdentity) -> bool {
        self.0.matches_old_code(old)
    }
}

/// Exact module owner paired with one catch frame and its prefix Y ceiling.
struct ExecutionModuleCatchContinuation {
    owner: ExecutionModuleCatchOwner,
    retained_y_ceiling: usize,
    /// Original Y operand containing this handler's control slot.
    y_register: u16,
}

impl ExecutionModuleCatchContinuation {
    fn same_owner(&self, owner: &ExecutionModuleOwner) -> bool {
        self.owner.same_owner(owner)
    }

    fn execution_owner(&self) -> ExecutionModuleOwner {
        self.owner.execution_owner()
    }

    fn references_scan_identity(&self, old: &dreamvm_code_server::OldCodeScanIdentity) -> bool {
        self.owner.references_scan_identity(old)
    }
}

struct ExecutionModuleDispatchBorrow(Arc<ExecutionModuleOwnerRecord>);

impl ExecutionModuleDispatchBorrow {
    fn shared_dispatch_borrow(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn module(&self) -> &DreamModule {
        match &self.0.kind {
            ExecutionModuleOwnerKind::Activated(module) => module.module(),
            ExecutionModuleOwnerKind::Callable(lease) => lease.module().module(),
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module().module(),
        }
    }

    fn activated_module(&self) -> &ActivatedExecutionModule {
        match &self.0.kind {
            ExecutionModuleOwnerKind::Activated(module) => module,
            ExecutionModuleOwnerKind::Callable(lease) => lease.module(),
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module(),
        }
    }

    fn atom(&self, index: dreamvm_ir::ModuleAtomIndex) -> &AtomIndex {
        self.activated_module()
            .atom(index)
            .expect("an executable atom locus was activated with its module")
    }

    fn same_owner(&self, owner: &ExecutionModuleOwner) -> bool {
        Arc::ptr_eq(&self.0, &owner.record)
    }

    fn same_dispatch_owner(&self, owner: &Self) -> bool {
        Arc::ptr_eq(&self.0, &owner.0)
    }

    fn same_activated_generation(&self, owner: &Self) -> bool {
        core::ptr::eq(self.activated_module(), owner.activated_module())
    }

    fn shared(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn line_breakpoint_instrumented(&self) -> bool {
        self.activated_module().line_breakpoint_instrumented()
    }
}

/// Move-only authority for one current selected dispatch's lexical semantics.
///
/// This token exists only to bridge a stopped scheduler transaction across
/// the interpreter root split. It owns no term roots and exposes the borrowed
/// literal capability only through a consuming higher-ranked callback, so the
/// capability cannot escape or enter continuation state.
#[doc(hidden)]
#[must_use = "the current dispatch authority must be consumed by one stopped transaction"]
pub struct CurrentDispatchLiteralSemanticAuthority {
    owner: ExecutionModuleDispatchBorrow,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl CurrentDispatchLiteralSemanticAuthority {
    /// Consume this exact dispatch authority while lending its capability.
    pub fn consume<R>(
        self,
        run: impl for<'owner> FnOnce(ActivatedModuleLiteralSemanticCapability<'owner>) -> R,
    ) -> R {
        run(self.owner.activated_module().lexical_semantic_capability())
    }
}

impl std::ops::Deref for ExecutionModuleDispatchBorrow {
    type Target = DreamModule;

    fn deref(&self) -> &Self::Target {
        self.module()
    }
}

struct ActiveExecutionModule(Option<ExecutionModuleOwner>);

impl ActiveExecutionModule {
    fn new(owner: ExecutionModuleOwner) -> Self {
        Self(Some(owner))
    }

    fn owner(&self) -> &ExecutionModuleOwner {
        self.0
            .as_ref()
            .expect("the active execution owner is saved only at slot terminal")
    }

    fn replace(&mut self, owner: ExecutionModuleOwner) -> ExecutionModuleOwner {
        self.0
            .replace(owner)
            .expect("an executing dispatcher retains one module owner")
    }

    fn take(&mut self) -> ExecutionModuleOwner {
        self.0
            .take()
            .expect("the active execution owner is saved exactly once")
    }

    fn activated_module(&self) -> &ActivatedExecutionModule {
        self.owner().activated_module()
    }

    fn atom(&self, index: dreamvm_ir::ModuleAtomIndex) -> &AtomIndex {
        self.owner().atom(index)
    }
}

impl std::ops::Deref for ActiveExecutionModule {
    type Target = DreamModule;

    fn deref(&self) -> &Self::Target {
        self.owner().module()
    }
}

enum ExecutionModuleOwnerKind {
    Activated(Arc<ActivatedExecutionModule>),
    Callable(CallableGenerationLease),
    PendingOnLoad(PendingOnLoadExecutionLease),
}

impl ExecutionModuleOwner {
    fn activated(module: Arc<ActivatedExecutionModule>) -> Self {
        Self {
            record: Arc::new(ExecutionModuleOwnerRecord {
                kind: ExecutionModuleOwnerKind::Activated(module),
            }),
        }
    }

    fn callable(lease: CallableGenerationLease) -> Self {
        Self {
            record: Arc::new(ExecutionModuleOwnerRecord {
                kind: ExecutionModuleOwnerKind::Callable(lease),
            }),
        }
    }

    fn pending_on_load(lease: PendingOnLoadExecutionLease) -> Self {
        Self {
            record: Arc::new(ExecutionModuleOwnerRecord {
                kind: ExecutionModuleOwnerKind::PendingOnLoad(lease),
            }),
        }
    }

    /// Borrow the executing module without exposing an owner clone.
    fn module(&self) -> &DreamModule {
        match &self.record.kind {
            ExecutionModuleOwnerKind::Activated(module) => module.module(),
            ExecutionModuleOwnerKind::Callable(lease) => lease.module().module(),
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module().module(),
        }
    }

    fn is_callable(&self) -> bool {
        matches!(
            self.record.kind,
            ExecutionModuleOwnerKind::Callable(_) | ExecutionModuleOwnerKind::PendingOnLoad(_)
        )
    }

    fn pending_on_load_lease(&self) -> Option<&PendingOnLoadExecutionLease> {
        match &self.record.kind {
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => Some(lease),
            ExecutionModuleOwnerKind::Activated(_) | ExecutionModuleOwnerKind::Callable(_) => None,
        }
    }

    fn references_scan_identity(&self, old: &dreamvm_code_server::OldCodeScanIdentity) -> bool {
        self.record.matches_old_code(old)
    }

    fn activated_module(&self) -> &ActivatedExecutionModule {
        match &self.record.kind {
            ExecutionModuleOwnerKind::Activated(module) => module,
            ExecutionModuleOwnerKind::Callable(lease) => lease.module(),
            ExecutionModuleOwnerKind::PendingOnLoad(lease) => lease.module(),
        }
    }

    fn atom(&self, index: dreamvm_ir::ModuleAtomIndex) -> &AtomIndex {
        self.activated_module()
            .atom(index)
            .expect("an executable atom locus was activated with its module")
    }

    fn dispatch_borrow(&self) -> ExecutionModuleDispatchBorrow {
        ExecutionModuleDispatchBorrow(Arc::clone(&self.record))
    }

    fn catch_owner(&self) -> ExecutionModuleCatchOwner {
        ExecutionModuleCatchOwner(Arc::clone(&self.record))
    }

    fn shared_execution_handle(&self) -> Self {
        Self {
            record: Arc::clone(&self.record),
        }
    }
}

impl std::fmt::Debug for ExecutionModuleOwner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExecutionModuleOwner")
            .field("module", &self.module().module_name())
            .field("callable", &self.is_callable())
            .finish()
    }
}

/// One entry on the call-return stack.
///
/// Pushed by [`Instruction::Call`]; popped by [`Instruction::Return`].
///
/// The `return_ip` field is `pub` so that test helpers can inspect the call
/// stack directly without needing a dedicated accessor. Callers outside tests
/// should not construct `ReturnFrame` values; the interpreter owns the stack.
/// `ReturnFrame` is deliberately not `Clone`: a callable-generation lease is
/// granted per invocation, so a cloned frame would be a second activation the
/// code server never admitted.
#[derive(Debug)]
pub struct ReturnFrame {
    /// Instruction-pointer offset to resume at after `Return`.
    pub return_ip: usize,
    /// Cross-module return: the module that owns `return_ip`.
    ///
    /// `None` for intra-module calls (the common case; zero overhead).
    /// `Some(module)` for cross-module calls: after `Return`, the dispatch
    /// loop switches the active module to this before continuing.
    ///
    /// OTP: in the C BEAM every return address is a machine-code pointer that
    /// implicitly refers to the correct module. DREAM's IP is a slot offset
    /// within a `DreamModule::instructions` Vec, so cross-module returns need
    /// an explicit module tag.
    return_module: Option<ExecutionModuleOwner>,
    /// Y-register watermark of the *caller* at the moment `Call` was executed.
    ///
    /// Restored on `Return` so that the caller's y-frame is exactly as it was
    /// before the call, regardless of what the callee did to `y_top` via its
    /// own Allocate / Deallocate / Trim sequence.
    ///
    /// ## Why this is necessary
    ///
    /// OTP's BEAM stores the continuation pointer (CP) ON the Y-stack between
    /// frames. `Deallocate N` advances the E-pointer by N+1 words (N Y-slots
    /// and the CP), which inherently unwinds back to the caller's frame
    /// boundary. DREAM separates the CP into `call_stack` (a Vec of
    /// `ReturnFrame`), so `Deallocate N` only moves the `y_top` watermark by
    /// N. If a tail-recursive call uses `call_last K Label M` where M < the
    /// callee's `allocate N` count (the "partial deallocation" pattern emitted
    /// by the Erlang compiler when `trim` precedes `call_last`), the
    /// re-entered callee's `allocate P` + `deallocate Q; return` sequence
    /// leaves `y_top` at a level that does not match what the original caller
    /// set up, corrupting its Y-register reads on return.
    ///
    /// Saving `caller_y_top` and restoring it on `Return` mirrors what OTP
    /// achieves through the CP-on-stack layout: the caller's frame boundary
    /// is always recovered on return, independent of what the callee did.
    ///
    /// ## Sentinel frames
    ///
    /// For [`APPLY_FUN_RETURN_SENTINEL`] frames and test-construction frames
    /// that do not participate in the call/return y_top protocol, this field
    /// is `0`. The sentinel check in `op_return` / `tail_return_step` returns
    /// early before the restore, so the value is never used in those paths.
    caller_y_top: usize,
    /// Logical BEAM-stack occupancy of the caller, including saved CP words.
    ///
    /// DREAM stores return metadata separately from `y_stack`, but heap
    /// capacity and `max_heap_size` follow OTP's combined heap/stack block.
    /// Restoring this alongside `caller_y_top` keeps that accounting exact
    /// across non-tail returns.
    caller_stack_words: usize,
    /// Highest restorable Y extent in this frame and the frames below it.
    retained_y_ceiling: usize,
    /// Return-trace arming for the CALLEE this frame returns from.
    ///
    /// `Some(mark)` when a `call`-trace match spec for the callee MFA ran the
    /// `{return_trace}` or `{exception_trace}` action: on `Return`, the
    /// interpreter emits `{trace, Pid, return_from, {M,F,Arity}, RetVal}` (and,
    /// for an exception unwinding through this frame, `{trace, Pid,
    /// exception_from, {M,F,Arity}, {Class,Value}}`). `None` for ordinary
    /// (untraced) frames -- zero overhead.
    ///
    /// OTP: the `return_trace` / `exception_trace` continuation pointers BEAM
    /// pushes on the stack, counted by `p->return_trace_frames`
    /// (`erl_trace.c:1062`, `erts_trace_return`).
    ///
    /// Boxed: a `ReturnTraceMark` carries two `String`s plus a `Pid` (~80B
    /// inline), which would dominate `ReturnFrame`'s size. The mark is `None`
    /// for every untraced call -- i.e. the entire compute-bound hot path
    /// (`fib`/`sieve` push/pop one `ReturnFrame` per non-tail call). Boxing
    /// keeps the common-case frame pointer-sized so a non-traced recursive
    /// call pushes/pops ~40B instead of ~112B; the box allocates only on the
    /// rare traced-call path. Same trade-off `Exception` makes for its rare
    /// optional fields.
    return_trace: Option<Box<ReturnTraceMark>>,
    /// Exact selected ETS fold parked behind this apply-fun barrier.
    ///
    /// The call-stack position supplies the matching depth. The generation
    /// prevents a stale or unrelated apply sentinel from consuming a parked
    /// fold holder after nested callbacks or exception unwinding.
    resident_ets_fold: Option<ResidentEtsFoldSentinel>,
    /// Original live X words remain in the canonical Y inventory until resume.
    debugger_saved_x: Option<DebuggerSavedX>,
    /// Original selected caller control and, when retained, its sole typed bank.
    native_caller: Option<selected_native_entry::NativeExternalCallerAttachmentBox>,
}

#[derive(Clone, Copy, Debug)]
struct DebuggerSavedX {
    start: usize,
    live: usize,
    entry_pending: bool,
}

impl ReturnFrame {
    /// Borrow the module owning this cross-module return, if any.
    #[doc(hidden)]
    pub fn return_module(&self) -> Option<&DreamModule> {
        self.return_module
            .as_ref()
            .map(ExecutionModuleOwner::module)
    }

    /// Borrow the exact activated generation owning this cross-module return.
    ///
    /// Scheduler observations use this projection when decoding module-local
    /// atom coordinates. It exposes neither an executable owner clone nor the
    /// callable-generation lease retained by the frame.
    #[doc(hidden)]
    pub fn return_activated_module(&self) -> Option<&ActivatedExecutionModule> {
        self.return_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
    }
}

/// Records the callee MFA + tracer for a frame that requested a `return_from`
/// (and optionally `exception_from`) trace via a `{return_trace}` /
/// `{exception_trace}` match-spec action.
///
/// OTP: the per-frame return-trace state threaded through
/// `erts_trace_return` / `erts_trace_exception` (`erl_trace.c`).
#[derive(Debug)]
pub struct ReturnTraceMark {
    /// Per-session call-entry snapshots for normal return and exception unwind.
    /// Provider generation, destination, MFA and timestamp mode remain frozen until
    /// the existing publication continuation consumes each terminal action.
    routes: Vec<SelectedReturnTraceRoute>,
    // Scalar previous-instrumented-function traps, sharing this exact frame.
    profile_returns: Vec<dreamvm_bif_erlang::trace::SelectedCallTimeReturnMark>,

    native_origin: Option<SelectedNativeTraceOrigin>,
    /// `true` when a `{return_trace}` / `{exception_trace}` match-spec action
    /// armed this frame: on `Return`, emit `{trace, Pid, return_from, MFA,
    /// RetVal}` for the callee. A mark may exist with `return_from == false`
    /// when ONLY `return_to` is armed (a plain `[local]` breakpoint with no
    /// match-spec return action, but the process carries the `return_to` flag).
    pub return_from: bool,
    /// `true` when the callee carried a `[local]` call-trace breakpoint AND the
    /// process has the `return_to` flag set: on `Return`, emit `{trace, Pid,
    /// return_to, {M,F,A}}` for the CALLER (the frame being returned TO). This
    /// is the gate OTP applies in `i_return_to_trace` -- the marker is pushed
    /// at the call site only for locally-breakpointed callees, so a return from
    /// an untraced frame never fires `return_to` even while the flag is set.
    pub return_to: bool,
}

impl ReturnTraceMark {
    /// OTP traced BIF tail calls return inside their original source function.
    /// A named preflight alone is provisional: BEAM/native extensions must
    /// not acquire this BIF-specific continuation from their registration.
    fn native_bif_tail_origin(&self) -> Option<&SelectedNativeTraceOrigin> {
        let origin = self.native_origin.as_ref().filter(|origin| origin.tail)?;
        let frozen = self.routes.iter().find_map(|route| route.mark.as_ref())?;
        let (module, function, arity) = frozen.callee_mfa();
        dreamvm_bif_erlang::is_canonical_bif(module.as_str(), function.as_str(), arity)
            .then_some(origin)
    }
}

/// Exact native trace continuation. Result words remain in X0 or the
/// existing native holder until the shared return-source admission.
struct SelectedNativeTraceOrigin {
    generation: core::num::NonZeroU64,
    owner: ExecutionModuleCatchOwner,
    ip: usize,
    tail: bool,
}

impl std::fmt::Debug for SelectedNativeTraceOrigin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedNativeTraceOrigin")
            .field("generation", &self.generation)
            .field("ip", &self.ip)
            .field("tail", &self.tail)
            .finish_non_exhaustive()
    }
}

/// Completed entry admission transferred once to the chosen implementation.
/// It carries no args, result words, effect state or evaluator authority.
struct SelectedCompletedCallTraceEntry {
    generation: core::num::NonZeroU64,
    owner: ExecutionModuleCatchOwner,
    ip: usize,
    module: Atom,
    function: Atom,
    arity: u32,
    tail: bool,
    trace_frame_depth: Option<usize>,
}

/// One session's immutable call snapshot and terminal actions.
#[derive(Debug)]
struct SelectedReturnTraceRoute {
    purpose: dreamvm_trace::registry::SelectedCallTraceRoutePurpose,
    session_id: u64,
    mark: Option<dreamvm_bif_erlang::trace::SelectedExceptionFromTraceMark>,
    exception: bool,
    return_from: bool,
    return_to: bool,
}

/// Lifecycle admitted by the interpreter's complete execution-root visitor.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpreterExecutionRootLifecycle {
    /// Ordinary runnable interpreter state.
    Running {
        /// Logical live X-register prefix.
        x_extent: usize,
        /// Logical live Y-stack prefix.
        y_extent: usize,
    },
    /// `hibernate/0`, which retains X0 and the caller continuation.
    Hibernate0,
    /// `hibernate/3`, which retains only the replacement MFA arguments.
    Hibernate3 {
        /// Replacement MFA arity and live X-register prefix.
        arity: usize,
    },
}

/// Typed role of one interpreter-owned root admitted to the scheduler's
/// complete root inventory.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum InterpreterExecutionRootRole {
    /// Live X-register slot.
    XRegister,
    /// Live Y-stack slot.
    YStack,
    /// Sealed native current X slot retained across a real yield.
    NativeIntegerX,
    /// Sealed native current Y slot retained across a real yield.
    NativeIntegerY,
    /// Sealed native parent Y0 retained across a real yield.
    NativeIntegerParent,
    /// Process-dictionary key.
    ProcessDictionaryKey,
    /// Process-dictionary value.
    ProcessDictionaryValue,
    /// Most recently caught stacktrace.
    CaughtStacktrace,
    /// Prebuilt result consumed only by a selected `catch_end` handler.
    CaughtCatchValue,
    /// One live value in the resident exception holder.
    Exception,
    /// Value retained by a yielding native continuation.
    YieldingBif,
    /// Value retained by a higher-order apply continuation.
    PendingApply,
    /// Original X0 retained while a module activation reservation resolves.
    ModuleActivationRetry,
    /// One value awaiting or completing module-operand materialization.
    ResidentOperand,
    /// Stable source and ordered cases for one retried `select_val`.
    ResidentSelectVal,
    /// Original map source retained across sequential GetMapElements writes.
    ResidentGetMapElementsSource,
    /// Snapshotted inputs and unpublished result for one map update.
    ResidentMapUpdate,
    /// Source graph retained by one bounded selected send detach.
    ResidentSendDetach,
    /// List cursor retained by one bounded `erlang:send/3` options scan.
    ResidentSendOptions,
    /// Ordered arguments retained by one bounded persistent-term detach.
    ResidentPersistentTermDetach,
    /// Source retained by one bounded selected trace-pattern detach.
    ResidentTracePatternDetach,
    /// Argument list or detach roots retained by a selected call trace.
    ResidentCallTraceSource,
    /// Original arguments retained during a selected match-spec test detach.
    ResidentMatchSpecTestSource,
    /// Load-info source retained until one Rustler init callback owns it.
    ResidentNifInit,
    /// Collision candidate retained by one selected ETS point operation.
    ResidentEts,
    /// Sources retained by one bounded direct port call detach.
    ResidentPortSource,
    /// Completed process result awaiting immutable cohort publication.
    ResidentCompletedReturn,
    /// Snapshotted operands and unpublished writer for binary construction.
    ResidentWritableConstruction,
    /// Resident inputs and result for one retried fresh native-record build.
    ResidentPutRecord,
    /// One value awaiting or completing module-info materialization.
    ResidentModuleInfo,
    /// Imported request key or key list retained across introspection retry.
    ResidentIntrospectSource,
    /// Ordered arguments and terminal value for one selected stateless BIF.
    ResidentStatelessBif,
    /// Operand roots retained by one bounded lexical semantic operation.
    ResidentLexicalSemantic,
}

/// Failure to preserve the exact one-shot operand materialization contract.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum OperandMaterializationFailure {
    /// The request no longer names the resident holder that reserved it.
    #[error("stale operand materialization request")]
    StaleRequest,
    /// The process has consumed every nonwrapping request generation.
    #[error("operand materialization generation exhausted")]
    GenerationExhausted,
    /// The portable operand does not belong to the retained execution owner.
    #[error("operand locus does not belong to its activated execution owner")]
    ForeignLocus,
    /// The interpreter could not reserve the complete unpublished holder.
    #[error("operand result holder allocation failed")]
    HolderAllocation,
    /// The Move destination could not be validated and reserved before import.
    #[error("operand destination reservation failed")]
    DestinationReservation,
    /// An activated literal batch was required but could not be selected.
    #[error("activated module literal is unavailable")]
    ActivatedLiteralUnavailable,
    /// The complete scheduler root inventory could not be admitted.
    #[error("operand root inventory admission failed")]
    RootInventory,
    /// The prepared module-literal transaction could not commit.
    #[error("operand module-literal install failed")]
    HeapInstall,
}

/// Failure to preserve one exact selected list-deconstruction terminal.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ListDeconstructionFailure {
    /// The request no longer names the same instruction and execution owner.
    #[error("stale list-deconstruction request")]
    StaleRequest,
    /// One destination could not be reserved before inspecting the source.
    #[error("list-deconstruction destination reservation failed")]
    DestinationReservation,
    /// The literal does not belong to the retained activated execution owner.
    #[error("list-deconstruction literal has a foreign activated locus")]
    ForeignLocus,
    /// The owner-qualified literal could not be selected for installation.
    #[error("list-deconstruction activated literal is unavailable")]
    ActivatedLiteralUnavailable,
    /// The complete scheduler root inventory could not be admitted.
    #[error("list-deconstruction root inventory admission failed")]
    RootInventory,
    /// The prepared module-literal transaction could not commit.
    #[error("list-deconstruction module-literal install failed")]
    HeapInstall,
    /// The committed literal did not project as the qualified cons cell.
    #[error("list-deconstruction projection failed")]
    Projection,
}

/// Failure to preserve one exact selected tuple-element terminal.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum TupleElementProjectionFailure {
    /// The request no longer names the same instruction and execution owner.
    #[error("stale tuple-element projection request")]
    StaleRequest,
    /// The destination could not be reserved before inspecting the source.
    #[error("tuple-element destination reservation failed")]
    DestinationReservation,
    /// The literal does not belong to the retained activated execution owner.
    #[error("tuple-element literal has a foreign activated locus")]
    ForeignLocus,
    /// The owner-qualified literal could not be selected for installation.
    #[error("tuple-element activated literal is unavailable")]
    ActivatedLiteralUnavailable,
    /// The complete scheduler root inventory could not be admitted.
    #[error("tuple-element root inventory admission failed")]
    RootInventory,
    /// The prepared module-literal transaction could not commit.
    #[error("tuple-element module-literal install failed")]
    HeapInstall,
}

/// Failure to preserve one exact selected receive candidate transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentReceiveFailure {
    /// The active task no longer owns the candidate named by the request.
    #[error("stale selected receive candidate")]
    StaleCandidate,
    /// The candidate destination could not be reserved before mailbox access.
    #[error("selected receive destination reservation failed")]
    DestinationReservation,
    /// The process mailbox rejected the exact lane, slot, or generation.
    #[error("selected receive mailbox candidate changed")]
    MailboxChanged,
    /// The complete running root inventory could not detach the trace cohort.
    #[error("selected receive trace cohort could not detach")]
    TraceDetach,
    /// The scheduler could not publish the required receive trace event.
    #[error("selected receive trace publication failed")]
    TracePublication,
}

/// Failure to preserve the exact one-shot module-info transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ModuleInfoMaterializationFailure {
    /// The request no longer names the resident holder that reserved it.
    #[error("stale module-info materialization request")]
    StaleRequest,
    /// The process has consumed every nonwrapping request generation.
    #[error("module-info materialization generation exhausted")]
    GenerationExhausted,
    /// The interpreter could not reserve the unpublished result holder.
    #[error("module-info result holder allocation failed")]
    HolderAllocation,
    /// Required metadata does not belong to the retained activated generation.
    #[error("module-info metadata is unavailable from the activated generation")]
    ActivatedLiteralUnavailable,
    /// The enclosing portable answer could not be planned.
    #[error("module-info answer plan could not be prepared")]
    BuildPlan,
    /// The complete scheduler root inventory could not be admitted.
    #[error("module-info root inventory admission failed")]
    RootInventory,
    /// The fused literal and enclosing-term transaction could not commit.
    #[error("module-info term install failed")]
    HeapInstall,
}

#[cfg(test)]
mod selected_trace_pattern_call_cost_tests;

/// Source-free original PutList coordinates for same-slot settlement.
#[doc(hidden)]
#[derive(Debug)]
pub struct ResidentPutListRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    destination: Register,
    operands: [ResidentPutListOperand; 2],
}

/// Source-free original PutTuple coordinates for same-slot settlement.
#[doc(hidden)]
#[derive(Debug)]
pub struct ResidentPutTupleRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    destination: Register,
    arity: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ResidentPutListOperand {
    Register(Register),
    Literal(ModuleValue),
}

impl ResidentPutListOperand {
    fn from_operand(value: &Operand) -> Self {
        match value {
            Operand::Register(register) => Self::Register(*register),
            Operand::Literal(value) => Self::Literal(**value),
        }
    }
}

impl ResidentInitNotificationRetirement {
    fn retire(self) -> std::thread::Result<()> {
        let source = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.source)));
        let detach = self.detach.map_or(Ok(()), |detach| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| detach.retire())) {
                Ok(result) => result,
                Err(incident) => Err(incident),
            }
        });
        match (source, detach) {
            (Err(first), Err(later)) => {
                contain_inline_owned_drop(later);
                Err(first)
            }
            (Err(first), Ok(())) | (Ok(()), Err(first)) => Err(first),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

impl Drop for ResidentInitNotification {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

trait DirectProcessBifTermReadAccess {
    fn with_term_ref(
        &self,
        word: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection>;

    fn with_term_ref_pair(
        &self,
        left: ProcessWord,
        right: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>, RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection>;
}

impl DirectProcessBifTermReadAccess for &dreamvm_process::ProcessTermContext<'_> {
    fn with_term_ref(
        &self,
        word: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection> {
        dreamvm_process::ProcessTermContext::with_term_ref(self, word, read)
            .map_err(BifArgAccessRejection::Resident)
    }

    fn with_term_ref_pair(
        &self,
        left: ProcessWord,
        right: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>, RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection> {
        dreamvm_process::ProcessTermContext::with_term_ref_pair(self, left, right, read)
            .map_err(BifArgAccessRejection::Resident)
    }
}

impl DirectProcessBifTermReadAccess for &dreamvm_term::RegionSetTermReadLoan<'_> {
    fn with_term_ref(
        &self,
        word: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection> {
        (*self)
            .with_term_ref(word, read)
            .map(|_| ())
            .map_err(BifArgAccessRejection::Resident)
    }

    fn with_term_ref_pair(
        &self,
        left: ProcessWord,
        right: ProcessWord,
        read: &mut dyn for<'view> FnMut(RegionSetTermRef<'view>, RegionSetTermRef<'view>),
    ) -> Result<(), BifArgAccessRejection> {
        (*self)
            .with_term_ref_pair(left, right, read)
            .map(|_| ())
            .map_err(BifArgAccessRejection::Resident)
    }
}

/// Lexical argument backend over the running process's existing X prefix.
///
/// The reader is either the ordinary call-scoped context or the scoped
/// callback loan used across one canonical stateless BIF invocation. Neither
/// path allocates a shadow operand cohort or creates a second heap lender.
struct DirectProcessBifTermBackend<'call, Reader> {
    arguments: &'call [ProcessWord],
    context: Reader,
}

impl<Reader: DirectProcessBifTermReadAccess> TermScopeBackend
    for DirectProcessBifTermBackend<'_, Reader>
{
    fn argument_count(&self) -> usize {
        self.arguments.len()
    }

    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let word = self
            .arguments
            .get(index)
            .copied()
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.arguments.len(),
            })?;
        self.context
            .with_term_ref(word, &mut |value| visitor.visit(value))
    }

    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let left_word =
            self.arguments
                .get(left)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.arguments.len(),
                })?;
        let right_word =
            self.arguments
                .get(right)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.arguments.len(),
                })?;
        self.context
            .with_term_ref_pair(left_word, right_word, &mut |left, right| {
                visitor.visit(left, right);
            })
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        let word = self
            .arguments
            .get(index)
            .copied()
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.arguments.len(),
            })?;
        let mut measured = None;
        self.context.with_term_ref(word, &mut |value| {
            measured =
                Some(value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT));
        })?;
        measured
            .expect("one accepted resident term read invokes its visitor once")
            .map_err(BifArgAccessRejection::Projection)
    }
}

fn selected_port_arg_port(
    args: BifArgs<'_>,
    index: usize,
) -> Result<dreamvm_term::Port, ResidentStatelessBifFailure> {
    args.with_term_ref(index, |value| value.as_port())
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .ok_or(ResidentStatelessBifFailure::Dispatch)
}

fn selected_port_arg_pid(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Pid, ResidentStatelessBifFailure> {
    args.with_term_ref(index, |value| value.with_pid(Clone::clone).map_err(|_| ()))
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .ok_or(ResidentStatelessBifFailure::Dispatch)
}

fn selected_port_arg_ref(
    args: BifArgs<'_>,
    index: usize,
) -> Result<dreamvm_term::Ref, ResidentStatelessBifFailure> {
    args.with_term_ref(index, |value| {
        value.with_ordinary_ref(Clone::clone).map_err(|_| ())
    })
    .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
    .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
    .ok_or(ResidentStatelessBifFailure::Dispatch)
}

fn selected_port_arg_atom(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Atom, ResidentStatelessBifFailure> {
    args.with_term_ref(index, |value| value.as_atom())
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .ok_or(ResidentStatelessBifFailure::Dispatch)
}

fn selected_port_arg_small(
    args: BifArgs<'_>,
    index: usize,
) -> Result<i64, ResidentStatelessBifFailure> {
    args.with_term_ref(index, |value| value.as_small())
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
        .ok_or(ResidentStatelessBifFailure::Dispatch)
}

/// Ordered argument roots selected by an existing resident build terminal.
///
/// Explicit selections preserve arbitrary order and duplicate ordinals. A
/// contiguous prefix retains only its count; the original holder still owns
/// every selected execution word and validates each ordinal when pinned.
#[doc(hidden)]
pub enum ResidentBuildArgumentSelection {
    /// Original explicitly selected ordinals in semantic-plan order.
    Explicit(Box<[usize]>),
    /// The original argument prefix `0..count` in semantic-plan order.
    Prefix(usize),
}

impl ResidentBuildArgumentSelection {
    /// Number of argument roots preceding the retained-pin roots.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Explicit(ordinals) => ordinals.len(),
            Self::Prefix(count) => *count,
        }
    }

    /// Whether this build selects no argument roots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate the original argument ordinals, preserving order and duplicates.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len()).filter_map(|index| match self {
            Self::Explicit(ordinals) => ordinals.get(index).copied(),
            Self::Prefix(_) => Some(index),
        })
    }
}

impl From<Box<[usize]>> for ResidentBuildArgumentSelection {
    fn from(ordinals: Box<[usize]>) -> Self {
        Self::Explicit(ordinals)
    }
}

/// Owned result of exactly one lexical selected process-BIF invocation.
#[doc(hidden)]
#[must_use = "a completed process BIF must settle or contain its process"]
pub struct ResidentProcessBifCompletion {
    pub(crate) call: ResidentProcessBifCall,
    pub(crate) invocation: ResidentStatelessBifInvocation,
    pub(crate) effect: Option<dreamvm_process::SelectedProcessBifEffect>,
}

impl Drop for ResidentCompletedReturnHolder {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

/// Immutable lexical coordinates for one completed selected process BIF.
///
/// The call retains module dispatch ownership while the scheduler settles its
/// private terminal. External-call arguments remain in the existing X-register
/// prefix. An admitted inline `Bif` or `GcBif` instead names the resident
/// stateless holder that materialized its exact operand cohort on same-IP
/// replay; those holder words remain roots through direct settlement. The call
/// itself owns only the validated holder coordinate, never a second word
/// cohort.
#[doc(hidden)]
pub struct ResidentProcessBifCall {
    pub(crate) bif: dreamvm_process::ProcessBifIndex,
    pub(crate) resume_ip: usize,
    pub(crate) continuation_ip: Option<usize>,
    pub(crate) failure_ip: Option<usize>,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) destination: Register,
    pub(crate) prepared_destination: ResidentOperandDestination,
    pub(crate) fail: Label,
    pub(crate) tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) argument_count: usize,
    pub(crate) materialized_target: Option<PreparedResidentStatelessBifTarget>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared code entry for OTP's inactive-monitor flush receive.
///
/// The issuing call's arguments remain in its existing register inventory.
/// This rootless preparation retains only the activated OTP module owner and
/// its exact exported entry, never another execution or mailbox owner.
#[doc(hidden)]
pub struct PreparedResidentDemonitorFlush {
    owner: ExecutionModuleOwner,
    entry_ip: usize,
    multi: AtomIndex,
}

/// Prepared activated OTP connection fallback for one monitor-node call.
#[doc(hidden)]
pub struct PreparedResidentMonitorNodeFallback {
    owner: ExecutionModuleOwner,
    entry_ip: usize,
}

/// Publication state of one parked direct process-BIF continuation.
///
/// The state records only which destination terminal already committed. The
/// result or exception itself remains owned by the ordinary register or
/// exception holder, so this is not a second value authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkedResidentProcessBifTrapStage {
    BeforeBody,
    Declined,
    Awaiting,
    Returned,
    Raised,
    RustlerReady,
}

/// Exact lexical continuation paired with one selected pending trap future.
///
/// Arguments remain in the interpreter's X-register prefix and are already
/// covered by the suspended execution root inventory. This holder owns only
/// scalar call coordinates and the thread-bound dispatch borrow that keeps the
/// issuing executable generation alive. It therefore adds no GC root role.
struct ParkedResidentProcessBifTrap {
    pub(crate) call: ResidentProcessBifCall,
    pub(crate) stage: ParkedResidentProcessBifTrapStage,
    pub(crate) fallback: Option<ProcessBifMfaFallback>,
}

/// The original shared dispatch tail after an optional provider declines.
/// Arguments remain in the original register bank and dynamic-apply roots.
struct ProcessBifMfaFallback {
    module: AtomIndex,
    function: AtomIndex,
    arity: u32,
    site: DispatchSite,
}

impl core::fmt::Debug for ResidentProcessBifCall {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentProcessBifCall")
            .field("bif", &self.bif)
            .field("resume_ip", &self.resume_ip)
            .field("continuation_ip", &self.continuation_ip)
            .field("failure_ip", &self.failure_ip)
            .field("site", &self.site)
            .field("destination", &self.destination)
            .field("prepared_destination", &self.prepared_destination)
            .field("fail", &self.fail)
            .field("tail", &self.tail)
            .field("argument_count", &self.argument_count)
            .field("materialized_target", &self.materialized_target.is_some())
            .finish_non_exhaustive()
    }
}

impl ParkedResidentProcessBifTrap {
    fn assert_detached_root_contract(&self) {
        let Self {
            call,
            stage,
            fallback,
        } = self;
        call.assert_detached_root_contract();
        let _: &ParkedResidentProcessBifTrapStage = stage;
        if let Some(ProcessBifMfaFallback {
            module,
            function,
            arity,
            site,
        }) = fallback
        {
            let _: &AtomIndex = module;
            let _: &AtomIndex = function;
            let _: &u32 = arity;
            let _: &DispatchSite = site;
        }
    }
}

impl core::fmt::Debug for ResidentProcessBifCompletion {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentProcessBifCompletion")
            .field("call", &self.call)
            .field("has_effect", &self.effect.is_some())
            .finish_non_exhaustive()
    }
}

impl ResidentProcessBifCompletion {
    /// Split the one-shot package for scheduler settlement.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        ResidentProcessBifCall,
        ResidentStatelessBifInvocation,
        Option<dreamvm_process::SelectedProcessBifEffect>,
    ) {
        (self.call, self.invocation, self.effect)
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Park the completed process BIF for the scheduler and return the stop
    /// that names it.
    ///
    /// # Panics
    ///
    /// Panics if an earlier completion was never taken: one process completes
    /// one process BIF at a time.
    pub(crate) fn publish_process_bif_completion(
        &mut self,
        completion: ResidentProcessBifCompletion,
    ) -> InterpError {
        assert!(
            self.pending_process_bif_completion.is_none(),
            "a process BIF completion is taken before the next one is published"
        );
        self.pending_process_bif_completion = Some(completion);
        InterpError::ProcessBifSettlementReady
    }

    /// Take the completion that a `ProcessBifSettlementReady` stop names.
    #[doc(hidden)]
    pub fn take_process_bif_completion(&mut self) -> Option<ResidentProcessBifCompletion> {
        self.pending_process_bif_completion.take()
    }

    /// Whether a selected direct tail process BIF return is pending.
    #[doc(hidden)]
    #[must_use]
    pub fn is_direct_tail_return_pending(&self) -> bool {
        self.direct_tail_return_pending
    }
}

/// Destroy one unpublished inline-continuation payload without allowing a
/// hostile host destructor to unwind through the running process.
///
/// The selected process-BIF boundary admits native futures and resource pins.
/// Either may carry user-defined drop glue. Inline apply has no scheduler
/// settlement to receive such a payload, so cancellation uses the same
/// two-level panic containment as process-owner retirement: contain the value's
/// destructor, then contain destruction of the first panic payload itself.
fn contain_inline_owned_drop<T>(value: T) {
    let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))).err();
    if let Some(incident) = incident
        && let Err(replacement) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResidentOperandPlan {
    Small(i64),
    Atom(ModuleAtomIndex),
    Nil,
    Image(ModuleTermIndex),
}

/// Typed pre-side-effect request for one module operand.
///
/// The request retains the exact execution owner and a private qualified
/// locus. It exposes neither the locus nor a representation selector. Every
/// portable role has already become the same opaque activated value before
/// this request can leave the interpreter.
#[doc(hidden)]
#[must_use = "an operand materialization request must publish or terminate the resident"]
pub struct OperandMaterializationRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    plan: ResidentOperandPlan,
    destination: ResidentOperandDestination,
    value: ModuleValue,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for OperandMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("OperandMaterializationRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("module", &self.owner.module().module_name())
            .finish_non_exhaustive()
    }
}

impl OperandMaterializationRequest {
    /// Lend the original activated selection without preparing an import owner.
    ///
    /// # Errors
    /// Returns an invalid role or original activated-image coordinate rejection.
    #[doc(hidden)]
    pub fn literal_selection(
        &self,
        index: usize,
    ) -> Result<ActivatedModuleLiteralSelection<'_>, ModuleLiteralValueBatchPreparationRejection>
    {
        if index != 0 {
            return Err(ModuleLiteralValueBatchPreparationRejection::InvalidRole);
        }
        self.owner
            .activated_module()
            .operand(&self.value)
            .map(|operand| operand.into_selection())
            .map_err(|_| ModuleLiteralValueBatchPreparationRejection::InvalidRole)
    }

    /// Prepare the one exact-generation operand under the withdrawn run lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        let coordinates = [ResidentActivatedOperandCoordinate {
            owner: ResidentActivatedOperandOwner::Execution,
            value: self.value,
        }];
        prepare_resident_module_literal_batch(&self.owner, None, coordinates.iter().copied(), lease)
    }
}

struct ResidentOperandCohort {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    plan: ResidentOperandPlan,
    destination: ResidentOperandDestination,
    values: Box<[ProcessWord]>,
    ready: bool,
}

/// Rootless exact-current removal request emitted by `remove_message`.
///
/// The active task keeps the opaque mailbox candidate. This request carries
/// its generation, the `loop_rec` selection coordinate, and the exact
/// `remove_message` coordinate, so it cannot inspect or remove a mailbox entry
/// outside that task.
#[doc(hidden)]
#[must_use = "a selected receive removal request must settle or terminate the resident"]
pub struct ResidentReceiveRemovalRequest {
    generation: core::num::NonZeroU64,
    selection_ip: usize,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ResidentReceiveRemovalRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentReceiveRemovalRequest")
            .field("generation", &self.generation)
            .field("selection_ip", &self.selection_ip)
            .field("resume_ip", &self.resume_ip)
            .finish()
    }
}

impl ResidentReceiveRemovalRequest {
    /// Rootless mailbox generation retained by the scheduler retry holder.
    #[doc(hidden)]
    #[must_use]
    pub const fn generation(&self) -> core::num::NonZeroU64 {
        self.generation
    }
}

struct ResidentReceiveCandidateHolder {
    candidate: dreamvm_process::ResidentReceiveCandidate,
    selection_ip: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResidentOperandDestination {
    X { index: usize, required_len: usize },
    Y { physical_index: usize },
}

/// Exact register publication shape for one selected cons projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListDeconstructionDestination {
    Head {
        register: Register,
        prepared: ResidentOperandDestination,
    },
    Tail {
        register: Register,
        prepared: ResidentOperandDestination,
    },
    HeadTail {
        head_register: Register,
        head_prepared: ResidentOperandDestination,
        tail_register: Register,
        tail_prepared: ResidentOperandDestination,
    },
}

/// Move-only request for one activated-literal cons projection.
///
/// Destination capacity and the post-instruction IP are complete before this
/// value exists. The scheduler installs the exact activated root under the
/// complete running inventory, projects both children into unpublished local
/// slots, then consumes a validated target in one infallible register/IP tail.
#[doc(hidden)]
#[must_use = "a list-deconstruction request must settle or terminate the resident"]
pub struct ListDeconstructionRequest {
    resume_ip: usize,
    continuation_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    value: ModuleValue,
    destination: ListDeconstructionDestination,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ListDeconstructionRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ListDeconstructionRequest")
            .field("resume_ip", &self.resume_ip)
            .field("continuation_ip", &self.continuation_ip)
            .field("module", &self.owner.module().module_name())
            .finish_non_exhaustive()
    }
}

impl ListDeconstructionRequest {
    /// Prepare the sole exact activated root under the withdrawn run lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        let coordinates = [ResidentActivatedOperandCoordinate {
            owner: ResidentActivatedOperandOwner::Execution,
            value: self.value,
        }];
        prepare_resident_module_literal_batch(&self.owner, None, coordinates.iter().copied(), lease)
    }
}

/// Validated allocation-free commit credit for one list projection.
#[doc(hidden)]
#[must_use = "a prepared list projection must publish exactly once"]
pub struct PreparedListDeconstructionTarget {
    continuation_ip: usize,
    destination: ListDeconstructionDestination,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Move-only request for one activated-literal tuple-child projection.
///
/// Destination capacity and the post-instruction IP are complete before this
/// value exists. The scheduler installs the exact activated root under the
/// complete running inventory and consumes a validated target only after the
/// child is held in unpublished resident scratch.
#[doc(hidden)]
#[must_use = "a tuple-element request must settle or terminate the resident"]
pub struct TupleElementProjectionRequest {
    resume_ip: usize,
    continuation_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    value: ModuleValue,
    index: usize,
    destination: Register,
    prepared_destination: ResidentOperandDestination,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for TupleElementProjectionRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("TupleElementProjectionRequest")
            .field("resume_ip", &self.resume_ip)
            .field("continuation_ip", &self.continuation_ip)
            .field("module", &self.owner.module().module_name())
            .field("index", &self.index)
            .field("destination", &self.destination)
            .finish_non_exhaustive()
    }
}

impl TupleElementProjectionRequest {
    /// Prepare the sole exact activated tuple root under the withdrawn lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        let coordinates = [ResidentActivatedOperandCoordinate {
            owner: ResidentActivatedOperandOwner::Execution,
            value: self.value,
        }];
        prepare_resident_module_literal_batch(&self.owner, None, coordinates.iter().copied(), lease)
    }

    /// Exact tuple child selected by the validated opcode.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }
}

/// Validated allocation-free commit credit for one tuple-child projection.
#[doc(hidden)]
#[must_use = "a prepared tuple-element projection must publish exactly once"]
pub struct PreparedTupleElementProjectionTarget {
    continuation_ip: usize,
    prepared_destination: ResidentOperandDestination,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

struct UpdateRecordBuildRecipe {
    arity: usize,
    source: usize,
    updates: Box<[(usize, usize)]>,
    local_root_count: usize,
}

impl UpdateRecordBuildRecipe {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, UpdateRecordMaterializationFailure> {
        PreparedTermBuildPlan::build(self.local_root_count, |builder, roots| {
            let source = builder.existing(
                roots
                    .get(self.source)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut updates = Vec::new();
            updates
                .try_reserve_exact(self.updates.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if updates.capacity() != self.updates.len() {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            for (field, ordinal) in self.updates.iter().copied() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                updates.push((field, value));
            }
            let result = builder.tuple_update(source, self.arity, &updates)?;
            builder.select_result(result)
        })
        .map_err(|_| UpdateRecordMaterializationFailure::BuildPlan)
    }
}

/// One process-dictionary operation selected by the seven Erlang BIF MFAs.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDictionaryOperation {
    GetAll,
    Get,
    Put,
    EraseAll,
    Erase,
    GetKeys,
    GetKeysForValue,
}

impl ProcessDictionaryOperation {
    const fn arity(self) -> usize {
        match self {
            Self::GetAll | Self::EraseAll | Self::GetKeys => 0,
            Self::Get | Self::Erase | Self::GetKeysForValue => 1,
            Self::Put => 2,
        }
    }
}

/// One dictionary coordinate selected as a semantic result-build root.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDictionaryBuildRoot {
    Key(usize),
    Value(usize),
}

#[derive(Clone, Copy, Debug)]
enum ProcessDictionaryResultShape {
    Undefined,
    Existing,
    Pairs(usize),
    Keys(usize),
}

impl ProcessDictionaryResultShape {
    fn prepare_plan(
        self,
        local_root_count: usize,
    ) -> Result<PreparedTermBuildPlan, ResidentStatelessBifFailure> {
        PreparedTermBuildPlan::build(local_root_count, move |builder, roots| {
            let result = match self {
                Self::Undefined => builder.atom(Atom::known("undefined"))?,
                Self::Existing => builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                Self::Pairs(pair_count) => {
                    let mut list = builder.nil()?;
                    for pair in (0..pair_count).rev() {
                        let key = builder.existing(
                            roots
                                .get(pair * 2)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let value = builder.existing(
                            roots
                                .get(pair * 2 + 1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let entry = builder.tuple(&[key, value])?;
                        list = builder.cons(entry, list)?;
                    }
                    list
                }
                Self::Keys(key_count) => {
                    let mut list = builder.nil()?;
                    for key in (0..key_count).rev() {
                        let key = builder.existing(
                            roots
                                .get(key)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        list = builder.cons(key, list)?;
                    }
                    list
                }
            };
            builder.select_result(result)
        })
        .map_err(|rejection| match rejection {
            RegionSetTermBuildRejection::Allocation => {
                ResidentStatelessBifFailure::ProcessDictionaryBuildAllocation
            }
            _ => ResidentStatelessBifFailure::TerminalInstall,
        })
    }
}

/// Prepared semantic result for one process-dictionary holder.
#[doc(hidden)]
#[must_use = "a prepared process-dictionary result must publish exactly once"]
pub struct PreparedResidentProcessDictionary {
    target: PreparedResidentProcessDictionaryTarget,
    plan: PreparedTermBuildPlan,
    roots: Box<[ProcessDictionaryBuildRoot]>,
}

impl PreparedResidentProcessDictionary {
    /// Exact dictionary roots used by the semantic result build.
    #[must_use]
    pub fn roots(&self) -> &[ProcessDictionaryBuildRoot] {
        &self.roots
    }

    /// Consume the prepared semantic plan while preserving its commit credit.
    pub fn into_parts(
        self,
    ) -> (
        PreparedResidentProcessDictionaryTarget,
        PreparedTermBuildPlan,
        Box<[ProcessDictionaryBuildRoot]>,
    ) {
        (self.target, self.plan, self.roots)
    }
}

/// Allocation-free commit credit for one process-dictionary holder.
#[doc(hidden)]
#[must_use = "a prepared process-dictionary target must commit exactly once"]
pub struct PreparedResidentProcessDictionaryTarget {
    generation: core::num::NonZeroU64,
    bif: BifRef,
    operation: ProcessDictionaryOperation,
    matched: Option<usize>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Allocation-free postcommit coordinate for the reserved operand holder.
#[doc(hidden)]
#[must_use = "a prepared operand target must publish after commit"]
pub struct PreparedResidentOperandTarget {
    generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

enum PreparedOperand {
    Register(Register),
    UnwrittenX,
    Resident { generation: core::num::NonZeroU64 },
}

/// One-shot publication partition for the private resident operand cohort.
#[doc(hidden)]
#[must_use = "a committed operand cohort must publish before the resident resumes"]
pub struct ResidentOperandResultPartition<'slot> {
    holder: &'slot mut ResidentOperandCohort,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ResidentOperandResultPartition<'_> {
    /// Publish the exact ordered batch into its allocation-complete holder.
    ///
    /// # Panics
    ///
    /// Panics if the committed cohort does not contain the sole reserved result.
    pub fn publish(self, results: dreamvm_gc::ProcessBuiltTermCohort) {
        assert_eq!(
            results.len(),
            self.holder.values.len(),
            "one selected module operand produces one resident result"
        );
        let mut values = results.into_values();
        values
            .next()
            .expect("one selected module operand produces one resident result")
            .publish_into(&mut self.holder.values[0]);
        assert!(values.next().is_none());
        self.holder.ready = true;
    }
}

struct ResidentPutRecordCohort {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    continuation_ip: usize,
    destination: Register,
    prepared_destination: ResidentOperandDestination,
    execution_owner: ExecutionModuleDispatchBorrow,
    definition_owner: Option<ExecutionModuleDispatchBorrow>,
    existing_input_count: usize,
    kind: PutRecordMaterializationKind,
    values: Box<[ProcessWord]>,
    ready: bool,
}

/// Allocation-free coordinate for one validated fresh-record holder.
#[doc(hidden)]
pub struct PreparedResidentPutRecordTarget {
    generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Sole postcommit result partition for one fresh-record holder.
#[doc(hidden)]
pub struct ResidentPutRecordResultPartition<'slot> {
    slot: &'slot mut ProcessWord,
    ready: &'slot mut bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ResidentPutRecordResultPartition<'_> {
    /// Publish the sole fused build result.
    pub fn publish(self, result: dreamvm_gc::ProcessBuiltTerm) {
        result.publish_into(self.slot);
        *self.ready = true;
    }
}

struct ResidentSelectValCohort {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    fail: Label,
    labels: Box<[Label]>,
    values: Box<[ProcessWord]>,
    literal_source: bool,
    target: Option<Label>,
}

impl ResidentMapQueryBifOperation {
    fn is_key_test(self) -> bool {
        matches!(self, Self::ErlangIsMapKey | Self::MapsIsKey)
    }

    fn selects_value(self) -> bool {
        !self.is_key_test()
    }

    fn arity(self) -> usize {
        usize::from(matches!(self, Self::MapsGetDefault)) + 2
    }

    fn mfa(self) -> (&'static str, &'static str) {
        match self {
            Self::ErlangMapGet => ("erlang", "map_get"),
            Self::ErlangIsMapKey => ("erlang", "is_map_key"),
            Self::MapsGet | Self::MapsGetDefault => ("maps", "get"),
            Self::MapsFind => ("maps", "find"),
            Self::MapsTake => ("maps", "take"),
            Self::MapsIsKey => ("maps", "is_key"),
        }
    }

    fn error_format_module(self) -> &'static str {
        match self {
            Self::ErlangMapGet | Self::ErlangIsMapKey => "erl_erts_errors",
            Self::MapsGet
            | Self::MapsGetDefault
            | Self::MapsFind
            | Self::MapsTake
            | Self::MapsIsKey => "erl_stdlib_errors",
        }
    }
}

/// One staged descendant root under the current lexical semantic holder.
#[doc(hidden)]
#[must_use = "a lexical semantic root admission must fulfill or cancel"]
#[derive(Debug)]
pub struct LexicalSemanticRootAdmission {
    resume_ip: usize,
    source_role: usize,
    target_role: usize,
    need: PreparedMapUpdateResidentSemanticRootNeed,
    fulfillment: MapUpdateSemanticRootFulfillmentState,
}

impl LexicalSemanticRootAdmission {
    #[doc(hidden)]
    pub const fn resume_ip(&self) -> usize {
        self.resume_ip
    }

    #[doc(hidden)]
    pub const fn source_role(&self) -> usize {
        self.source_role
    }

    #[doc(hidden)]
    pub const fn target_role(&self) -> usize {
        self.target_role
    }

    #[doc(hidden)]
    pub fn need(&self) -> &PreparedMapUpdateResidentSemanticRootNeed {
        &self.need
    }

    #[doc(hidden)]
    pub fn begin_fulfillment(&mut self) -> bool {
        if self.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending {
            return false;
        }
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::InFlight;
        true
    }

    #[doc(hidden)]
    pub fn restore_unfulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only an in-flight lexical root admission can be restored"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Pending;
    }

    #[doc(hidden)]
    pub fn mark_fulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only an in-flight lexical root admission can complete"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Fulfilled;
    }
}

/// Allocation-free postcommit coordinate for one resident SelectVal cohort.
#[doc(hidden)]
#[must_use = "a prepared select_val target must publish after commit"]
pub struct PreparedResidentSelectValTarget {
    generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One-shot publication partition for the private SelectVal cohort.
#[doc(hidden)]
#[must_use = "a committed select_val cohort must publish before comparison"]
pub struct ResidentSelectValResultPartition<'slot> {
    holder: &'slot mut ResidentSelectValCohort,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ResidentSelectValResultPartition<'_> {
    /// Publish the activated source and cases into their reserved root slots.
    ///
    /// # Panics
    ///
    /// Panics if the committed result count differs from the activated roles
    /// reserved by this holder.
    pub fn publish(self, results: dreamvm_gc::ProcessBuiltTermCohort) {
        let first_result = usize::from(!self.holder.literal_source);
        assert_eq!(
            results.len(),
            self.holder.values.len() - first_result,
            "one select_val result exists for each activated role"
        );
        for (result, slot) in results
            .into_values()
            .zip(&mut self.holder.values[first_result..])
        {
            result.publish_into(slot);
        }
    }
}

impl InterpreterExecutionRootRole {
    /// Every role in exact ordinal order.
    #[doc(hidden)]
    pub const ALL: [Self; 33] = [
        Self::XRegister,
        Self::YStack,
        Self::NativeIntegerX,
        Self::NativeIntegerY,
        Self::NativeIntegerParent,
        Self::ProcessDictionaryKey,
        Self::ProcessDictionaryValue,
        Self::CaughtStacktrace,
        Self::CaughtCatchValue,
        Self::Exception,
        Self::YieldingBif,
        Self::PendingApply,
        Self::ModuleActivationRetry,
        Self::ResidentOperand,
        Self::ResidentSelectVal,
        Self::ResidentGetMapElementsSource,
        Self::ResidentMapUpdate,
        Self::ResidentSendDetach,
        Self::ResidentSendOptions,
        Self::ResidentPersistentTermDetach,
        Self::ResidentTracePatternDetach,
        Self::ResidentCallTraceSource,
        Self::ResidentMatchSpecTestSource,
        Self::ResidentNifInit,
        Self::ResidentEts,
        Self::ResidentPortSource,
        Self::ResidentCompletedReturn,
        Self::ResidentWritableConstruction,
        Self::ResidentPutRecord,
        Self::ResidentModuleInfo,
        Self::ResidentIntrospectSource,
        Self::ResidentStatelessBif,
        Self::ResidentLexicalSemantic,
    ];

    const COUNT: usize = Self::ALL.len();
}

use dreamvm_process::yielding_roots::ResidentYieldingRootSlab;
#[cfg(test)]
use dreamvm_process::yielding_roots::ResidentYieldingRootSlot;

#[cfg(test)]
mod selected_resident_yielding_root_tests;

#[cfg(test)]
mod selected_resident_yielding_snapshot_tests;

use dreamvm_process::yielding_roots::ResidentYieldingSemanticPair;

/// Process-owned roots and source-free progress for one ordinary lexical
/// semantic operation that includes a resident operand.
///
/// The exact operand words and every descendant admitted by the existing
/// rooted Hybrid protocol remain in this holder. The lower workspace retains
/// only role ordinals and immutable semantic receipts. Collection rewrites the
/// words through the interpreter root inventory, then refreshes every
/// publication-relative identity without replaying completed semantic work.
struct ResidentLexicalSemanticHolder {
    identity: Option<ResidentLexicalSemanticIdentity>,
    roots: Vec<ProcessWord>,
    semantic_root_admission: Option<usize>,
    semantics: PreparedMapUpdateCandidateSemanticWorkspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentLexicalSemanticIdentity {
    Pair {
        resume_ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
        left_role: Option<usize>,
        right_role: Option<usize>,
    },
    Hash {
        resume_ip: usize,
        root_role: usize,
    },
}

impl ResidentLexicalSemanticHolder {
    fn new() -> Self {
        Self {
            identity: None,
            roots: Vec::new(),
            semantic_root_admission: None,
            semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
        }
    }

    fn clear(&mut self) {
        self.identity = None;
        self.roots.clear();
        self.semantic_root_admission = None;
        self.semantics.clear();
    }

    fn root_count(&self) -> usize {
        self.roots.len()
    }

    fn postcollection_geometry(&self) -> Option<(u64, usize, usize)> {
        let (resume_ip, base_roots_len) = match self.identity? {
            ResidentLexicalSemanticIdentity::Pair {
                resume_ip,
                left_role,
                right_role,
                ..
            } => (
                resume_ip,
                usize::from(left_role.is_some()) + usize::from(right_role.is_some()),
            ),
            ResidentLexicalSemanticIdentity::Hash { resume_ip, .. } => (resume_ip, 1),
        };
        let generation = u64::try_from(resume_ip).ok()?.checked_add(1)?;
        let semantic_roots_len = self.roots.len().checked_sub(base_roots_len)?;
        Some((generation, base_roots_len, semantic_roots_len))
    }
}

/// Immutable declaration paired with one later execution-root enumeration.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterpreterExecutionRootCounts {
    counts: [usize; InterpreterExecutionRootRole::COUNT],
}

impl InterpreterExecutionRootCounts {
    /// Exact number of slots declared for one typed role.
    #[must_use]
    pub const fn get(&self, role: InterpreterExecutionRootRole) -> usize {
        self.counts[role as usize]
    }
}

// ---------------------------------------------------------------------------
// ProcessImpl<P> and Process alias
// ---------------------------------------------------------------------------

/// Owner-minted proof that a scheduler boundary retains no separate public
/// call root segment.
///
/// Public-call arguments currently live in the interpreter X-register prefix
/// and are therefore admitted by the ordinary execution-root schema. There is
/// no independent call-frame storage at a scheduler collection boundary.
#[doc(hidden)]
pub struct PublicCallRootAuthority {
    _private: (),
}

impl PublicCallRootAuthority {
    /// Retain the owner-minted proof through the root-inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// Zero-root authorities owned by one interpreter process.
#[doc(hidden)]
pub struct InterpreterRootAuthorities {
    public_call: PublicCallRootAuthority,
}

impl InterpreterRootAuthorities {
    /// Consume the sealed public-call authority for scheduler classification.
    #[doc(hidden)]
    pub fn into_public_call(self) -> PublicCallRootAuthority {
        self.public_call
    }
}

struct PendingCallableAdmissionRetry {
    retry: Option<dreamvm_code_server::CallableGenerationRetry>,
    direct: bool,
}

/// Outer lexical inputs of a selected dynamic apply whose target operands may
/// be detached by a scheduler settlement. Nested apply intercepts retain one
/// frame each, in outer-to-inner order, until that settlement can replay the
/// original instruction or commit its terminal.
struct SelectedDynamicApplyOuter {
    resume_ip: usize,
    owner: ExecutionModuleCatchOwner,
    roots: [ProcessWord; 3],
    arity: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ModuleActivationRetryOperation {
    OrdinaryPurge {
        is_hard: bool,
        return_shape: dreamvm_process::PurgeReturnShape,
    },
    FailedOnLoadPurge,
    LoadNif,
    TracePattern,
}

/// Exact code-mutation instruction retained while another module activation
/// owns the mutation lane. The retry observation is moved into `pending_trap`;
/// operation metadata stays process-owned until the same instruction replays.
/// Direct calls keep X0 in the sidecar below. Dynamic apply restores its
/// complete pre-splat register shape and replays from the ordinary X inventory.
enum ModuleMutationRetryObservation {
    Activation(dreamvm_code_server::ModuleActivationRetry),
    Permission(dreamvm_code_server::CodePermissionRetry),
}

struct PendingModuleActivationRetry {
    retry: Option<ModuleMutationRetryObservation>,
    operation: ModuleActivationRetryOperation,
    module: Atom,
    instruction_ip: usize,
    original_x0: Option<ProcessWord>,
}

impl PendingModuleActivationRetry {
    fn root_count(&self) -> usize {
        usize::from(self.original_x0.is_some())
    }
}

struct ModuleActivationRetryWake;

impl dreamvm_error::ResumeRecipe for ModuleActivationRetryWake {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let placeholder = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(placeholder)
        })
    }
}

/// Destination-scoped completion for one old-generation callable-admission
/// retry. The wait itself owns no process term; after it resolves, the
/// scheduler installs this recipe under the exact destination process before
/// replaying the retained direct or higher-order call.
struct CallableAdmissionRetryWake;

impl dreamvm_error::ResumeRecipe for CallableAdmissionRetryWake {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let placeholder = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(placeholder)
        })
    }
}

/// Opaque process half of one retained `code:load_binary/3` purge handshake.
///
/// The code service retains the validated candidate and serialized operation
/// claim. This move-only sidecar carries no module bytes, filename, prepared
/// candidate, or code-server authority. It only coordinates the existing CPC
/// lifecycle with that retained operation and awaits its final result.
enum PendingLoadBinaryPurge {
    Initial(code_service::LoadBinaryPurgeClient),
    AwaitingFinal {
        control: code_service::LoadBinaryPurgeClient,
        drain_deferred_hard_signals: bool,
    },
}

enum PurgeStart {
    NoOldGeneration,
    Busy,
    FailedTerminal,
    ActivationReserved(dreamvm_code_server::ModuleActivationRetry),
    PermissionBusy(dreamvm_code_server::CodePermissionRetry),
    ExistingPurge(dreamvm_code_server::CallableGenerationRetry),
    Trapped(dreamvm_process::TrapFuture),
}

/// Root-free terminal answer for one callable-generation purge.
///
/// The purge coordinator retains only scalar lifecycle facts while a process
/// is parked. Default execution materializes the shape directly; selected
/// execution hands the same facts to a destination-scoped result builder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PurgeAnswer {
    Boolean(bool),
    HardTuple { was_old: bool, did_kill: bool },
}

impl PurgeAnswer {
    fn from_shape(
        return_shape: dreamvm_process::PurgeReturnShape,
        was_old: bool,
        did_kill: bool,
    ) -> Self {
        match return_shape {
            dreamvm_process::PurgeReturnShape::Boolean => Self::Boolean(did_kill),
            dreamvm_process::PurgeReturnShape::HardPurgeTuple => {
                Self::HardTuple { was_old, did_kill }
            }
        }
    }

    fn into_compatibility(self) -> ResidentCompatibilityBuildAnswer {
        let boolean = |value: bool| erly_symbols::Atom::known(if value { "true" } else { "false" });
        match self {
            Self::Boolean(value) => ResidentCompatibilityBuildAnswer::Atom(boolean(value)),
            Self::HardTuple { was_old, did_kill } => {
                ResidentCompatibilityBuildAnswer::Tuple2Atoms(boolean(was_old), boolean(did_kill))
            }
        }
    }

    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let boolean = |builder: &mut TermBuilder<'build>, value: bool| {
            builder.atom(erly_symbols::Atom::known(if value {
                "true"
            } else {
                "false"
            }))
        };
        match self {
            Self::Boolean(value) => boolean(builder, value),
            Self::HardTuple { was_old, did_kill } => {
                let was_old = boolean(builder, was_old)?;
                let did_kill = boolean(builder, did_kill)?;
                builder.tuple(&[was_old, did_kill])
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PurgePreparation {
    OldGeneration,
    FailedOnLoad,
}

/// Scalar state proving that one ordinary process is the VM-private on-load
/// coordinator for an exact canonical module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnLoadCoordinatorPhase {
    /// The process is executing the pending module's exact hook owner.
    CallingHook,
    /// The hook returned `ok`; the scheduler must publish through CodeService.
    PublishReady,
    /// The hook failed and the exact rejected candidate is in purge completion.
    PurgingFailed,
    /// CodeServer closure or stale candidate identity made purge unavailable.
    FailedTerminal,
}

/// Root-free interpreter side of the scheduler's typed coordinator task.
#[derive(Debug)]
pub struct OnLoadCoordinatorState {
    module: Atom,
    phase: OnLoadCoordinatorPhase,
    candidate: Option<Arc<dreamvm_code_server::StagedModuleToken>>,
}

impl OnLoadCoordinatorState {
    /// Borrow the canonical module identity retained by the coordinator.
    pub fn module(&self) -> &Atom {
        &self.module
    }

    /// Observe the scalar protocol phase.
    pub fn phase(&self) -> OnLoadCoordinatorPhase {
        self.phase
    }
}

impl PendingLoadBinaryPurge {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Initial(control) | Self::AwaitingFinal { control, .. } => {
                let _: &code_service::LoadBinaryPurgeClient = control;
            }
        }
    }
}

/// The original entry hooks remaining after actual BEAM target admission.
enum AdmittedBeamEntryHooks {
    Local {
        label: Label,
        kind: NativeLocalCallKind,
    },
    Native {
        argument_arity: u32,
        kind: NativeLocalCallKind,
    },
    None,
}

/// A call whose original frame and target-IP transition have committed.
/// Arguments remain in the original X bank under the exact target generation.
struct AdmittedBeamCallEntry {
    owner: Arc<ExecutionModuleOwnerRecord>,
    ip: usize,
    arity: u32,
    hooks: AdmittedBeamEntryHooks,
}

impl AdmittedBeamCallEntry {
    fn assert_detached_root_contract(&self) {
        let Self {
            owner,
            ip,
            arity,
            hooks,
        } = self;
        let _: &Arc<ExecutionModuleOwnerRecord> = owner;
        let _: &usize = ip;
        let _: &u32 = arity;
        match hooks {
            AdmittedBeamEntryHooks::Local { label, kind } => {
                let _: &Label = label;
                let _: &NativeLocalCallKind = kind;
            }
            AdmittedBeamEntryHooks::Native {
                argument_arity,
                kind,
            } => {
                let _: &u32 = argument_arity;
                let _: &NativeLocalCallKind = kind;
            }
            AdmittedBeamEntryHooks::None => {}
        }
    }
}

/// Paid source of one original call still undergoing same-IP admission.
/// This contains neither arguments nor an independently resolved target.
struct PaidCallSource {
    owner: Arc<ExecutionModuleOwnerRecord>,
    ip: usize,
}

impl PaidCallSource {
    fn matches(&self, owner: &ExecutionModuleOwner, ip: usize) -> bool {
        self.ip == ip && Arc::ptr_eq(&self.owner, &owner.record)
    }

    fn assert_detached_root_contract(&self) {
        let Self { owner, ip } = self;
        let _: &Arc<ExecutionModuleOwnerRecord> = owner;
        let _: &usize = ip;
    }
}

/// The original stopped register prefix and its exact dispatch generation.
/// This retains no register words and cannot admit execution.
struct SavedDebuggerXContext {
    owner: Arc<ExecutionModuleOwnerRecord>,
    ip: usize,
    live: usize,
}

impl SavedDebuggerXContext {
    fn at_source(
        owner: &Arc<ExecutionModuleOwnerRecord>,
        ip: usize,
        instruction: &Instruction,
    ) -> Option<Self> {
        let live = match instruction {
            Instruction::Call { arity, .. } | Instruction::CallOnly { arity, .. } => {
                *arity as usize
            }
            Instruction::Return => 1,
            _ => return None,
        };
        Some(Self {
            owner: Arc::clone(owner),
            ip,
            live,
        })
    }

    fn assert_detached_root_contract(&self) {
        let Self { owner, ip, live } = self;
        let _: &Arc<ExecutionModuleOwnerRecord> = owner;
        let _: &usize = ip;
        let _: &usize = live;
    }
}

/// Per-process interpreter state, generic over the pool's scheduling policy.
///
/// `ProcessImpl<P>` carries a `PhantomData<P>` so the monomorphized dispatcher
/// can specialize per policy without runtime cost. The policy type is a
/// zero-sized marker; no policy data is stored in the process.
///
/// For most uses, prefer the [`Process`] type alias instead.
pub struct ProcessImpl<P: SchedulingPolicy> {
    x_regs: Vec<ProcessWord>,

    y_stack: Vec<ProcessWord>,
    /// Owner-minted nil immediate used to clear latent register slots.
    ///
    /// This is an inert value, not a root or owner capability. The migration
    /// constructor obtains it from the exact resident process scope before the
    /// task publishes.
    nil_word: ExecutionWord,
    native_local_call: selected_native_entry::NativeLocalCallControl,
    /// Logical Y-stack depth (the watermark).
    ///
    /// Invariant: `y_stack.len() >= y_top` at all times.
    ///
    /// `Allocate` increments `y_top` (and grows `y_stack` if needed).
    /// `Deallocate` / `Trim` / `raise_exception` decrement `y_top`. Slots
    /// above the watermark remain initialized while a return or outer catch
    /// can restore them. Only the unrestorable tail is retired; the Vec keeps
    /// its allocation for reuse. Y(idx) reads/writes are bounds-checked
    /// against `y_top`, not `y_stack.len()`.
    ///
    /// OTP analogue: BEAM's E-pointer advances on Deallocate without
    /// freeing the memory above it; DREAM's `y_top` watermark mirrors that.
    pub y_top: usize,
    /// Logical words occupied in OTP's combined heap/stack block.
    ///
    /// This is `y_top` plus one saved-CP word for every open Allocate frame,
    /// maintained only by stack-mutating instructions. The Rust Y stack and
    /// call stack remain separate; this counter supplies their BEAM-visible
    /// memory cost to O(1) heap-capacity checks.
    pub stack_words: usize,
    /// Call-return stack. Pushed on `Call`; popped on `Return`.
    pub call_stack: Vec<ReturnFrame>,
    /// Reduction counter.
    ///
    /// Decremented by `P::CostModel::cost(op)` per instruction. When
    /// `P::ALLOW_PREEMPTION` is true and `P::YieldStrategy::should_yield`
    /// returns true, the dispatcher will yield (v0.2+ with scheduler). At
    /// v0.1 there is no scheduler; the counter is present so v0.2 can wire
    /// the yield path without changing the `ProcessImpl` layout. Initial value
    /// is `P::SLOT_BUDGET`.
    pub fcalls: i32,
    /// Budget changes made by virtual work, excluded from public reductions.
    /// A negative correction preserves already completed ordinary overshoot
    /// when virtual work restores the normalized exhausted-budget floor.
    virtual_reduction_adjustment: i64,
    /// Instruction pointer: offset into `DreamModule::instructions`.
    pub ip: usize,
    /// Process identity.
    pub pid: Pid,

    exception: Option<ResidentException>,
    /// Catch/try frame stack.
    ///
    /// Pushed by `catch` and `try` opcodes; popped by `catch_end`, `try_end`,
    /// and `try_case`. When an exception propagates, the dispatch loop scans
    /// this stack to find the nearest handler frame and unwinds to it.
    ///
    /// Each frame carries the handler label (to jump to) and the call-stack
    /// depth at the time the frame was pushed (for unwinding the call stack).
    ///
    /// OTP: in the C BEAM each `catch` pushes a handler address into a Y
    /// register slot; `c_p->catches` tracks the count. DREAM uses an explicit
    /// side-stack so the dispatch loop can scan it without walking Y registers.
    pub catch_stack: Vec<dreamvm_error::CatchFrame>,
    /// Parallel stack: the exact continuation owner that was active when each
    /// catch/try frame was pushed. Entries map 1:1 to `catch_stack` entries.
    ///
    /// Cross-module exception unwinding: when an exception is raised inside a
    /// callee that was entered via a cross-module call (e.g. `gen:init_it2` calls
    /// `ApplyLast` targeting `gen_server`), the handler lives in the caller's
    /// module (e.g. `proc_lib`). Without this stack, `raise_exception` would use
    /// the *current* module to resolve the handler label -- which is wrong and
    /// produces spurious `function_clause` errors when Label N maps to a different
    /// function in the foreign module.
    ///
    /// Each continuation stores the prefix-maximum Y ceiling for its catch
    /// entry while remaining in the same whole-owner carrier.
    ///
    /// OTP: the C BEAM carries the handler IP as an absolute pointer so
    /// module-switching is transparent. DREAM uses module-relative label offsets,
    /// so the exact generation owner must be recoverable at unwind time.
    module_catch_stack: Vec<ExecutionModuleCatchContinuation>,
    /// Shared reference to the current module, set by `dispatch_loop` at entry.
    ///
    /// Needed by the legacy synchronous callback path and selected
    /// `Env::apply` inline imports when they re-enter the dispatch loop.
    /// The `Arc` is clone-cheap (O(1) refcount) so re-entering is low-overhead.
    ///
    /// `None` until the first `dispatch_loop` entry; set lazily at entry time.
    /// Reset to `None` in `ProcessImpl::new` so fresh processes start without a
    /// stale reference.
    pub module: Option<Arc<ActivatedExecutionModule>>,
    /// Shared reference to the BIF dispatch table, set by `dispatch_loop` at entry.
    ///
    /// Required by the same synchronous inline/legacy callback path as
    /// `module`: recursive dispatch needs the BIF table. Set alongside
    /// `module` at `dispatch_loop` entry.
    pub bif_table: Option<Arc<dreamvm_bif_erlang::BifTable>>,
    /// Shared reference to the global module table, set by `dispatch_loop` at
    /// entry when the scheduler provides a `ProcessBifCtx`.
    ///
    /// Dispatch copies this table from [`ProcessBifCtx`] when available.
    /// Callable resolution uses it to locate an activated defining module
    /// outside the process's current module. A context table takes precedence
    /// over this retained table; absent entries cannot authorize a callable
    /// generation.
    ///
    /// OTP: the C BEAM uses absolute code pointers so closure resolution is
    /// implicit; the closure's `ErlFunEntry` already points at the right
    /// instruction. DREAM's module-relative IP needs an explicit table lookup.
    pub module_table: Option<Arc<ModuleDispatchTable>>,
    /// Code-generation epoch for this process's VM execution context.
    ///
    /// Scheduled processes receive the `Environment` handle at slot entry.
    /// Standalone interpreter calls receive a fresh epoch at dispatcher entry,
    /// so cache invalidation never consults process-global state. `None` only
    /// exists between process construction and first dispatch.
    pub code_load_epoch: Option<Arc<CodeLoadEpoch>>,

    pdict: Vec<(ProcessWord, ProcessWord)>,
    /// One table-owned selected persistent-term transaction at the current call.
    resident_persistent_term: Option<ResidentPersistentTermHolder>,

    next_resident_persistent_term_generation: core::num::NonZeroU64,
    /// Rooted composite semantic state for an ordinary lexical opcode.
    resident_lexical_semantic: ResidentLexicalSemanticHolder,
    /// One table-owned selected ETS transaction at the current call.
    resident_ets: ResidentEtsOwner,
    resident_port_source: Option<ResidentPortSourceHolder>,
    parked_port_request: Option<ResidentPortSettlementRequest>,
    completed_return: Option<ResidentCompletedReturnHolder>,
    /// OTP's caller-local ETS super-user access flag.
    ets_super_user: bool,
    /// LIFO fold callbacks parked while their ordinary BEAM fun executes.
    parked_resident_ets_folds: Vec<ResidentEtsOwner>,

    next_resident_ets_generation: core::num::NonZeroU64,
    /// Current cross-module dispatch module.
    ///
    /// Tracks the module that `cur_module` was set to during cross-module
    /// `CallExt`/`CallExtOnly`/`erlang:apply` dispatch. Persists across
    /// scheduler park/wake cycles so the dispatch loop can restore `cur_module`
    /// to the correct module when a process resumes after being parked in a
    /// `receive` inside a cross-module callee.
    ///
    /// ## Why this is separate from `module`
    ///
    /// `process.module` is the HOME module of the entry function, used by
    /// synchronous inline/legacy apply to resolve closure labels. It never changes during a
    /// process's lifetime.  `dispatch_module` is the CURRENT active module:
    /// it changes on every cross-module call/return so the next resume
    /// starts executing in the right instruction stream.
    ///
    /// `None` until the first cross-module dispatch; `Some(m)` thereafter
    /// and kept up-to-date by the dispatch loop.
    ///
    /// OTP: the C BEAM uses absolute code pointers so there is no
    /// "current module" to persist; the IP implicitly identifies the module.
    /// DREAM's module-relative IP requires an explicit save.
    dispatch_module: Option<ExecutionModuleOwner>,
    /// Move-only coordination for a retained `code:load_binary/3` operation.
    ///
    /// Installed only for an actual code-service submission. A private marker
    /// starts the existing hard-purge scan after candidate validation; normal
    /// completion or any exception clears this sidecar before BEAM resumes.
    pending_load_binary_purge: Option<PendingLoadBinaryPurge>,
    /// Exact old-generation terminal authority for the one purge scan owned by
    /// this process. The token contains no `Term`. Drop aborts an unclaimed
    /// scan, while Drop after a hard claim closes admission permanently and
    /// leaves physical retirement to lease drain. It is installed before CPC
    /// fanout and consumed only by the matching abort or complete transition.
    callable_purge_token: Option<CallablePurgeToken>,
    /// Root-free exact-module state for the hidden on-load coordinator.
    on_load_coordinator: Option<OnLoadCoordinatorState>,
    /// Wakeable old-generation admission wait owned by this process.
    /// Higher-order call terms live in `PendingApplyFun`; direct opcodes retain
    /// only X0 because trap completion overwrites that register.
    pending_callable_admission: Option<PendingCallableAdmissionRetry>,

    pending_callable_admission_root: Option<ProcessWord>,
    /// Original `apply/2,3` inputs retained while a source-detaching target
    /// operation owns the expanded X prefix. The `PendingApply` root role
    /// inventories every frame, including nested dynamic apply calls.
    pending_dynamic_apply_outer: Vec<SelectedDynamicApplyOuter>,

    pending_dynamic_apply_replay: bool,
    /// A ready source settlement publishes X0 before the outer apply inputs
    /// can be restored for dispatch. Retain that result until the target's
    /// same-IP terminal consumes it.
    pending_dynamic_apply_ready_result: Option<ProcessWord>,
    /// Exact direct runtime operation parked behind a module activation.
    pending_module_activation_retry: Option<PendingModuleActivationRetry>,
    /// Floating-point register bank (`FR0..FRn`).
    ///
    /// BEAM evaluates float expressions in a register bank held separate from
    /// the X/Y register files; these hold raw `f64` doubles, never boxed
    /// `Term`s. Populated by `fconv`/`fmove`-into-FR, read/written by
    /// `fadd`/`fsub`/`fmul`/`fdiv`/`fnegate`, and drained back to an X/Y
    /// register by `fmove`-from-FR. They are transient -- live only within a
    /// single float-expression instruction sequence -- so they are never a GC
    /// root and are not snapshotted across yields.
    ///
    /// **Grow-on-demand** rather than a fixed-size array: the modern OTP
    /// compiler uses very few float registers per expression (the v0.5
    /// fixtures touch FR0/FR1), and a fresh `Vec` costs nothing for processes
    /// that never run float code. A write to `FRn` grows the bank to `n + 1`,
    /// matching the access pattern of the loader-validated bytecode. OTP's
    /// emulator uses a fixed bank sized at build time (`MAX_REG` float slots);
    /// DREAM's grow-on-demand `Vec` is observationally identical for valid
    /// bytecode and avoids a magic constant.
    ///
    /// OTP source: `erts/emulator/beam/erl_process.h` (`freg` array on the
    /// process struct); `float_instrs.tab` reads/writes via the `fr` operand.
    pub fr_regs: Vec<f64>,
    /// Auto-load failure hint (D1b).
    ///
    /// When the scheduler tries to satisfy an [`InterpError::ModuleNotLoaded`]
    /// signal by resolving `<module>.beam` on the code path and FAILS (the file
    /// does not exist -- OTP `{error, nofile}`), it records the module here and
    /// re-runs the slot. On the re-run the dispatch loop, seeing the same module
    /// still absent AND matching this hint, raises a real `error:undef` instead
    /// of signalling `ModuleNotLoaded` again -- breaking the load/retry loop and
    /// delivering the genuine undefined-function error through the process's
    /// `fail`/catch machinery.
    ///
    /// This mirrors OTP's `error_handler:undefined_function/3`, which itself
    /// raises `undef` after `code:ensure_loaded/1` fails (the trap handler is
    /// the one that decides undef, not the call site). Cleared by the dispatch
    /// loop once consumed, and by the scheduler on a successful load, so it
    /// never leaks into an unrelated later call.
    pub failed_autoload: Option<AtomIndex>,

    /// An off-thread release-registry check will retry its call instruction.
    ///
    /// The code service returns a tagged result containing the original first
    /// argument. On retry, the release-handler intercept restores that argument
    /// and either fails a cross-ERTS target loud or continues into OTP's
    /// `release_handler.beam`.
    pub pending_release_install_check: bool,

    /// One-shot: terminate the process with `x_regs[0]` at the next slot entry.
    ///
    /// Set when a trapping BIF is tail-called as the LAST expression of a
    /// top-level function (empty call stack). OTP compiles such a site to a
    /// bare `call_ext_only` whose saved CP is the process-exit continuation:
    /// when the BIF traps and later resumes, BEAM "returns" into that CP and
    /// the process terminates with the BIF's result. DREAM has no real frame to
    /// pop (the call stack is empty), so it parks with `InterpError::Trapped`
    /// and arms this flag; `resume_completed_traps` writes the future's result
    /// into `x_regs[0]` and re-enters `Dispatcher::run`, which observes the flag
    /// at slot entry, clears it, and returns `Ok(x_regs[0])` -- terminating the
    /// process with the trap result, exactly as the OTP CP-return would.
    ///
    /// One-shot (cleared on the slot that consumes it) so it never leaks into a
    /// later, unrelated resume. Checked at slot entry only -- the hot dispatch
    /// loop is untouched.
    pub terminate_on_resume: bool,

    yielding_bif: Option<ResidentYieldingBif>,

    /// Next nonwrapping wrapper generation for selected yielding admission.
    next_yielding_bif_generation: Option<core::num::NonZeroU64>,

    /// Allocation-complete root holder for one retried module operand.
    resident_operand: Option<ResidentOperandCohort>,

    /// Rootless exact mailbox candidate held from `loop_rec` through either
    /// `loop_rec_end` or `remove_message` settlement.
    resident_receive_candidate: Option<ResidentReceiveCandidateHolder>,

    /// Next nonwrapping identity for an operand materialization request.
    next_resident_operand_generation: Option<core::num::NonZeroU64>,

    /// Allocation-complete source and case holder for one retried SelectVal.
    resident_select_val: Option<ResidentSelectValCohort>,

    /// Next nonwrapping identity for a SelectVal materialization request.
    next_resident_select_val_generation: Option<core::num::NonZeroU64>,

    resident_get_map_elements: Option<ResidentGetMapElementsHolder>,

    next_get_map_elements_generation: Option<core::num::NonZeroU64>,

    resident_map_update: Option<ResidentMapUpdateHolder>,

    next_map_update_generation: Option<core::num::NonZeroU64>,

    resident_nif_init: Option<ResidentNifInitHolder>,

    resident_rustler_call: Option<ResidentRustlerCallHolder>,

    next_resident_nif_init_generation: Option<core::num::NonZeroU64>,

    resident_writable_construction: Option<ResidentWritableConstructionHolder>,

    next_writable_construction_generation: Option<core::num::NonZeroU64>,

    resident_put_record: Option<ResidentPutRecordCohort>,

    next_resident_put_record_generation: Option<core::num::NonZeroU64>,

    /// Allocation-complete root holder for one retried module-info call.
    resident_module_info: Option<ResidentModuleInfoCohort>,

    /// Imported selected `process_info` key or key list retained until one
    /// detached reply has been prepared.
    resident_introspect_source: Option<ProcessWord>,

    /// Next nonwrapping identity for a module-info materialization request.
    next_resident_module_info_generation: Option<core::num::NonZeroU64>,

    /// Selected trace-pattern source detach and compiler continuation.
    selected_trace_pattern_compile: Option<SelectedTracePatternCompileOwner>,

    /// Root-free displaced on-load sources, retired after the running lease.
    pending_on_load_trace_retirement:
        Option<dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement>,

    /// Persistent ETS clear storage withdrawn for postlease retirement.
    pending_ets_clear_retirement: Option<ResidentEtsClearRetirementOwner>,

    /// Root-free selected call matcher and its destination-build baton.
    selected_call_trace: Option<SelectedCallTraceEvaluationOwner>,

    /// Original-root match-spec test transaction, independent of call tracing
    /// at the same external-call instruction.
    /// Its complete cold owner is fallibly allocated only for an admitted call.
    selected_match_spec_test: Option<SelectedMatchSpecOwner>,

    next_selected_match_spec_generation: Option<core::num::NonZeroU64>,

    selected_send: Option<SelectedSendState>,

    /// Next nonwrapping selected trace compiler generation.
    next_selected_trace_pattern_generation: Option<core::num::NonZeroU64>,

    /// Next nonwrapping selected call-boundary generation.
    next_selected_call_trace_generation: Option<core::num::NonZeroU64>,

    next_selected_send_generation: Option<core::num::NonZeroU64>,

    /// The fields the dispatch loop tests before every instruction, and the
    /// one word that says whether any of them needs the full checks.
    gates: DispatchGates,
    stateless_vacant: Option<StatelessVacantStorage>,

    /// Exact direct process-BIF continuation paired with `Process::pending_trap`.
    ///
    /// The future is `Send`, but this holder deliberately is not: its marked
    /// execution dispatch borrow remains on the scheduler-owned interpreter.
    /// Suspended X/Y extents retain every argument root and the X0 destination.
    parked_direct_process_bif_trap: Option<ParkedResidentProcessBifTrap>,

    /// The completed process BIF whose `ProcessBifSettlementReady` stop is on
    /// its way to the scheduler. The stop is a bare token: carrying this
    /// package inline made every stop and every `?` frame 728 bytes wide.
    /// Exactly one completion exists at a time; the scheduler takes it before
    /// the process runs again.
    pending_process_bif_completion: Option<ResidentProcessBifCompletion>,

    /// Next nonwrapping identity for selected stateless-BIF dispatch.
    next_resident_stateless_bif_generation: Option<core::num::NonZeroU64>,

    /// Root-free reservation for one atomic resident-exception transaction.
    pending_resident_exception_materialization: Option<PendingResidentExceptionMaterialization>,

    /// Next nonwrapping identity for resident-exception materialization.
    next_resident_exception_generation: Option<core::num::NonZeroU64>,

    /// Root-free reservation for one atomic caught-exception unwind.
    pending_resident_exception_unwind: Option<PendingResidentExceptionUnwind>,

    /// Next nonwrapping identity for resident-exception unwind.
    next_resident_exception_unwind_generation: Option<core::num::NonZeroU64>,

    /// A successful resident unwind has populated X0 through X3 for a handler.
    caught_exception_pending: bool,

    /// Destination register for the retained yielding BIF's completed value.
    ///
    /// A `call_ext`-dispatched native call returns through `X[0]`, so that is
    /// the resting value. A `bif` / `gc_bif` opcode instead names an arbitrary
    /// destination -- `X(n)` *or* `Y(n)` -- in its operand, and the parked
    /// continuation outlives the opcode handler that read it, so the choice has
    /// to travel with the park. Scalar state, not a term: the scheduler's root
    /// inventory has nothing to visit here.
    pub yielding_bif_dst: Register,

    /// Failure label of the `bif` / `gc_bif` opcode that parked a yielding
    /// continuation, or [`Label::NO_FAIL`] for a `call_ext` park.
    ///
    /// A guard-context BIF opcode *branches* on an exception instead of raising
    /// it. The non-yielding arms resolve that label inline; a continuation that
    /// faults in a later slice has to reach the same label from the resume
    /// trampoline, so the label travels with the park alongside
    /// [`Self::yielding_bif_dst`]. Scalar state, not a term.
    pub yielding_bif_fail: Label,

    /// A direct tail process-BIF yielding continuation returns canonically
    /// only after its final successful slice publishes the result.
    direct_tail_return_after_yielding: bool,

    /// Purpose-neutral return continuation installed after a direct tail
    /// process BIF body completes.
    ///
    /// This scalar owns no argument, effect, body, or resident-term authority.
    /// The next immediate dispatcher prologue consumes it exactly once through
    /// `tail_return_step`, including trace sentinels and return accounting.
    direct_tail_return_pending: bool,

    /// One-shot: on the next slot entry perform the
    /// [`APPLY_FUN_RETURN_SENTINEL`] return path with `x_regs[0]` as the closure
    /// result (B-CT-TRAP).
    ///
    /// Set when a trapping BIF is tail-called as the LAST expression of a
    /// CLOSURE body whose return frame is the `APPLY_FUN_RETURN_SENTINEL` barrier
    /// -- a spawned fun / `apply(F, [])` / native-HO-BIF closure
    /// (`lists:filtermap`, `ets:foldl`, ...) whose body ends in a trapping
    /// `call_ext_only`. There is no real caller frame to resume into, only the
    /// sentinel. The trapping arm leaves the sentinel ON the call stack, parks
    /// with `InterpError::Trapped`, and arms this flag; `resume_completed_traps`
    /// writes the future's result into `x_regs[0]` and re-enters
    /// `Dispatcher::run`, which observes the flag at slot entry and runs
    /// `tail_return_step` (the sentinel arm). That routes the result to the
    /// correct terminal: a top-level closure (`pending_apply_fun` empty) HALTs
    /// the process with the result (the process exits `normal` with the BIF's
    /// value -- exactly as OTP runs a spawned `fun() -> io:format(...) end`); a
    /// native-HO-BIF closure (`pending_apply_fun` non-empty) resumes the HO
    /// continuation with the result, continuing the iteration.
    ///
    /// One-shot (cleared on the slot that consumes it). Checked at slot entry
    /// only -- the hot dispatch loop is untouched.
    pub resume_via_sentinel_return: bool,

    /// Parked hibernate lifecycle, cleared immediately before resumed code.
    /// Both forms retain their park through control-only service. The MFA
    /// form additionally supplies the hibernate/3 introspection override;
    /// the caller form retains its ordinary frame and stack observations.
    pub hibernate_park: Option<HibernateParkKind>,

    caught_stacktrace: ProcessWord,

    /// Atomic exception-unwind output consumed by the selected `catch_end`.
    caught_catch_value: Option<ProcessWord>,

    /// Class of the most-recently-caught exception, mirroring OTP's
    /// `c_p->freason` as preserved by `handle_error` and re-read by the
    /// `i_raise` (2-arg `raise`) instruction.
    ///
    /// The 2-arg `raise` instruction OTP emits at a `try ... after ... end`
    /// handler (`{bif,raise,...,[Trace,Value],_}`) does NOT carry the class as
    /// an operand: `i_raise` recovers it from the in-flight exception via
    /// `erts_sanitize_freason(c_p, raise_trace)`, which reads the freason
    /// embedded in the saved stack-trace bignum (`beam_common.c:1089`).  DREAM's
    /// materialised stacktrace term (`caught_stacktrace`, `X[2]`) is a plain
    /// `[{M,F,A,Loc}]` list and carries no embedded freason, so DREAM records
    /// the class here at unwind time and `op_raise` reads it back when `X[0]` is
    /// not a live class atom (i.e. an `after` block has clobbered it).
    ///
    /// Initialised to `error`, matching OTP's `erts_sanitize_freason` fallback
    /// (`s == NULL -> c_p->freason = EXC_ERROR`).
    pub caught_class: dreamvm_error::Class,

    /// Fast-path trace-flag cache, synced from `Process.flags.trace_flags` at slot entry.
    ///
    /// OTP keeps trace flags directly on the PCB so the no-trace check at every
    /// call site is a single field load with no table indirection.  DREAM mirrors
    /// this: at slot entry the scheduler copies `Process.flags.trace_flags` here;
    /// `maybe_emit_call_trace` checks this field first and skips the
    /// ResidentOps lookup entirely when it is zero (the
    /// overwhelmingly common case).
    ///
    /// The cache is valid for the duration of one scheduler slot.  Trace-flag
    /// mutation (via `erts_internal:trace/{3,4}`) writes to `Process.flags`; the
    /// next slot's sync picks up the change.
    ///
    /// OTP source: `erl_process.h` -- `F_TRACE_*` flags sit directly on the
    /// process control block (`Process.flags`).
    pub trace_flags: u32,

    /// Fast-path cache of `Process.flags.save_calls_depth` at execution entry.
    ///
    /// `Some(N)` when call recording is enabled and the process is not
    /// sensitive; `None` when disabled or suppressed by `sensitive`.
    /// The `CallExt` / `CallExtOnly` dispatch sites check this field first to
    /// decide whether to push onto the `last_calls` ring buffer.  A `None`
    /// here costs a single `Option::is_none()` check -- zero pointer dereferences
    /// into resident state.
    ///
    /// A self enable/disable preserves this route through implementation
    /// service turns until the original call or receive scheduling checkpoint.
    /// Remote mutation is synchronized at ordinary execution entry.
    pub save_calls_depth: Option<usize>,

    /// Most recent `live` operand observed from a BEAM op that emits one
    /// (`gc_bif1`, `gc_bif2`, `gc_bif3`, `allocate`, `test_heap`).
    ///
    /// BEAM compilers emit a `live` count -- the number of X-registers that
    /// hold live values at the call site -- on every instruction that may
    /// trigger a GC.  Registers above `live` are dead and must NOT be in the
    /// GC root set: tracing them over-conserves any reachable resource (binary,
    /// closure, refc-bin) they happen to hold, diverging from OTP semantics
    /// (e.g. `process_info(Pid, binary)` would see a stale dead-register
    /// binary in DREAM that OTP would have already collected).
    ///
    /// OTP source: `erts/emulator/beam/erl_gc.c` -- `garbage_collect_main`
    /// passes `objv = reg, nobj = LIVE_REGS` (the live operand from the call
    /// site); the root scan walks `objv[0..nobj]` only.
    ///
    /// The scheduler's slot-boundary GC trigger consumes (`.take()`) this hint
    /// so it is used at most once. `None` means the most recent op did not
    /// carry a `live` operand (or the process has not executed a `live`-bearing
    /// op since the last GC); in that case the root set falls back to all
    /// `X_REG_COUNT` slots -- conservative but safe.
    pub gc_live_hint: Option<u16>,

    /// Zero-sized policy marker. No runtime cost.
    _policy: std::marker::PhantomData<P>,
}

/// Map a BIF's module name to the `format_module` OTP `save_stacktrace` stamps
/// into the faulting BIF frame's `error_info` (`#{module => FormatModule}`).
///
/// Verbatim from `beam_common.c` (OTP 29.0.5). The
/// `format_module` is the EEP-54 module whose `format_error/2` callback
/// `erl_error:format_exception/3` invokes to print the `*** argument N: ...`
/// hint. A module NOT in this list hits OTP's `default:` arm -- the BIF frame is
/// still saved, but with no `error_info` -- so the caller synthesises no frame
/// for it (DREAM's native-Rust helper BIFs that have no user-visible OTP call
/// site must not grow a spurious frame).
#[doc(hidden)]
pub fn bif_format_module(module: &str) -> Option<&'static str> {
    match module {
        // Erts
        "atomics" | "counters" | "erlang" | "erts_internal" | "persistent_term" => {
            Some("erl_erts_errors")
        }
        // Kernel
        "code" | "os" => Some("erl_kernel_errors"),
        // STDLIB
        "binary" | "ets" | "lists" | "maps" | "math" | "re" | "unicode" => {
            Some("erl_stdlib_errors")
        }
        _ => None,
    }
}

/// OTP's `MAX_ARG`: the maximum number of arguments a function may take, and
/// the cap `hibernate/3` enforces on its `Args` list before raising
/// `system_limit` (`erts/emulator/beam/erl_vm.h` `MAX_ARG`,
/// `bif.c` `hibernate_3`).
const MAX_ARG: usize = 255;

/// Outcome of the `erlang:hibernate/3` argument-validation + MFA-resolution
/// step.
///
/// `hibernate/3` discards the call stack and re-enters at `Module:Function`
/// on the next message. The dispatch loop resolves the entry point eagerly
/// (it needs the resume IP at park time), so MFA validation that OTP defers to
/// the post-wake `apply/3` is performed here. The error variants mirror the
/// exact reason atoms OTP raises so caught exceptions match C BEAM.
enum HibernateSetup {
    /// Validated: discard the stack and park, resuming via the MFA.
    Ready {
        /// Resolved `Module:Function/arity` entry offset.
        entry_ip: usize,
        /// Resume module (becomes `dispatch_module`).
        module: Arc<ActivatedExecutionModule>,
        /// Expanded `Args` (laid into `x_regs[0..arity]`; also GC roots).
        args: Vec<ProcessWord>,
    },
    /// `Module`/`Function` not an atom, or `Args` not a proper list -> `badarg`
    /// (OTP `bif.c` `hibernate_3`: `is_not_atom` / `is_not_nil` checks).
    Badarg,
    /// `Args` longer than [`MAX_ARG`] -> `system_limit` (OTP `hibernate_3`).
    SystemLimit,

    /// The selected process retains the missing MFA in X0, X1, and X2 until
    /// the atomic resident exception transaction consumes that exact prefix.
    Undef,
    /// One admitted resident word failed its exact owner projection.
    MalformedSource,
}

/// Root-free retained publication prepared by the exact init receiver.
#[doc(hidden)]
pub struct SelectedInitStopPublication {
    /// Original validated final halt action.
    pub action: dreamvm_bif_erlang::HaltAction,
    /// Exact kernel heart identity and fixed shutdown recipe recorded by the real boot driver.
    pub heart: Option<(dreamvm_term::Pid, dreamvm_etf::SelectedEtfTermBuildRecipe)>,
}

/// Root-free answer for an interpreter compatibility route which needs one
/// ordinary resident result build.
///
/// The lexical producer resolves filesystem and code-server state into these
/// host-owned values. The existing stateless-BIF transaction then reserves,
/// builds, and publishes the selected term. This DTO retains only host-owned
/// source values and never admits a process word.
enum ResidentCompatibilityBuildAnswer {
    InitStop(Option<SelectedInitStopPublication>),
    Atom(erly_symbols::Atom),
    SystemLogger(dreamvm_bif_erlang::vm_registries::SystemLoggerDestination),
    Charlist(String),
    ScriptId(Option<Arc<(String, String)>>),
    StringList(Arc<[String]>),
    InitPlainArguments(Arc<[String]>),
    InitGetArguments(Vec<(erly_symbols::Atom, Vec<String>)>),
    FetchLoaded(Arc<selected_init_loaded::FetchLoaded>),
    Tuple2Atoms(erly_symbols::Atom, erly_symbols::Atom),
    TupleAtomNil(erly_symbols::Atom),
    OkStringList(Arc<[String]>),
    LoaderStringList(Option<Arc<[String]>>),
    FileBytes(Option<Arc<Vec<u8>>>),
    VirtualFileInfo {
        info: Option<dreamvm_bif_file::VirtualFileInfo>,
        bare_error: bool,
        invalid_time: bool,
    },
    PrimaryArchive {
        paths: Arc<[String]>,
        code_path: Arc<RwLock<dreamvm_code_server::CodePath>>,
        replacement: Option<dreamvm_code_server::CodePath>,
    },
    Directory {
        names: Option<Arc<[String]>>,
        missing_reason: erly_symbols::Atom,
    },
    LoadNifError {
        reason: erly_symbols::Atom,
        detail: ResidentLoadNifErrorDetail,
    },
}

#[derive(Clone)]
enum ResidentLoadNifErrorDetail {
    Atom(erly_symbols::Atom),
    Text(String),
}

/// Root-free routing metadata for one selected runtime debugger event.
#[derive(Clone)]
struct RuntimeDebuggerNotifyAnswer {
    debugger: Pid,
    caller: Pid,
    session: u32,
}

#[derive(Clone)]
struct ResidentMakeFun3Answer {
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    creator: Pid,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    new_uniq: Option<[u8; 16]>,
    environment_len: usize,
}

#[derive(Clone, Copy)]
enum ResidentDataConstructionAnswer {
    Cons,
    Tuple { arity: usize },
    Float { value: f64 },
}

macro_rules! binary_match_destinations {
    ($($destination:expr),+ $(,)?) => {{
        Vec::from([$($destination),+])
    }};
}
pub(crate) use binary_match_destinations;

#[derive(Clone)]
enum ErlDebuggerBreakpointVerdict {
    Accepted {
        module: erly_symbols::Atom,
        line: u32,
        install: bool,
    },
    ModuleMissing(erly_symbols::Atom),
    ModuleUnsupported(erly_symbols::Atom),
    LineRejected {
        unsupported: bool,
        line: i64,
    },
    MatchCount {
        module: erly_symbols::Atom,
        install: bool,
        count: u64,
    },
    Enumeration(ErlDebuggerBreakpointEnumeration),
}

#[derive(Clone)]
enum ErlDebuggerBreakpointEnumeration {
    ModuleMissing,
    FunctionModuleMissing(erly_symbols::Atom),
    FunctionMissing {
        function: erly_symbols::Atom,
        arity: u32,
    },
    Module(Vec<ErlDebuggerBreakpointFunctionSnapshot>),
    Function(Vec<ErlDebuggerBreakpointLineSnapshot>),
}

#[derive(Clone)]
struct ErlDebuggerBreakpointFunctionSnapshot {
    function: erly_symbols::Atom,
    arity: u32,
    lines: Vec<ErlDebuggerBreakpointLineSnapshot>,
}

#[derive(Clone, Copy)]
struct ErlDebuggerBreakpointLineSnapshot {
    line: u32,
    armed: bool,
}

fn resolve_init_get_argument_answer(
    flag_name: &str,
    root: Option<&str>,
    init_args: Option<&InitArgs>,
) -> InitGetArgumentAnswer {
    let one_value = |value: &str| InitGetArgumentAnswer::Occurrences(vec![vec![value.to_owned()]]);

    match flag_name {
        "root" => {
            if let Some(root) = init_args.and_then(InitArgs::installation_root) {
                return one_value(root);
            }
            if let Some(root) = init_args
                .and_then(|args| args.get("root"))
                .and_then(|occurrences| occurrences.last())
                .and_then(|occurrence| occurrence.first())
                .filter(|s| !s.is_empty())
            {
                return one_value(root);
            }
            if let Ok(root) = std::env::var("DREAM_ROOT")
                && !root.is_empty()
            {
                return one_value(&root);
            }
            if let Ok(root) = std::env::var("DREAM_OTP_ROOT")
                && !root.is_empty()
            {
                return one_value(&root);
            }
            return root.map_or(InitGetArgumentAnswer::Error, one_value);
        }
        "mode" => {
            return init_args
                .and_then(|args| args.get("mode"))
                .and_then(|occurrences| occurrences.first())
                .and_then(|occurrence| occurrence.first())
                .map_or(InitGetArgumentAnswer::Error, |value| one_value(value));
        }
        "nouser" => {
            return InitGetArgumentAnswer::Occurrences(vec![Vec::new()]);
        }
        "user" => {
            if let Some(occurrences) = init_args.and_then(|args| args.get("user")) {
                return InitGetArgumentAnswer::Occurrences(occurrences.to_vec());
            }
            if init_args.is_some_and(|args| args.interactive_shell) {
                return InitGetArgumentAnswer::Error;
            }
            return one_value("dreamvm_user_io");
        }
        _ => {}
    }

    init_args
        .and_then(|args| args.get(flag_name))
        .map_or(InitGetArgumentAnswer::Error, |occurrences| {
            InitGetArgumentAnswer::Occurrences(occurrences.to_vec())
        })
}

impl InitGetArgumentAnswer {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let answer = match self {
                Self::Error => builder.atom(erly_symbols::Atom::known("error"))?,
                Self::Occurrences(occurrences) => {
                    let mut outer = builder.nil()?;
                    for occurrence in occurrences.iter().rev() {
                        let mut values = builder.nil()?;
                        for value in occurrence.iter().rev() {
                            let mut charlist = builder.nil()?;
                            for character in value.chars().rev() {
                                let character = builder.small(i64::from(u32::from(character)))?;
                                charlist = builder.cons(character, charlist)?;
                            }
                            values = builder.cons(charlist, values)?;
                        }
                        outer = builder.cons(values, outer)?;
                    }
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    builder.tuple(&[ok, outer])?
                }
            };
            builder.select_result(answer)
        })
        .map_err(|_| RegionSetTermBuildRejection::Allocation)
    }
}

impl SystemInfoSequentialTracerAnswer {
    fn prepare_plan(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let tag = builder.atom(erly_symbols::Atom::known("sequential_tracer"))?;
            let tracer = match self {
                Self::False => builder.atom(erly_symbols::Atom::known("false"))?,
                Self::Tracer(pid) => builder.pid(pid)?,
            };
            let answer = builder.tuple(&[tag, tracer])?;
            builder.select_result(answer)
        })
    }
}

impl NetKernelResultAnswer {
    fn build<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Error(reason) => {
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let reason = builder.atom(reason.clone())?;
                builder.tuple(&[error, reason])
            }
        }
    }

    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let answer = self.build(builder)?;
            builder.select_result(answer)
        })
    }
}

fn build_compatibility_charlist<'build>(
    builder: &mut TermBuilder<'build>,
    value: &str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for character in value.chars().rev() {
        let character = builder.small(i64::from(u32::from(character)))?;
        list = builder.cons(character, list)?;
    }
    Ok(list)
}

impl ResidentCompatibilityBuildAnswer {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        if let Self::FetchLoaded(fetch) = self {
            return fetch.prepare_plan().map_err(|failure| match failure {
                selected_init_loaded::Failure::Retry => RegionSetTermBuildRejection::Allocation,
                selected_init_loaded::Failure::SystemLimit => RegionSetTermBuildRejection::Capacity,
                selected_init_loaded::Failure::Invariant => {
                    RegionSetTermBuildRejection::InvalidBuiltTerm
                }
            });
        }
        PreparedTermBuildPlan::build(0, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let answer = match self {
                Self::InitStop(_) => builder.atom(erly_symbols::Atom::known("ok"))?,
                Self::Atom(atom) => builder.atom(atom.clone())?,
                Self::SystemLogger(destination) => match destination {
                    dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Registered => {
                        builder.atom(erly_symbols::Atom::known("logger"))?
                    }
                    dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Disabled => {
                        builder.atom(erly_symbols::Atom::known("undefined"))?
                    }
                    dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Pid(pid) => {
                        builder.pid(pid.clone())?
                    }
                },
                Self::ScriptId(identity) => match identity {
                    None => builder.nil()?,
                    Some(identity) => {
                        let name = build_compatibility_charlist(builder, &identity.0)?;
                        let version = build_compatibility_charlist(builder, &identity.1)?;
                        builder.tuple(&[name, version])?
                    }
                },
                Self::Charlist(value) => build_compatibility_charlist(builder, value)?,
                Self::InitPlainArguments(values) => {
                    let mut list = builder.nil()?;
                    for value in values.iter().rev() {
                        let bytes = builder
                            .binary(OwnedBinaryBytes::from_vec(value.as_bytes().to_vec()))?;
                        list = builder.cons(bytes, list)?;
                    }
                    list
                }
                Self::StringList(values) => {
                    let mut list = builder.nil()?;
                    for value in values.iter().rev() {
                        let value = build_compatibility_charlist(builder, value)?;
                        list = builder.cons(value, list)?;
                    }
                    list
                }
                Self::FetchLoaded(_) => unreachable!("fetch-loaded plan uses its retained claim"),
                Self::InitGetArguments(entries) => {
                    let mut list = builder.nil()?;
                    for (flag, arguments) in entries.iter().rev() {
                        let mut values = builder.nil()?;
                        for argument in arguments.iter().rev() {
                            let argument = build_compatibility_charlist(builder, argument)?;
                            values = builder.cons(argument, values)?;
                        }
                        let flag = builder.atom(flag.clone())?;
                        let entry = builder.tuple(&[flag, values])?;
                        list = builder.cons(entry, list)?;
                    }
                    list
                }
                Self::Tuple2Atoms(first, second) => {
                    let first = builder.atom(first.clone())?;
                    let second = builder.atom(second.clone())?;
                    builder.tuple(&[first, second])?
                }
                Self::TupleAtomNil(first) => {
                    let first = builder.atom(first.clone())?;
                    let second = builder.nil()?;
                    builder.tuple(&[first, second])?
                }
                Self::OkStringList(values) => {
                    let mut list = builder.nil()?;
                    for value in values.iter().rev() {
                        let value = build_compatibility_charlist(builder, value)?;
                        list = builder.cons(value, list)?;
                    }
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    builder.tuple(&[ok, list])?
                }
                Self::LoaderStringList(values) => {
                    if let Some(values) = values {
                        let mut list = builder.nil()?;
                        for value in values.iter().rev() {
                            let value = build_compatibility_charlist(builder, value)?;
                            list = builder.cons(value, list)?;
                        }
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        builder.tuple(&[ok, list])?
                    } else {
                        builder.atom(erly_symbols::Atom::known("error"))?
                    }
                }
                Self::FileBytes(bytes) => {
                    if let Some(bytes) = bytes {
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        let bytes = builder.binary(OwnedBinaryBytes::from_vec(bytes.to_vec()))?;
                        builder.tuple(&[ok, bytes])?
                    } else {
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let enoent = builder.atom(erly_symbols::Atom::known("enoent"))?;
                        builder.tuple(&[error, enoent])?
                    }
                }
                Self::VirtualFileInfo {
                    info,
                    bare_error,
                    invalid_time,
                } => {
                    if let Some(info) = info {
                        if *invalid_time {
                            let error = builder.atom(erly_symbols::Atom::known("error"))?;
                            let badarg = builder.atom(erly_symbols::Atom::known("badarg"))?;
                            let answer = builder.tuple(&[error, badarg])?;
                            return builder.select_result(answer);
                        }
                        let file_info = builder.atom(erly_symbols::Atom::known("file_info"))?;
                        let size = builder.unsigned_integer(info.size)?;
                        let file_type =
                            builder.atom(erly_symbols::Atom::known(match info.file_type {
                                dreamvm_bif_file::VirtualFileType::Regular => "regular",
                                dreamvm_bif_file::VirtualFileType::Directory => "directory",
                            }))?;
                        let read = builder.atom(erly_symbols::Atom::known("read"))?;
                        let undefined = builder.atom(erly_symbols::Atom::known("undefined"))?;
                        let mode = builder.unsigned_integer(u64::from(info.mode))?;
                        let one = builder.small(1)?;
                        let zero = builder.small(0)?;
                        let record = builder.tuple(&[
                            file_info, size, file_type, read, undefined, undefined, undefined,
                            mode, one, zero, zero, zero, zero, zero,
                        ])?;
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        builder.tuple(&[ok, record])?
                    } else if *bare_error {
                        builder.atom(erly_symbols::Atom::known("error"))?
                    } else {
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let enoent = builder.atom(erly_symbols::Atom::known("enoent"))?;
                        builder.tuple(&[error, enoent])?
                    }
                }
                Self::PrimaryArchive { paths, .. } => {
                    let mut list = builder.nil()?;
                    for path in paths.iter().rev() {
                        let path = build_compatibility_charlist(builder, path)?;
                        list = builder.cons(path, list)?;
                    }
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    builder.tuple(&[ok, list])?
                }
                Self::Directory {
                    names,
                    missing_reason,
                } => {
                    if let Some(names) = names {
                        let mut list = builder.nil()?;
                        for name in names.iter().rev() {
                            let name = build_compatibility_charlist(builder, name)?;
                            list = builder.cons(name, list)?;
                        }
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        builder.tuple(&[ok, list])?
                    } else {
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let reason = builder.atom(missing_reason.clone())?;
                        builder.tuple(&[error, reason])?
                    }
                }
                Self::LoadNifError { reason, detail } => {
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let reason = builder.atom(reason.clone())?;
                    let detail = match detail {
                        ResidentLoadNifErrorDetail::Atom(atom) => builder.atom(atom.clone())?,
                        ResidentLoadNifErrorDetail::Text(text) => {
                            build_compatibility_charlist(builder, text)?
                        }
                    };
                    let reason = builder.tuple(&[reason, detail])?;
                    builder.tuple(&[error, reason])?
                }
            };
            builder.select_result(answer)
        })
    }

    fn commit_effect(&mut self) {
        if let Self::FetchLoaded(fetch) = self {
            fetch.commit();
            return;
        }
        let Self::PrimaryArchive {
            code_path,
            replacement,
            ..
        } = self
        else {
            return;
        };
        let replacement = replacement
            .take()
            .expect("one primary archive result commits its prepared replacement once");
        *code_path
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = replacement;
    }
}

impl RuntimeDebuggerNotifyAnswer {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        let caller = &self.caller;
        let session = self.session;
        PreparedTermBuildPlan::build(3, move |builder, roots| {
            let mfa = roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let line = roots
                .get(1)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let resume_action = roots
                .get(2)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mfa = builder.existing(mfa)?;
            let line = builder.existing(line)?;
            let resume_action = builder.existing(resume_action)?;
            let breakpoint = builder.atom(erly_symbols::Atom::known("breakpoint"))?;
            let caller = builder.pid(caller.clone())?;
            let payload = builder.tuple(&[breakpoint, caller, mfa, line, resume_action])?;
            let debugger_event = builder.atom(erly_symbols::Atom::known("debugger_event"))?;
            let session = builder.small(i64::from(session))?;
            let envelope = builder.tuple(&[debugger_event, session, payload])?;
            builder.select_result(envelope)
        })
    }
}

impl ResidentMakeFun3Answer {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        let answer = self;
        PreparedTermBuildPlan::build(answer.environment_len, move |builder, roots| {
            if roots.len() != answer.environment_len {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let mut environment = Vec::new();
            environment
                .try_reserve_exact(answer.environment_len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if environment.capacity() != answer.environment_len {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            for ordinal in 0..answer.environment_len {
                let root = roots
                    .get(ordinal)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                environment.push(builder.existing(root)?);
            }
            let result = builder.loaded_local_fun(
                answer.module.clone(),
                answer.function.clone(),
                answer.creator.clone(),
                answer.arity,
                answer.fun_label,
                answer.index,
                answer.old_index,
                answer.old_uniq,
                answer.new_uniq,
                &environment,
            )?;
            builder.select_result(result)
        })
    }
}

impl ResidentDataConstructionAnswer {
    fn root_count(self) -> usize {
        match self {
            Self::Cons => 2,
            Self::Tuple { arity } => arity,
            Self::Float { .. } => 0,
        }
    }

    fn prepare_plan(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        let root_count = self.root_count();
        PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            if roots.len() != root_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = match self {
                Self::Cons => {
                    let head = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let tail = builder.existing(
                        roots
                            .get(1)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.cons(head, tail)?
                }
                Self::Tuple { arity } => {
                    let mut elements = Vec::new();
                    elements
                        .try_reserve_exact(arity)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if elements.capacity() != arity {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    for ordinal in 0..arity {
                        elements.push(
                            builder.existing(
                                roots
                                    .get(ordinal)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?,
                        );
                    }
                    builder.tuple(&elements)?
                }
                Self::Float { value } => builder.float(value)?,
            };
            builder.select_result(result)
        })
    }
}

fn debugger_breakpoint_map_budget(
    pair_count: usize,
) -> Result<CanonicalMapBuildBudget, RegionSetTermBuildRejection> {
    const MAXIMUM_SEMANTIC_WORK: usize = 64 * 1024 * 1024;
    let maximum_comparisons = pair_count
        .checked_mul(pair_count)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    Ok(CanonicalMapBuildBudget::new(
        pair_count,
        maximum_comparisons,
        MAXIMUM_SEMANTIC_WORK,
        MAXIMUM_SEMANTIC_WORK,
    ))
}

fn build_debugger_breakpoint_lines<'build>(
    builder: &mut TermBuilder<'build>,
    lines: &[ErlDebuggerBreakpointLineSnapshot],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut pairs = Vec::new();
    pairs
        .try_reserve_exact(lines.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for snapshot in lines {
        let line = builder.small(i64::from(snapshot.line))?;
        let armed = builder.atom(erly_symbols::Atom::known(if snapshot.armed {
            "true"
        } else {
            "false"
        }))?;
        pairs.push((line, armed));
    }
    builder.canonical_map(&pairs, debugger_breakpoint_map_budget(lines.len())?)
}

impl ErlDebuggerBreakpointVerdict {
    fn is_erl_debugger_verdict(&self) -> bool {
        matches!(
            self,
            Self::Accepted { .. }
                | Self::ModuleMissing(_)
                | Self::ModuleUnsupported(_)
                | Self::LineRejected { .. }
                | Self::Enumeration(_)
        )
    }

    fn is_match_count(&self) -> bool {
        matches!(self, Self::MatchCount { .. })
    }

    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        if matches!(self, Self::Accepted { .. }) {
            return PreparedTermBuildPlan::build(0, |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let result = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(result)
            });
        }
        if let Self::MatchCount { count, .. } = self {
            let count =
                i64::try_from(*count).map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            return PreparedTermBuildPlan::build(0, move |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let count = builder.small(count)?;
                builder.select_result(count)
            });
        }
        let verdict = match self {
            Self::Enumeration(enumeration) => {
                return PreparedTermBuildPlan::build(0, move |builder, roots| {
                    if !roots.is_empty() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let badkey = builder.atom(erly_symbols::Atom::known("badkey"))?;
                    let result = match enumeration {
                        ErlDebuggerBreakpointEnumeration::ModuleMissing => {
                            builder.tuple(&[error, badkey])?
                        }
                        ErlDebuggerBreakpointEnumeration::FunctionModuleMissing(module) => {
                            let module = builder.atom(module.clone())?;
                            let reason = builder.tuple(&[badkey, module])?;
                            builder.tuple(&[error, reason])?
                        }
                        ErlDebuggerBreakpointEnumeration::FunctionMissing { function, arity } => {
                            let function = builder.atom(function.clone())?;
                            let arity = builder.small(i64::from(*arity))?;
                            let function = builder.tuple(&[function, arity])?;
                            let reason = builder.tuple(&[badkey, function])?;
                            builder.tuple(&[error, reason])?
                        }
                        ErlDebuggerBreakpointEnumeration::Module(functions) => {
                            let mut pairs = Vec::new();
                            pairs
                                .try_reserve_exact(functions.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for snapshot in functions {
                                let function = builder.atom(snapshot.function.clone())?;
                                let arity = builder.small(i64::from(snapshot.arity))?;
                                let key = builder.tuple(&[function, arity])?;
                                let value =
                                    build_debugger_breakpoint_lines(builder, &snapshot.lines)?;
                                pairs.push((key, value));
                            }
                            let map = builder.canonical_map(
                                &pairs,
                                debugger_breakpoint_map_budget(functions.len())?,
                            )?;
                            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                            builder.tuple(&[ok, map])?
                        }
                        ErlDebuggerBreakpointEnumeration::Function(lines) => {
                            let map = build_debugger_breakpoint_lines(builder, lines)?;
                            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                            builder.tuple(&[ok, map])?
                        }
                    };
                    builder.select_result(result)
                });
            }
            verdict => verdict,
        };
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let reason = match verdict {
                Self::ModuleMissing(module) => {
                    let badkey = builder.atom(
                        erly_symbols::Atom::from_utf8(b"badkey")
                            .expect("the debugger rejection is a valid atom"),
                    )?;
                    let module = builder.atom(module.clone())?;
                    builder.tuple(&[badkey, module])?
                }
                Self::ModuleUnsupported(module) => {
                    let unsupported = builder.atom(
                        erly_symbols::Atom::from_utf8(b"unsupported")
                            .expect("the debugger rejection is a valid atom"),
                    )?;
                    let module = builder.atom(module.clone())?;
                    builder.tuple(&[unsupported, module])?
                }
                Self::LineRejected { unsupported, line } => {
                    let reason = if *unsupported {
                        "unsupported"
                    } else {
                        "badkey"
                    };
                    let reason = builder.atom(
                        erly_symbols::Atom::from_utf8(reason.as_bytes())
                            .expect("the debugger rejection is a valid atom"),
                    )?;
                    let line = builder.small(*line)?;
                    builder.tuple(&[reason, line])?
                }
                Self::Accepted { .. } => {
                    unreachable!("the accepted breakpoint returns its ok plan above")
                }
                Self::MatchCount { .. } => {
                    unreachable!("the debugger match count returns its scalar plan above")
                }
                Self::Enumeration(_) => {
                    unreachable!("the debugger enumeration returns its map plan above")
                }
            };
            let result = builder.tuple(&[error, reason])?;
            builder.select_result(result)
        })
    }

    fn commit(&self) {
        let Self::MatchCount {
            module,
            install,
            count,
        } = self
        else {
            return;
        };
        if *count == 0 {
            return;
        }
        if *install {
            dreamvm_bif_erlang::breakpoint::set_interpreted(module.clone());
        } else {
            dreamvm_bif_erlang::breakpoint::clear_interpreted(module);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedTracePatternSourceKind {
    Enable,
    Disable,
    Pause,
    Restart,
    Compile,
}

struct SelectedTracePatternCallSubject {
    key: dreamvm_trace::registry::MfaKey,
    module: Option<Atom>,
    function: Option<Atom>,
    arity: Option<u32>,
}

enum SelectedTracePatternSubject {
    // The original subject remains in X until source validation completes.
    UnvalidatedCall,
    OnLoad,
    Call(SelectedTracePatternCallSubject),
    Message(dreamvm_trace::registry::SelectedMessageTraceClass),
}

impl SelectedTracePatternSubject {
    fn target(&self) -> dreamvm_bif_traits::TraceMatchSpecTarget {
        match self {
            Self::UnvalidatedCall | Self::Call(_) | Self::OnLoad => {
                dreamvm_bif_traits::TraceMatchSpecTarget::Call
            }
            Self::Message(dreamvm_trace::registry::SelectedMessageTraceClass::Send) => {
                dreamvm_bif_traits::TraceMatchSpecTarget::Send
            }
            Self::Message(dreamvm_trace::registry::SelectedMessageTraceClass::Receive) => {
                dreamvm_bif_traits::TraceMatchSpecTarget::Receive
            }
        }
    }
}

fn with_selected_resident_term<R>(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
    read: impl for<'term> FnOnce(RegionSetTermRef<'term>) -> Result<R, ()>,
) -> Result<R, ()> {
    let mut read = Some(read);
    let mut result = None;
    context
        .with_term_ref(word, &mut |term| {
            let read = read
                .take()
                .expect("one selected resident read invokes its callback once");
            result = Some(read(term));
        })
        .map_err(|_| ())?;
    result.expect("an admitted selected resident read invokes its callback")
}

// Code-loading BIF arms live in dispatch::runtime_code_loading.

/// The default process type, using the BEAM-compatible [`LatencyPolicy`].
///
/// The conventional process type for application and test code.
pub type Process = ProcessImpl<LatencyPolicy>;

/// X-register file logical size. 1024 slots matches BEAM's register count --
/// the maximum index any loader-validated opcode may name. This is the *bound*
/// of the register-file contract, not the *allocation*: see [`X_REG_INITIAL`].
pub const X_REG_COUNT: usize = 1024;

/// Initial X-register allocation for a freshly-spawned process.
///
/// Allocating all [`X_REG_COUNT`] slots up front cost ~8 KiB per process
/// (1024 * 8-byte `Term`), the dominant per-process RSS residual. Real Erlang
/// code touches only a handful of X registers: BEAM function arities are
/// almost always single-digit, and the compiler spills cross-call live values
/// to the Y stack, so the working X set is tiny. We allocate a small initial
/// bank and grow on demand (capped at [`X_REG_COUNT`]) -- see
/// [`ProcessImpl::ensure_x`]. 16 covers the common arity range plus scratch
/// registers without a single grow on the overwhelming majority of calls; the
/// grow branch is cold. The register-file *contract* is unchanged: a read of
/// any index in `0..X_REG_COUNT` that was never written yields nil, and a
/// write to any such index succeeds (growing the bank if needed).
pub const X_REG_INITIAL: usize = 16;

/// A live-X-register hint derived from the opcode a yielded process will resume.
///
/// - At a `call`-family op the args occupy `X[0..arity)`; anything the caller
///   still needs across the call was spilled to a Y-slot by the preceding
///   `allocate`. So `arity` is the exact live X count (OTP's `p->arity`).
/// - `call_fun` carries the fun term in `X[arity]`, so the bound is `arity+1`.
///   `call_fun2` names the fun register explicitly, so the bound covers both the
///   args and that register.
/// - `apply`/`apply_last` carry M in `X[arity]` and F in `X[arity+1]`, so the
///   bound is `arity+2`.
/// - `allocate`/`test_heap`/`gc_bif{1,2,3}` carry an explicit `live` operand --
///   the compiler's at-this-program-point live annotation, which is exactly the
///   number OTP's `garbage_collect` is handed when GC fires AT that op.
///
/// Returns `None` when the opcode has no compiler-supplied bound. This helper
/// describes bytecode operands; the production moving collector roots the full
/// allocated X bank at slot boundaries because a resume-op bound can omit live
/// values at suspension points.
#[inline]
pub fn resume_live_x_extent(op: &Instruction) -> Option<usize> {
    let x_index_plus_one = |r: &Register| match r {
        Register::X(i) => *i as usize + 1,
        Register::Y(_) => 0,
    };
    let bound = match op {
        Instruction::Call { arity, .. }
        | Instruction::CallOnly { arity, .. }
        | Instruction::CallExt { arity, .. }
        | Instruction::CallExtOnly { arity, .. } => *arity as usize,
        // The fun term lives in X[arity]; the args occupy X[0..arity).
        Instruction::CallFun { arity } | Instruction::CallFunLast { arity, .. } => {
            *arity as usize + 1
        }
        // The args occupy X[0..arity); the fun is in `fun_reg` (named explicitly,
        // read by `op_call_fun2` via `eval_register`), which can sit anywhere, so
        // the bound covers both. (A `Y` fun_reg contributes 0 -- the Y stack is
        // rooted separately.)
        Instruction::CallFun2 { arity, fun_reg }
        | Instruction::CallFun2Last { arity, fun_reg, .. } => {
            (*arity as usize).max(x_index_plus_one(fun_reg))
        }
        // M in X[arity], F in X[arity+1], args in X[0..arity).
        Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => *arity as usize + 2,
        // Explicit `live` operand: the compiler's live-X annotation at this op.
        Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
            *live as usize
        }
        Instruction::DebugLine { live, .. } => *live as usize,
        Instruction::TestHeap { live, .. }
        | Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. } => *live as usize,
        _ => return None,
    };
    Some(bound.min(X_REG_COUNT))
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Refresh this process's trace fast path after a same-slot PCB update.
    ///
    /// The scheduler calls this only when the trace target is the running
    /// process. Other processes receive their flag cache at slot entry.
    pub fn refresh_selected_current_trace_flags(&mut self, flags: u32) {
        let changed_calls = (self.trace_flags ^ flags) & dreamvm_trace::flags::TRACE_CALLS != 0;
        self.trace_flags = flags;
        // Publish the target's canonical flag refresh before invalidating native
        // regions. Other tracees receive this refresh before their next slot.
        if changed_calls && let Some(epoch) = self.code_load_epoch.as_ref() {
            epoch.bump();
        }
    }

    fn resident_bif_argument_count(&self, holder: &ResidentStatelessBifCohort) -> usize {
        holder.arguments.len()
    }

    fn resident_bif_argument_word(
        &self,
        holder: &ResidentStatelessBifCohort,
        index: usize,
    ) -> Option<ProcessWord> {
        holder.arguments.get(index).copied()
    }

    /// Mint the interpreter-owned zero-root segment authorities.
    ///
    /// The public-call segment has no storage apart from roots already present
    /// in X registers. The current native continuation stores only explicitly
    /// typed scalars, `Arc` code metadata, and `Vec<usize>` reconstruction
    /// words. The linked exhaustive proof fails to compile if a field is added
    /// or if an approved field changes type, including a change to `Vec<Term>`.
    /// The exhaustive `ProcessImpl` pattern is the outer owner tripwire: a new
    /// interpreter field cannot sit beside the known registers and silently
    /// bypass the scheduler inventory.
    #[doc(hidden)]
    pub fn gc_root_authorities(&self) -> InterpreterRootAuthorities {
        let Self {
            x_regs: _x_regs,
            y_stack: _y_stack,

            nil_word: _nil_word,
            native_local_call: _native_local_call,
            y_top: _y_top,
            stack_words: _stack_words,
            call_stack: _call_stack,
            fcalls: _fcalls,
            virtual_reduction_adjustment: _virtual_reduction_adjustment,
            ip: _ip,
            pid: _pid,
            exception: _exception,
            catch_stack: _catch_stack,
            module_catch_stack: _module_catch_stack,
            module: _module,
            bif_table: _bif_table,
            module_table: _module_table,
            code_load_epoch: _code_load_epoch,
            pdict: _pdict,

            resident_persistent_term: _resident_persistent_term,

            next_resident_persistent_term_generation: _next_resident_persistent_term_generation,

            resident_lexical_semantic: _resident_lexical_semantic,

            pending_dynamic_apply_outer: _pending_dynamic_apply_outer,

            pending_dynamic_apply_replay: _pending_dynamic_apply_replay,

            pending_dynamic_apply_ready_result: _pending_dynamic_apply_ready_result,

            resident_ets: _resident_ets,

            ets_super_user: _ets_super_user,

            parked_resident_ets_folds: _parked_resident_ets_folds,

            next_resident_ets_generation: _next_resident_ets_generation,
            dispatch_module: _dispatch_module,
            pending_load_binary_purge: _pending_load_binary_purge,
            callable_purge_token: _callable_purge_token,
            on_load_coordinator: _on_load_coordinator,
            pending_callable_admission: _pending_callable_admission,
            pending_callable_admission_root: _pending_callable_admission_root,
            pending_module_activation_retry: _pending_module_activation_retry,
            fr_regs: _fr_regs,
            failed_autoload: _failed_autoload,
            pending_release_install_check: _pending_release_install_check,
            terminate_on_resume: _terminate_on_resume,

            yielding_bif: _yielding_bif,

            next_yielding_bif_generation: _next_yielding_bif_generation,

            resident_operand: _resident_operand,

            resident_receive_candidate: _resident_receive_candidate,

            next_resident_operand_generation: _next_resident_operand_generation,

            resident_select_val: _resident_select_val,

            next_resident_select_val_generation: _next_resident_select_val_generation,

            resident_get_map_elements: _resident_get_map_elements,

            next_get_map_elements_generation: _next_get_map_elements_generation,

            resident_map_update: _resident_map_update,

            next_map_update_generation: _next_map_update_generation,

            resident_nif_init: _resident_nif_init,

            resident_rustler_call: _resident_rustler_call,

            next_resident_nif_init_generation: _next_resident_nif_init_generation,

            resident_writable_construction: _resident_writable_construction,

            next_writable_construction_generation: _next_writable_construction_generation,

            resident_put_record: _resident_put_record,

            next_resident_put_record_generation: _next_resident_put_record_generation,

            resident_module_info: _resident_module_info,

            resident_introspect_source: _resident_introspect_source,

            next_resident_module_info_generation: _next_resident_module_info_generation,

            selected_trace_pattern_compile: _selected_trace_pattern_compile,
            pending_on_load_trace_retirement: _pending_on_load_trace_retirement,
            pending_ets_clear_retirement: _pending_ets_clear_retirement,

            selected_call_trace: _selected_call_trace,

            selected_match_spec_test: _selected_match_spec_test,

            next_selected_match_spec_generation: _next_selected_match_spec_generation,

            selected_send: _selected_send,

            next_selected_trace_pattern_generation: _next_selected_trace_pattern_generation,

            next_selected_call_trace_generation: _next_selected_call_trace_generation,

            next_selected_send_generation: _next_selected_send_generation,

            gates: _gates,
            stateless_vacant: _,

            parked_direct_process_bif_trap: _parked_direct_process_bif_trap,
            pending_process_bif_completion: _pending_process_bif_completion,
            resident_port_source: _resident_port_source,
            parked_port_request: _parked_port_request,
            completed_return: _completed_return,

            next_resident_stateless_bif_generation: _next_resident_stateless_bif_generation,

            pending_resident_exception_materialization: _pending_resident_exception_materialization,

            next_resident_exception_generation: _next_resident_exception_generation,

            pending_resident_exception_unwind: _pending_resident_exception_unwind,

            next_resident_exception_unwind_generation: _next_resident_exception_unwind_generation,

            caught_exception_pending: _caught_exception_pending,
            yielding_bif_dst: _yielding_bif_dst,
            yielding_bif_fail: _yielding_bif_fail,

            direct_tail_return_after_yielding: _direct_tail_return_after_yielding,

            direct_tail_return_pending: _direct_tail_return_pending,
            resume_via_sentinel_return: _resume_via_sentinel_return,
            hibernate_park: _hibernate_park,

            caught_stacktrace: _caught_stacktrace,

            caught_catch_value: _caught_catch_value,
            caught_class: _caught_class,
            trace_flags: _trace_flags,
            save_calls_depth: _save_calls_depth,
            gc_live_hint: _gc_live_hint,

            _policy,
        } = self;
        let _ = _policy;
        _gates.assert_detached_root_contracts();
        let _: &Option<dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement> =
            _pending_on_load_trace_retirement;
        let _: &Option<ResidentEtsClearRetirementOwner> = _pending_ets_clear_retirement;
        let _: &Option<CallablePurgeToken> = _callable_purge_token;
        let _: &Option<OnLoadCoordinatorState> = _on_load_coordinator;
        let _: &Option<PendingLoadBinaryPurge> = _pending_load_binary_purge;
        if let Some(purge) = _pending_load_binary_purge.as_ref() {
            purge.assert_detached_root_contract();
        }
        let _: &Option<PendingCallableAdmissionRetry> = _pending_callable_admission;
        let _: &Option<ProcessWord> = _pending_callable_admission_root;

        let _: &Vec<SelectedDynamicApplyOuter> = _pending_dynamic_apply_outer;

        let _: &Option<ProcessWord> = _pending_dynamic_apply_ready_result;
        let _: &Option<PendingModuleActivationRetry> = _pending_module_activation_retry;
        if let Some(holder) = _selected_call_trace.as_ref() {
            // The transport owns detached documents and its callback cohort,
            // never an execution word or an unvisited resident source.
            let _: &Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>> =
                &holder.meta_callback;
        }

        let _: &Option<ResidentReceiveCandidateHolder> = _resident_receive_candidate;

        let _: &Option<ParkedResidentProcessBifTrap> = _parked_direct_process_bif_trap;
        let _: &Option<ResidentProcessBifCompletion> = _pending_process_bif_completion;

        if let Some(holder) = _parked_direct_process_bif_trap.as_ref() {
            holder.assert_detached_root_contract();
        }

        InterpreterRootAuthorities {
            public_call: PublicCallRootAuthority { _private: () },
        }
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    #[inline]
    fn grow_stack_words(&mut self, words: usize) {
        self.stack_words = self.stack_words.saturating_add(words);
        dreamvm_gc::set_stack_words(self.stack_words);
    }

    #[inline]
    fn shrink_stack_words(&mut self, words: usize) {
        self.stack_words = self.stack_words.saturating_sub(words);
        dreamvm_gc::set_stack_words(self.stack_words);
    }

    #[inline]
    fn restore_stack_words(&mut self, words: usize) {
        self.stack_words = words;
        dreamvm_gc::set_stack_words(words);
    }

    #[inline]
    fn open_y_frame(&mut self, need: usize) {
        let new_top = self.y_top.saturating_add(need);
        let nil = self.nil_value();
        if self.y_stack.len() < new_top {
            self.y_stack.resize(new_top, nil);
        } else {
            for slot in &mut self.y_stack[self.y_top..new_top] {
                *slot = nil;
            }
        }
        self.y_top = new_top;
        self.grow_stack_words(need.saturating_add(1));
    }

    /// Retire Y slots consumed by one source-atomic tail call.
    ///
    /// Lowering provenance or a committed inline tail target proves that the
    /// call and deallocation are one BEAM opcode. Its arguments already live in
    /// X registers, so the removed frame cannot be restored by a catch or
    /// return edge. Replacing the physical slots releases cold owners before a
    /// slot boundary can conservatively inspect the retained Y allocation.
    fn retire_atomic_tail_y_slots(&mut self, words: usize) {
        let old_top = self.y_top;
        let new_top = old_top.saturating_sub(words);
        self.scrub_abandoned_y_slots(new_top, old_top);
    }

    /// Replace one permanently abandoned Y range without changing the active
    /// watermark.
    ///
    /// Catch unwinds may restore a watermark above the current one, so their
    /// latent range must remain intact. Only a range proven to lie below the
    /// old watermark and above the restored one is dead forever.
    fn scrub_abandoned_y_slots(&mut self, start: usize, end: usize) {
        debug_assert!(start <= end);
        debug_assert!(end <= self.y_stack.len());
        let nil = self.nil_value();
        for slot in &mut self.y_stack[start..end] {
            *slot = nil;
        }
    }

    /// Push one catch frame and its exact paired module owner together.
    ///
    /// The continuation stores the maximum catch Y depth through this entry.
    /// Keeping both stack mutations here prevents the derived ceiling from
    /// drifting from the CatchFrame stack.
    fn push_catch_frame(
        &mut self,
        frame: dreamvm_error::CatchFrame,
        owner: ExecutionModuleCatchOwner,
        y_register: u16,
    ) {
        let y_depth = frame.y_stack_depth as usize;
        let retained_y_ceiling = self
            .module_catch_stack
            .last()
            .map_or(y_depth, |previous| previous.retained_y_ceiling.max(y_depth));
        let continuation = ExecutionModuleCatchContinuation {
            owner,
            retained_y_ceiling,
            y_register,
        };

        self.catch_stack.push(frame);
        self.module_catch_stack.push(continuation);
    }

    /// Pop both sides of one catch continuation.
    fn pop_catch_frame(&mut self) {
        self.catch_stack.pop();
        self.module_catch_stack.pop();
    }

    /// Clear the complete catch continuation state as one lifecycle step.
    fn clear_catch_frames(&mut self) {
        self.catch_stack.clear();
        self.module_catch_stack.clear();
    }

    /// Retire only the physical Y tail that no surviving return or catch edge
    /// can restore.
    fn scrub_unrestorable_y_tail(&mut self) {
        let call_ceiling = self
            .call_stack
            .last()
            .map_or(0, |frame| frame.retained_y_ceiling);
        debug_assert_eq!(
            call_ceiling,
            self.call_stack.iter().fold(0, |ceiling, frame| {
                ceiling.max(frame.debugger_saved_x.map_or(frame.caller_y_top, |bank| {
                    frame.caller_y_top.max(bank.start + bank.live)
                }))
            })
        );
        let retained_y_ceiling = self.y_top.max(call_ceiling).max(
            self.module_catch_stack
                .last()
                .map_or(0, |frame| frame.retained_y_ceiling),
        );
        debug_assert!(retained_y_ceiling <= self.y_stack.len());
        // Keep the allocation for later frames, but retire the initialized dead
        // tail once instead of filling it with nil again at every return.
        self.y_stack.truncate(retained_y_ceiling);
    }

    fn push_return_frame(&mut self, mut frame: ReturnFrame) {
        self.call_stack.reserve(
            self.native_local_call
                .retained_call_frames
                .saturating_add(1),
        );
        let previous = self
            .call_stack
            .last()
            .map_or(0, |frame| frame.retained_y_ceiling);
        let own = frame.debugger_saved_x.map_or(frame.caller_y_top, |bank| {
            frame.caller_y_top.max(bank.start + bank.live)
        });
        frame.retained_y_ceiling = previous.max(own);
        self.call_stack.push(frame);
    }

    fn pop_return_frame(&mut self) -> Option<ReturnFrame> {
        let frame = self.call_stack.pop()?;
        if let Some(attachment) = frame.native_caller.as_ref() {
            self.release_native_caller_reservation(attachment);
        }
        Some(frame)
    }

    fn truncate_return_frames(&mut self, len: usize) {
        while self.call_stack.len() > len {
            drop(self.pop_return_frame());
        }
    }

    fn try_reserve_return_frames(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.call_stack
            .try_reserve(additional.saturating_add(self.native_local_call.retained_call_frames))
    }

    fn try_reserve_y_words(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.y_stack.try_reserve(additional)
    }

    fn nil_value(&self) -> ProcessWord {
        self.nil_word
    }

    /// Exchange two selected resident register words without exposing either
    /// word outside the process execution holder.
    ///
    /// Both coordinates and any required X-bank growth are admitted before a
    /// source word is copied. The exchange itself is therefore infallible and
    /// allocation-free, including the cross-bank X/Y case.
    fn swap_resident_register_words(
        &mut self,
        left: Register,
        right: Register,
    ) -> Result<(), InterpError> {
        let left_destination = self.reserve_operand_destination(left)?;
        let right_destination = self.reserve_operand_destination(right)?;

        let read = |register| match register {
            Register::X(index) => self
                .x_regs
                .get(usize::from(index))
                .copied()
                .unwrap_or(self.nil_word),
            Register::Y(index) => self.y_stack[self.y_top - 1 - usize::from(index)],
        };
        let left_value = read(left);
        let right_value = read(right);

        *self.prepared_operand_destination_slot(left_destination) = right_value;
        *self.prepared_operand_destination_slot(right_destination) = left_value;
        Ok(())
    }

    /// Copy one resident root directly between canonical process registers.
    ///
    /// The word is borrowed only inside the Process owner and never enters an
    /// adapter receipt or an invocation-side root bank.
    #[cfg(feature = "prepared-effect-loop-jit")]
    fn copy_resident_register_word(
        &mut self,
        source: Register,
        destination: Register,
    ) -> Result<(), InterpError> {
        if source == destination {
            return Ok(());
        }
        let destination = self.reserve_operand_destination(destination)?;
        let word = self.resident_process_word(source)?;
        *self.prepared_operand_destination_slot(destination) = word;
        Ok(())
    }

    fn code_load_epoch(&self) -> &Arc<CodeLoadEpoch> {
        self.code_load_epoch
            .as_ref()
            .expect("dispatcher installs a code-load epoch before execution")
    }

    /// Create interpreter state under the exact resident process term scope.
    ///
    /// The scope mints the nil immediate that initializes every resident word
    /// slot. It does not escape into the returned process state.
    #[doc(hidden)]
    pub fn new_in_term_scope(pid: Pid, scope: dreamvm_gc::ProcessTermScope<'_>) -> Self {
        Self::new_with_nil(pid, scope.nil())
    }

    /// Prepare an unpublished selected child interpreter with its complete
    /// entry-register capacity while the child heap remains stopped.
    ///
    /// The borrowed term scope supplies only the owner's nil immediate. It
    /// remains available to the scheduler for the later fused argument import,
    /// and a capacity refusal therefore precedes source withdrawal or heap
    /// mutation.
    #[doc(hidden)]
    pub fn prepare_selected_spawn_in_term_scope(
        pid: Pid,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        argument_count: usize,
    ) -> Option<Self> {
        let mut process = Self::new_with_nil(pid, scope.nil());
        if argument_count != 0 && !process.ensure_x(argument_count - 1) {
            return None;
        }
        Some(process)
    }

    /// Create the hidden selected fiber-bootstrap task under its process heap.
    ///
    /// The one-shot deposit token is an immediate and is installed directly
    /// into `X[0]` before the process becomes observable. Neither the nil bank
    /// nor the token word crosses this purpose terminal independently of the
    /// returned interpreter owner.
    #[doc(hidden)]
    pub fn new_selected_fiber_bootstrap_in_term_scope(
        pid: Pid,
        scope: dreamvm_gc::ProcessTermScope<'_>,
        token: i64,
    ) -> Result<Self, dreamvm_term::ExecutionWordError> {
        let nil = scope.nil();
        let token = scope.small(token)?;
        let mut process = Self::new_with_nil(pid, nil);
        process.x_regs[0] = token;
        Ok(process)
    }

    fn new_with_nil(pid: Pid, nil: ProcessWord) -> Self {
        Self {
            x_regs: vec![nil; X_REG_INITIAL],
            y_stack: Vec::new(),

            nil_word: nil,
            native_local_call: Default::default(),
            y_top: 0,
            stack_words: 0,
            call_stack: Vec::new(),
            catch_stack: Vec::new(),
            module_catch_stack: Vec::new(),
            fcalls: P::SLOT_BUDGET,
            virtual_reduction_adjustment: 0,
            ip: 0,
            pid,
            exception: None,
            module: None,
            bif_table: None,
            module_table: None,
            code_load_epoch: None,
            dispatch_module: None,
            pending_load_binary_purge: None,
            callable_purge_token: None,
            on_load_coordinator: None,
            pending_callable_admission: None,
            pending_callable_admission_root: None,

            pending_dynamic_apply_outer: Vec::new(),

            pending_dynamic_apply_replay: false,

            pending_dynamic_apply_ready_result: None,
            pending_module_activation_retry: None,
            pdict: Vec::new(),

            resident_persistent_term: None,

            next_resident_persistent_term_generation: core::num::NonZeroU64::MIN,

            resident_lexical_semantic: ResidentLexicalSemanticHolder::new(),

            resident_ets: ResidentEtsOwner::default(),
            resident_port_source: None,
            parked_port_request: None,
            completed_return: None,

            ets_super_user: false,

            parked_resident_ets_folds: Vec::new(),

            next_resident_ets_generation: core::num::NonZeroU64::MIN,
            fr_regs: Vec::new(),
            failed_autoload: None,
            pending_release_install_check: false,
            terminate_on_resume: false,

            yielding_bif: None,

            next_yielding_bif_generation: Some(core::num::NonZeroU64::MIN),

            resident_operand: None,

            resident_receive_candidate: None,

            next_resident_operand_generation: Some(core::num::NonZeroU64::MIN),

            resident_select_val: None,

            next_resident_select_val_generation: Some(core::num::NonZeroU64::MIN),

            resident_get_map_elements: None,

            next_get_map_elements_generation: Some(core::num::NonZeroU64::MIN),

            resident_map_update: None,

            next_map_update_generation: Some(core::num::NonZeroU64::MIN),

            resident_nif_init: None,

            resident_rustler_call: None,

            next_resident_nif_init_generation: Some(core::num::NonZeroU64::MIN),

            resident_writable_construction: None,

            next_writable_construction_generation: Some(core::num::NonZeroU64::MIN),

            resident_put_record: None,

            next_resident_put_record_generation: Some(core::num::NonZeroU64::MIN),

            resident_module_info: None,

            resident_introspect_source: None,

            next_resident_module_info_generation: Some(core::num::NonZeroU64::MIN),

            selected_trace_pattern_compile: None,
            pending_on_load_trace_retirement: None,
            pending_ets_clear_retirement: None,

            selected_call_trace: None,

            selected_match_spec_test: None,

            next_selected_match_spec_generation: Some(core::num::NonZeroU64::MIN),

            selected_send: None,

            next_selected_trace_pattern_generation: Some(core::num::NonZeroU64::MIN),

            next_selected_call_trace_generation: Some(core::num::NonZeroU64::MIN),

            next_selected_send_generation: Some(core::num::NonZeroU64::MIN),

            gates: DispatchGates::default(),
            stateless_vacant: None,

            parked_direct_process_bif_trap: None,
            pending_process_bif_completion: None,

            next_resident_stateless_bif_generation: Some(core::num::NonZeroU64::MIN),

            pending_resident_exception_materialization: None,

            next_resident_exception_generation: Some(core::num::NonZeroU64::MIN),

            pending_resident_exception_unwind: None,

            next_resident_exception_unwind_generation: Some(core::num::NonZeroU64::MIN),

            caught_exception_pending: false,
            yielding_bif_dst: Register::X(0),
            yielding_bif_fail: Label::NO_FAIL,

            direct_tail_return_after_yielding: false,

            direct_tail_return_pending: false,
            resume_via_sentinel_return: false,
            hibernate_park: None,

            caught_stacktrace: nil,

            caught_catch_value: None,
            caught_class: dreamvm_error::Class::Error,
            trace_flags: 0,
            save_calls_depth: None,
            gc_live_hint: None,

            _policy: std::marker::PhantomData,
        }
    }

    /// Validate the execution-state invariants shared by both hibernate
    /// lifecycles before the request leaves the interpreter.
    fn assert_hibernate_entry_quiescent(&self) {
        assert!(
            self.exception.is_none(),
            "hibernate cannot hand off with an undrained exception"
        );
        assert!(
            self.yielding_bif.is_none(),
            "hibernate cannot hand off while native CPU work is still yielding"
        );
        assert!(
            !self.terminate_on_resume && !self.resume_via_sentinel_return && {
                !self.direct_tail_return_pending && !self.direct_tail_return_after_yielding
            },
            "hibernate cannot hand off with a trap-return one-shot armed"
        );

        assert!(
            self.pending_module_activation_retry.is_none(),
            "hibernate cannot hand off while a module activation retry is parked"
        );
        assert!(
            self.resident_persistent_term.is_none(),
            "hibernate cannot hand off while persistent-term settlement is active"
        );
        assert!(
            self.parked_direct_process_bif_trap.is_none(),
            "hibernate cannot hand off while a direct process BIF trap is parked"
        );
        assert!(
            self.pending_process_bif_completion.is_none(),
            "hibernate cannot hand off while a process BIF completion awaits settlement"
        );
    }

    /// Assert the typed interpreter-to-scheduler hibernate handoff.
    ///
    /// The scheduler repeats this check immediately before collection. That
    /// makes any future state added between dispatch and collection fail at the
    /// lifecycle boundary instead of becoming a silent root omission.
    #[doc(hidden)]
    pub fn assert_hibernate_handoff(&self, continuation: HibernateContinuation) {
        self.assert_hibernate_entry_quiescent();
        match continuation {
            HibernateContinuation::ResumeCaller { .. } => {
                assert!(
                    self.hibernate_park == Some(HibernateParkKind::Caller),
                    "hibernate/0 must carry its caller park lifecycle"
                );
            }
            HibernateContinuation::ResumeMfa { .. } => {
                assert_eq!(
                    self.hibernate_park,
                    Some(HibernateParkKind::Mfa),
                    "hibernate/3 must carry its MFA park lifecycle"
                );
                assert!(
                    self.call_stack.is_empty()
                        && self.y_stack.is_empty()
                        && self.y_top == 0
                        && self.stack_words == 0
                        && self.catch_stack.is_empty()
                        && self.module_catch_stack.is_empty(),
                    "hibernate/3 must discard every BEAM stack component"
                );
            }
        }
    }

    /// Assert the hibernate handoff against the exact current heap owner.
    ///
    /// The migration representation cannot inspect a direct X-register word
    /// without its owning RegionSet. The dispatcher therefore repeats the
    /// structural handoff check and lends X0 through the exact current
    /// [`dreamvm_process::ProcessTermContext`] immediately before hibernate
    /// collection.
    #[doc(hidden)]
    pub fn assert_hibernate_handoff_with_current_terms(
        &self,
        continuation: HibernateContinuation,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        ok: &AtomIndex,
    ) {
        self.assert_hibernate_handoff(continuation);
        if let HibernateContinuation::ResumeCaller { .. } = continuation {
            let mut observed = None;
            terms
                .with_term_ref(self.x_regs[0], &mut |value| {
                    observed = Some(
                        value
                            .as_atom()
                            .expect("hibernate/0 X0 must remain structurally valid"),
                    );
                })
                .expect("hibernate/0 X0 must belong to the exact current process heap");
            assert_eq!(
                observed.flatten().as_ref(),
                Some(ok.atom()),
                "hibernate/0 must carry the VM atom registry's ok entry in X0"
            );
        }
    }

    /// Install the hibernate/0 result directly into private X0.
    ///
    /// The exact current term context mints the scalar word and lends it only
    /// to this assignment. No register word or construction authority is
    /// returned to the scheduler.
    #[doc(hidden)]
    pub fn prepare_hibernate0_result(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        ok: &AtomIndex,
    ) {
        self.x_regs[0] = terms
            .atom_word(ok)
            .expect("the admitted ok atom must fit one execution word");
    }

    /// Set the hibernate resume point and clear every dead X register.
    ///
    /// The interpreter owns both the private register bank and its inert nil
    /// word. Keeping this transition here prevents the scheduler from
    /// recovering a raw register surface during the heap authority switch.
    #[doc(hidden)]
    pub fn prepare_hibernate_collection(&mut self, continuation: HibernateContinuation) {
        let live_x = continuation.live_x();
        assert!(
            live_x <= self.x_regs.len(),
            "hibernate live X-register prefix exceeds the allocated bank"
        );
        self.ip = continuation.resume_ip();
        let nil = self.nil_value();
        for x in self.x_regs.iter_mut().skip(live_x) {
            *x = nil;
        }
    }

    /// Ensure the X-register bank is allocated up to (and including) index
    /// `idx`, growing it with nil-filled slots if needed.
    ///
    /// The grow is capped at [`X_REG_COUNT`]: an index at or beyond the logical
    /// register count is never a valid BEAM register, so the caller (a
    /// bounds-checked accessor) surfaces a `RegisterOutOfBounds` rather than
    /// growing past the contract. A request within the existing length is a
    /// no-op, so the hot path -- writes to low, already-allocated indices --
    /// pays only an `idx < len` comparison; the actual `resize` is cold,
    /// firing once per process the first time a higher register is written.
    ///
    /// Returns `true` when `idx` is now in range (`idx < x_regs.len()`),
    /// `false` when `idx >= X_REG_COUNT` and the bank was left unchanged.
    #[inline]
    pub fn ensure_x(&mut self, idx: usize) -> bool {
        if idx < self.x_regs.len() {
            return true;
        }
        if idx >= X_REG_COUNT {
            return false;
        }
        self.x_regs.resize(idx + 1, self.nil_value());
        true
    }

    /// Record a `live` hint observed from a BEAM opcode that carries one
    /// (`gc_bif1/2/3`, `allocate`, `test_heap`).
    ///
    /// The slot-boundary GC trigger calls [`Self::take_gc_live_hint`] to read
    /// (and clear) the value, narrowing the X-register root scan to
    /// `x_regs[0..live]`. Values above [`X_REG_COUNT`] are clamped: BEAM emits
    /// at most ~1023, but a clamp is the safe response if the loader ever
    /// admits something larger.
    #[inline]
    pub fn record_gc_live(&mut self, live: u32) {
        let clamped = live.min(X_REG_COUNT as u32) as u16;
        self.gc_live_hint = Some(clamped);
    }

    /// Consume the most recent `live` hint, returning the X-register count the
    /// GC root scan should walk.
    ///
    /// Returns `None` when no live-bearing opcode has executed since the last
    /// consume (e.g. fresh process, exception unwind cleared mid-flight state,
    /// or a slot of nothing-but-non-GC instructions). The caller falls back to
    /// the full register file, which is conservatively safe -- it over-traces
    /// dead slots but never drops a live root.
    #[inline]
    pub fn take_gc_live_hint(&mut self) -> Option<u16> {
        self.gc_live_hint.take()
    }

    /// D1b auto-load decision: if a prior scheduler load attempt for `module`
    /// already failed (the hint is set and names this module), consume the hint
    /// and return `true` -- the dispatch site must raise `undef` rather than
    /// signal [`InterpError::ModuleNotLoaded`] again. Otherwise return `false`
    /// (the site signals `ModuleNotLoaded` so the scheduler attempts the load).
    ///
    /// Consuming (clearing) the hint ensures a single failed module does not
    /// poison a later, unrelated cross-module call in the same process.
    pub fn autoload_already_failed(&mut self, module: &AtomIndex) -> bool {
        if self.failed_autoload.as_ref() == Some(module) {
            self.failed_autoload = None;
            true
        } else {
            // A hint for a *different* module is stale (the retry resolved a
            // different miss); clear it so it cannot mis-fire later.
            self.failed_autoload = None;
            false
        }
    }

    /// Lend the exact fresh entry X prefix to one selected Fiber Eval import.
    ///
    /// The callback cannot retain a resident word. All capacity is established
    /// before the prefix is exposed, so a successful guarded import can fill
    /// the still-private child without a later allocation or word escape.
    #[doc(hidden)]
    pub fn with_selected_fiber_eval_argument_slots<R>(
        &mut self,
        argument_count: usize,
        install: impl FnOnce(&mut [ProcessWord]) -> R,
    ) -> Option<R> {
        if argument_count != 0 && !self.ensure_x(argument_count - 1) {
            return None;
        }
        Some(install(&mut self.x_regs[..argument_count]))
    }

    /// Lend the unpublished entry-register prefix for one selected child
    /// activation.
    ///
    /// Register capacity is established before the move-only spawn intent is
    /// claimed. The stopped child-heap transaction fills this prefix only
    /// after its RegionSet swap commits, and the complete interpreter owner is
    /// installed into the resident before directory activation publishes.
    #[doc(hidden)]
    pub fn with_selected_spawn_argument_slots<R>(
        &mut self,
        argument_count: usize,
        install: impl FnOnce(&mut [ProcessWord]) -> R,
    ) -> Option<R> {
        if argument_count != 0 && !self.ensure_x(argument_count - 1) {
            return None;
        }
        Some(install(&mut self.x_regs[..argument_count]))
    }

    /// Lend the sole fresh entry X slot to a selected Fiber resolver import.
    ///
    /// The higher-ranked process scope owns the callback. No resident word can
    /// escape the still-private `whereis_name/1` child before publication.
    #[doc(hidden)]
    pub fn with_selected_fiber_resolver_argument_slot<R>(
        &mut self,
        install: impl FnOnce(&mut [ProcessWord]) -> R,
    ) -> Option<R> {
        if !self.ensure_x(0) {
            return None;
        }
        Some(install(&mut self.x_regs[..1]))
    }

    /// Lend every interpreter slot to the complete scheduler RootInventory.
    ///
    /// The visitor is the sole mutable projection of the retained interpreter
    /// holders. It validates the lifecycle before lending any slot and keeps
    /// all disjoint field borrows inside this owner.
    // Each callback lends one distinct semantic workspace to the complete
    // inventory; keep those disjoint borrow roles explicit in this boundary.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn visit_execution_roots_mut<'roots>(
        &'roots mut self,
        lifecycle: InterpreterExecutionRootLifecycle,
        mut visit: impl FnMut(InterpreterExecutionRootRole, &'roots mut ProcessWord),
        retain_map_update: impl FnOnce(
            u64,
            usize,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        retain_map_query: impl FnOnce(
            u64,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        retain_lexical_semantic: impl FnOnce(
            u64,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        retain_yielding_map_snapshot: impl FnMut(
            u64,
            usize,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        retain_yielding_semantic_pair: impl FnOnce(
            u64,
            usize,
            usize,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
    ) {
        let (x_extent, y_extent) = match lifecycle {
            InterpreterExecutionRootLifecycle::Running { x_extent, y_extent } => {
                (x_extent, y_extent)
            }
            InterpreterExecutionRootLifecycle::Hibernate0 => (1, self.y_stack.len()),
            InterpreterExecutionRootLifecycle::Hibernate3 { arity } => (arity, 0),
        };
        assert!(
            x_extent <= self.x_regs.len(),
            "GC X-register extent exceeds allocated storage"
        );
        assert!(
            y_extent <= self.y_stack.len(),
            "GC Y-stack extent exceeds allocated storage"
        );

        for slot in &mut self.x_regs[..x_extent] {
            visit(InterpreterExecutionRootRole::XRegister, slot);
        }
        for slot in &mut self.y_stack[..y_extent] {
            visit(InterpreterExecutionRootRole::YStack, slot);
        }
        let mut visit_bank = |bank: &'roots mut NativeIntegerBank, parents: usize| {
            for (index, slot) in bank.x.iter_mut().enumerate() {
                if bank.live_x & (1 << index) != 0 {
                    visit(InterpreterExecutionRootRole::NativeIntegerX, slot);
                }
            }
            for (index, slot) in bank.y.iter_mut().enumerate() {
                if bank.live_y & (1 << index) != 0 {
                    visit(InterpreterExecutionRootRole::NativeIntegerY, slot);
                }
            }
            for parent in &mut bank.parents[..parents] {
                visit(
                    InterpreterExecutionRootRole::NativeIntegerParent,
                    &mut parent.y0,
                );
            }
        };
        if let Some(bank) = self.native_local_call.bank.as_mut()
            && bank.frozen
        {
            let parents = self
                .native_local_call
                .active
                .as_ref()
                .expect("frozen active bank has original state")
                .parents;
            visit_bank(bank, parents);
        }
        if let Some(attachment) = self.native_local_call.pending_external.as_mut()
            && let Some((bank, parents)) = attachment.frozen_bank_mut()
        {
            visit_bank(bank, parents);
        }
        for frame in &mut self.call_stack {
            if let Some(attachment) = frame.native_caller.as_mut()
                && let Some((bank, parents)) = attachment.frozen_bank_mut()
            {
                visit_bank(bank, parents);
            }
        }
        for (key, value) in &mut self.pdict {
            visit(InterpreterExecutionRootRole::ProcessDictionaryKey, key);
            visit(InterpreterExecutionRootRole::ProcessDictionaryValue, value);
        }

        if let Some(source) = self.resident_introspect_source.as_mut() {
            visit(
                InterpreterExecutionRootRole::ResidentIntrospectSource,
                source,
            );
        }
        visit(
            InterpreterExecutionRootRole::CaughtStacktrace,
            &mut self.caught_stacktrace,
        );

        if let Some(value) = self.caught_catch_value.as_mut() {
            visit(InterpreterExecutionRootRole::CaughtCatchValue, value);
        }

        match lifecycle {
            InterpreterExecutionRootLifecycle::Running { .. } => {
                if let Some(exception) = self.exception.as_mut() {
                    exception.visit_term_roots_mut(|_role, slot| {
                        visit(InterpreterExecutionRootRole::Exception, slot);
                    });
                }

                if let Some(continuation) = self.yielding_bif.as_mut() {
                    continuation.visit_roots_mut(
                        |slot| visit(InterpreterExecutionRootRole::YieldingBif, slot),
                        retain_yielding_map_snapshot,
                        retain_yielding_semantic_pair,
                    );
                }

                if let Some(holder) = self.resident_operand.as_mut() {
                    for slot in &mut holder.values {
                        visit(InterpreterExecutionRootRole::ResidentOperand, slot);
                    }
                }

                if let Some(holder) = self.resident_select_val.as_mut() {
                    for slot in &mut holder.values {
                        visit(InterpreterExecutionRootRole::ResidentSelectVal, slot);
                    }
                }

                if let Some(holder) = self.resident_get_map_elements.as_mut() {
                    let roots_len = holder.roots.len();
                    let semantic_roots_len = holder.semantic_roots.len();
                    for root in &mut holder.roots {
                        visit(
                            InterpreterExecutionRootRole::ResidentGetMapElementsSource,
                            root,
                        );
                    }
                    for root in &mut holder.semantic_roots {
                        visit(
                            InterpreterExecutionRootRole::ResidentGetMapElementsSource,
                            root,
                        );
                    }
                    visit(
                        InterpreterExecutionRootRole::ResidentGetMapElementsSource,
                        &mut holder.result,
                    );
                    retain_map_query(
                        holder.generation.get(),
                        roots_len,
                        semantic_roots_len,
                        &mut holder.candidate_semantics,
                    );
                }

                if let Some(holder) = self.resident_map_update.as_mut() {
                    let ResidentMapUpdateHolder {
                        generation,
                        roots,
                        semantic_roots,
                        result,
                        candidate_semantics,
                        pending_point,
                        ..
                    } = holder;
                    let roots_len = roots.len();
                    let semantic_roots_len = semantic_roots.len();
                    for root in roots {
                        visit(InterpreterExecutionRootRole::ResidentMapUpdate, root);
                    }
                    for root in semantic_roots {
                        visit(InterpreterExecutionRootRole::ResidentMapUpdate, root);
                    }
                    visit(InterpreterExecutionRootRole::ResidentMapUpdate, result);
                    let pending_point_roots_len =
                        pending_point.as_ref().map_or(0, |point| point.root_count());
                    if let Some(point) = pending_point {
                        point.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentMapUpdate, root);
                        });
                    }
                    retain_map_update(
                        generation.get(),
                        roots_len,
                        semantic_roots_len,
                        pending_point_roots_len,
                        candidate_semantics,
                    );
                }

                if let Some(send) = self.selected_send.as_mut() {
                    match send {
                        SelectedSendState::Options(holder) => visit(
                            InterpreterExecutionRootRole::ResidentSendOptions,
                            &mut holder.cursor,
                        ),
                        SelectedSendState::Ready(holder) => {
                            if let Some(detach) = holder.detach.as_mut() {
                                detach.visit_roots_mut(|root| {
                                    visit(InterpreterExecutionRootRole::ResidentSendDetach, root);
                                });
                            }
                        }
                    }
                }

                if let Some(ResidentPersistentTermStage::Detaching(detach)) = self
                    .resident_persistent_term
                    .as_mut()
                    .map(|holder| &mut holder.stage)
                {
                    detach.visit_roots_mut(|root| {
                        visit(
                            InterpreterExecutionRootRole::ResidentPersistentTermDetach,
                            root,
                        );
                    });
                }

                if let Some(holder) = self.selected_trace_pattern_compile.as_mut() {
                    let holder: &mut SelectedTracePatternCompileHolder = holder;
                    if let Some((_, state)) = &mut holder.plan.meta_state {
                        visit(
                            InterpreterExecutionRootRole::ResidentTracePatternDetach,
                            state,
                        );
                    }
                    match &mut holder.state {
                        SelectedTracePatternCompileState::Flags { cursor, .. } => visit(
                            InterpreterExecutionRootRole::ResidentTracePatternDetach,
                            cursor,
                        ),
                        SelectedTracePatternCompileState::Detaching(detach) => detach
                            .visit_roots_mut(|root| {
                                visit(
                                    InterpreterExecutionRootRole::ResidentTracePatternDetach,
                                    root,
                                );
                            }),
                        _ => {}
                    }
                }

                if let Some(holder) = self.selected_call_trace.as_mut() {
                    let holder: &mut SelectedCallTraceEvaluationHolder = holder;
                    if let Some(source) = holder.arguments_source.as_mut() {
                        match source {
                            SelectedCallTraceSource::Building(root)
                            | SelectedCallTraceSource::AwaitingDetach(root) => {
                                visit(InterpreterExecutionRootRole::ResidentCallTraceSource, root);
                            }
                            SelectedCallTraceSource::Detaching(detach) => {
                                detach.visit_roots_mut(|root| {
                                    visit(
                                        InterpreterExecutionRootRole::ResidentCallTraceSource,
                                        root,
                                    );
                                })
                            }
                            SelectedCallTraceSource::Ready(_) => {}
                        }
                    }
                    if let Some(primitive) = holder.primitive.as_mut() {
                        for root in &mut primitive.arguments {
                            visit(InterpreterExecutionRootRole::ResidentCallTraceSource, root);
                        }
                        match primitive.result.as_mut() {
                            Some(
                                SelectedCallTraceSource::Building(root)
                                | SelectedCallTraceSource::AwaitingDetach(root),
                            ) => {
                                visit(InterpreterExecutionRootRole::ResidentCallTraceSource, root);
                            }
                            Some(SelectedCallTraceSource::Detaching(detach)) => detach
                                .visit_roots_mut(|root| {
                                    visit(
                                        InterpreterExecutionRootRole::ResidentCallTraceSource,
                                        root,
                                    );
                                }),
                            Some(SelectedCallTraceSource::Ready(_)) | None => {}
                        }
                    }
                }

                if let Some(holder) = self
                    .selected_match_spec_test
                    .as_mut()
                    .map(SelectedMatchSpecOwner::holder_mut)
                {
                    match &mut holder.stage {
                        SelectedMatchSpecStage::Detaching(detach) => {
                            detach.visit_roots_mut(|root| {
                                visit(
                                    InterpreterExecutionRootRole::ResidentMatchSpecTestSource,
                                    root,
                                );
                            });
                        }
                        SelectedMatchSpecStage::Terminal {
                            render:
                                MatchSpecDiagnosticRender {
                                    phase: MatchSpecDiagnosticPhase::SourceWord(root),
                                    ..
                                },
                            ..
                        } => {
                            visit(
                                InterpreterExecutionRootRole::ResidentMatchSpecTestSource,
                                root,
                            );
                        }
                        SelectedMatchSpecStage::Evaluating {
                            primitive: Some(primitive),
                            ..
                        } => {
                            for root in &mut primitive.arguments {
                                visit(
                                    InterpreterExecutionRootRole::ResidentMatchSpecTestSource,
                                    root,
                                );
                            }
                            match primitive.result.as_mut() {
                                Some(
                                    SelectedCallTraceSource::Building(root)
                                    | SelectedCallTraceSource::AwaitingDetach(root),
                                ) => {
                                    visit(
                                        InterpreterExecutionRootRole::ResidentMatchSpecTestSource,
                                        root,
                                    );
                                }
                                Some(SelectedCallTraceSource::Detaching(detach)) => {
                                    detach.visit_roots_mut(|root| {
                                        visit(InterpreterExecutionRootRole::ResidentMatchSpecTestSource, root);
                                    });
                                }
                                Some(SelectedCallTraceSource::Ready(_)) | None => {}
                            }
                        }
                        _ => {}
                    }
                }

                {
                    let geometry = self.resident_lexical_semantic.postcollection_geometry();
                    let ResidentLexicalSemanticHolder {
                        roots, semantics, ..
                    } = &mut self.resident_lexical_semantic;
                    for root in roots {
                        visit(InterpreterExecutionRootRole::ResidentLexicalSemantic, root);
                    }
                    if let Some((generation, roots_len, semantic_roots_len)) = geometry {
                        retain_lexical_semantic(
                            generation,
                            roots_len,
                            semantic_roots_len,
                            semantics,
                        );
                    }
                }

                if let Some(holder) = self.resident_nif_init.as_mut() {
                    visit(
                        InterpreterExecutionRootRole::ResidentNifInit,
                        &mut holder.source,
                    );
                    if let Some(ResidentNifInitStage::Detaching(detach)) = holder.stage.as_mut() {
                        detach.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentNifInit, root);
                        });
                    }
                }

                if let Some(holder) = self.resident_rustler_call.as_mut() {
                    holder.visit_roots_mut(|root| {
                        visit(InterpreterExecutionRootRole::ResidentNifInit, root);
                    });
                }

                if let Some(holder) = self.completed_return.as_mut() {
                    visit(
                        InterpreterExecutionRootRole::ResidentCompletedReturn,
                        &mut holder.root,
                    );
                    if let Some(detach) = holder.detach.as_mut() {
                        detach.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentCompletedReturn, root)
                        });
                    }
                }
                if let Some(detach) = self
                    .resident_port_source
                    .as_mut()
                    .and_then(|holder| holder.detach.as_mut())
                {
                    detach.visit_roots_mut(|root| {
                        visit(InterpreterExecutionRootRole::ResidentPortSource, root)
                    });
                }
                for holder in self.resident_ets.iter_mut().chain(
                    self.parked_resident_ets_folds
                        .iter_mut()
                        .flat_map(ResidentEtsOwner::iter_mut),
                ) {
                    if let Some((_, detach)) = holder.source_detach.as_mut() {
                        detach.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentEts, root)
                        });
                    }
                    if let Some(batch) = holder.insert_batch.as_mut() {
                        batch.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentEts, root)
                        });
                    }
                    if let Some(counter) = holder.counter.as_mut() {
                        counter.visit_roots_mut(|root| {
                            visit(InterpreterExecutionRootRole::ResidentEts, root)
                        });
                    }
                    if let Some(key) = holder.key_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, key);
                    }
                    if let Some(candidate) = holder.candidate_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, candidate);
                    }
                    if let Some(default) = holder.default_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, default);
                    }
                    if let Some(result) = holder.result_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, result);
                    }
                    if let Some(heir_data) = holder.heir_data_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, heir_data);
                    }
                    if let Some(fun) = holder.fold_fun_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, fun);
                    }
                    if let Some(accumulator) = holder.fold_acc_root.as_mut() {
                        visit(InterpreterExecutionRootRole::ResidentEts, accumulator);
                    }
                }

                if let Some(holder) = self.resident_writable_construction.as_mut() {
                    for root in &mut holder.roots {
                        visit(
                            InterpreterExecutionRootRole::ResidentWritableConstruction,
                            root,
                        );
                    }
                    visit(
                        InterpreterExecutionRootRole::ResidentWritableConstruction,
                        &mut holder.phase_one_writer,
                    );
                }

                if let Some(holder) = self.resident_put_record.as_mut() {
                    for slot in &mut holder.values {
                        visit(InterpreterExecutionRootRole::ResidentPutRecord, slot);
                    }
                }

                if let Some(holder) = self.resident_module_info.as_mut() {
                    visit(
                        InterpreterExecutionRootRole::ResidentModuleInfo,
                        &mut holder.value,
                    );
                }

                if let Some(holder) = self.gates.resident_stateless_bif_mut().as_mut() {
                    let holder = &mut **holder;
                    if let Some(detach) = holder
                        .init_notification
                        .as_mut()
                        .and_then(|call| call.detach.as_mut())
                    {
                        detach.visit_roots_mut(|slot| {
                            visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot)
                        });
                    }
                    for slot in &mut holder.arguments {
                        visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot);
                    }
                    visit(
                        InterpreterExecutionRootRole::ResidentStatelessBif,
                        &mut holder.result,
                    );
                    if let Some(exception) = holder.exception.as_mut() {
                        exception.visit_term_roots_mut(|_role, slot| {
                            visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot);
                        });
                    }
                    if let Some(terminal) = holder.once_terminal.as_mut() {
                        terminal.visit_execution_roots_mut();
                    }
                    if let Some(call) = holder.config_fd.as_mut() {
                        call.visit_roots_mut(|slot| {
                            visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot);
                        });
                    }
                    if let Some(call) = holder.code_atomic_load.as_mut() {
                        call.visit_roots_mut(|slot| {
                            visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot);
                        });
                    }
                    if let Some(call) = holder.remote_flag.as_mut() {
                        call[0].visit_roots_mut(|slot| {
                            visit(InterpreterExecutionRootRole::ResidentStatelessBif, slot);
                        });
                    }
                }
            }
            InterpreterExecutionRootLifecycle::Hibernate0
            | InterpreterExecutionRootLifecycle::Hibernate3 { .. } => {
                assert!(
                    self.exception.is_none(),
                    "hibernate root scope excludes an in-flight exception"
                );
                assert!(
                    self.yielding_bif.is_none(),
                    "hibernate root scope excludes yielding native work"
                );
                assert!(
                    self.pending_module_activation_retry.is_none(),
                    "hibernate root scope excludes module-activation retry state"
                );
                assert!(
                    self.resident_operand.is_none(),
                    "hibernate root scope excludes operand materialization"
                );
                assert!(
                    self.resident_select_val.is_none(),
                    "hibernate root scope excludes select_val materialization"
                );
                assert!(
                    self.resident_get_map_elements.is_none(),
                    "hibernate root scope excludes GetMapElements settlement"
                );
                assert!(
                    self.resident_map_update.is_none(),
                    "hibernate root scope excludes map-update settlement"
                );
                assert!(
                    self.resident_persistent_term.is_none(),
                    "hibernate root scope excludes persistent-term settlement"
                );
                assert!(
                    self.selected_trace_pattern_compile.is_none(),
                    "hibernate root scope excludes trace-pattern source settlement"
                );
                assert!(
                    self.resident_lexical_semantic.identity.is_none()
                        && self.resident_lexical_semantic.roots.is_empty()
                        && self.resident_lexical_semantic.semantics.is_clear(),
                    "hibernate root scope excludes lexical semantic settlement"
                );
                assert!(
                    self.resident_nif_init.is_none(),
                    "hibernate root scope excludes NIF-init settlement"
                );
                assert!(
                    self.resident_ets.is_none() && self.parked_resident_ets_folds.is_empty(),
                    "hibernate root scope excludes ETS settlement"
                );
                assert!(
                    self.resident_module_info.is_none(),
                    "hibernate root scope excludes module-info materialization"
                );
                assert!(
                    self.gates.resident_stateless_bif().is_none(),
                    "hibernate root scope excludes stateless BIF dispatch"
                );
                assert!(
                    self.parked_direct_process_bif_trap.is_none(),
                    "hibernate root scope excludes a parked direct process BIF trap"
                );
            }
        }

        match lifecycle {
            InterpreterExecutionRootLifecycle::Running { .. }
            | InterpreterExecutionRootLifecycle::Hibernate0 => {
                if let Some(slot) = self.pending_callable_admission_root.as_mut() {
                    visit(InterpreterExecutionRootRole::PendingApply, slot);
                }

                for outer in &mut self.pending_dynamic_apply_outer {
                    for slot in &mut outer.roots[..outer.arity] {
                        visit(InterpreterExecutionRootRole::PendingApply, slot);
                    }
                }

                if let Some(result) = self.pending_dynamic_apply_ready_result.as_mut() {
                    visit(InterpreterExecutionRootRole::PendingApply, result);
                }
                if let Some(slot) = self
                    .pending_module_activation_retry
                    .as_mut()
                    .and_then(|pending| pending.original_x0.as_mut())
                {
                    visit(InterpreterExecutionRootRole::ModuleActivationRetry, slot);
                }
            }
            InterpreterExecutionRootLifecycle::Hibernate3 { .. } => {
                assert!(
                    self.pending_callable_admission_root.is_none(),
                    "hibernate/3 root scope excludes callable-admission roots"
                );
                assert!(
                    self.pending_dynamic_apply_outer.is_empty(),
                    "hibernate/3 root scope excludes dynamic apply inputs"
                );
                assert!(self.pending_dynamic_apply_ready_result.is_none());
                assert!(
                    self.pending_module_activation_retry.is_none(),
                    "hibernate/3 root scope excludes module-activation retry state"
                );
            }
        }
    }

    /// Declare exact execution-root counts without invoking a mutable visitor.
    #[doc(hidden)]
    #[must_use]
    pub fn execution_root_counts(
        &self,
        lifecycle: InterpreterExecutionRootLifecycle,
        heap_bearing_only: bool,
    ) -> InterpreterExecutionRootCounts {
        let (x_extent, y_extent) = match lifecycle {
            InterpreterExecutionRootLifecycle::Running { x_extent, y_extent } => {
                (x_extent, y_extent)
            }
            InterpreterExecutionRootLifecycle::Hibernate0 => (1, self.y_stack.len()),
            InterpreterExecutionRootLifecycle::Hibernate3 { arity } => (arity, 0),
        };
        assert!(
            x_extent <= self.x_regs.len(),
            "GC X-register extent exceeds allocated storage"
        );
        assert!(
            y_extent <= self.y_stack.len(),
            "GC Y-stack extent exceeds allocated storage"
        );

        let count_registers = |slots: &[ProcessWord]| {
            let _ = heap_bearing_only;
            slots.len()
        };

        let mut counts = [0; InterpreterExecutionRootRole::COUNT];
        counts[InterpreterExecutionRootRole::XRegister as usize] =
            count_registers(&self.x_regs[..x_extent]);
        counts[InterpreterExecutionRootRole::YStack as usize] =
            count_registers(&self.y_stack[..y_extent]);
        self.visit_frozen_native_banks(|bank, parents| {
            counts[InterpreterExecutionRootRole::NativeIntegerX as usize] +=
                bank.live_x.count_ones() as usize;
            counts[InterpreterExecutionRootRole::NativeIntegerY as usize] +=
                bank.live_y.count_ones() as usize;
            counts[InterpreterExecutionRootRole::NativeIntegerParent as usize] += parents;
        });
        counts[InterpreterExecutionRootRole::ProcessDictionaryKey as usize] = self.pdict.len();
        counts[InterpreterExecutionRootRole::ProcessDictionaryValue as usize] = self.pdict.len();

        {
            counts[InterpreterExecutionRootRole::ResidentIntrospectSource as usize] =
                usize::from(self.resident_introspect_source.is_some());
        }
        counts[InterpreterExecutionRootRole::CaughtStacktrace as usize] = 1;

        {
            counts[InterpreterExecutionRootRole::CaughtCatchValue as usize] =
                usize::from(self.caught_catch_value.is_some());
        }

        match lifecycle {
            InterpreterExecutionRootLifecycle::Running { .. } => {
                counts[InterpreterExecutionRootRole::Exception as usize] =
                    self.resident_exception_root_count();

                {
                    counts[InterpreterExecutionRootRole::YieldingBif as usize] = self
                        .yielding_bif
                        .as_ref()
                        .map_or(0, ResidentYieldingBif::root_count);
                    counts[InterpreterExecutionRootRole::ResidentOperand as usize] = self
                        .resident_operand
                        .as_ref()
                        .map_or(0, |holder| holder.values.len());
                    counts[InterpreterExecutionRootRole::ResidentSelectVal as usize] = self
                        .resident_select_val
                        .as_ref()
                        .map_or(0, |holder| holder.values.len());
                    counts[InterpreterExecutionRootRole::ResidentGetMapElementsSource as usize] =
                        self.resident_get_map_elements.as_ref().map_or(0, |holder| {
                            holder
                                .roots
                                .len()
                                .checked_add(holder.semantic_roots.len())
                                .and_then(|count| count.checked_add(1))
                                .expect("resident GetMapElements root count fits usize")
                        });
                    counts[InterpreterExecutionRootRole::ResidentMapUpdate as usize] =
                        self.resident_map_update.as_ref().map_or(0, |holder| {
                            holder
                                .roots
                                .len()
                                .checked_add(holder.semantic_roots.len())
                                .and_then(|count| count.checked_add(1))
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .pending_point
                                            .as_ref()
                                            .map_or(0, |point| point.root_count()),
                                    )
                                })
                                .expect("resident map-update root count fits usize")
                        });
                    if let Some(send) = self.selected_send.as_ref() {
                        match send {
                            SelectedSendState::Options(_) => {
                                counts
                                    [InterpreterExecutionRootRole::ResidentSendOptions as usize] =
                                    1;
                            }
                            SelectedSendState::Ready(holder) => {
                                counts[InterpreterExecutionRootRole::ResidentSendDetach as usize] =
                                    holder.detach.as_ref().map_or(
                                        0,
                                        dreamvm_process::ResidentSendSourceDetachSession::root_count,
                                    );
                            }
                        }
                    }
                    counts[InterpreterExecutionRootRole::ResidentPersistentTermDetach as usize] =
                        self.resident_persistent_term.as_ref().map_or(0, |holder| {
                            match &holder.stage {
                                ResidentPersistentTermStage::Detaching(detach) => {
                                    detach.root_count()
                                }
                                _ => 0,
                            }
                        });
                    counts[InterpreterExecutionRootRole::ResidentTracePatternDetach as usize] =
                        self.selected_trace_pattern_compile
                            .as_ref()
                            .map_or(0, |holder| {
                                usize::from(holder.plan.meta_state.is_some())
                                    + match &holder.state {
                                        SelectedTracePatternCompileState::Detaching(detach) => {
                                            detach.root_count()
                                        }
                                        SelectedTracePatternCompileState::Flags { .. } => 1,
                                        _ => 0,
                                    }
                            });
                    counts[InterpreterExecutionRootRole::ResidentCallTraceSource as usize] = self
                        .selected_call_trace
                        .as_ref()
                        .and_then(|holder| holder.arguments_source.as_ref())
                        .map_or(0, |source| match source {
                            SelectedCallTraceSource::Building(_)
                            | SelectedCallTraceSource::AwaitingDetach(_) => 1,
                            SelectedCallTraceSource::Detaching(detach) => detach.root_count(),
                            SelectedCallTraceSource::Ready(_) => 0,
                        });
                    if let Some(primitive) = self
                        .selected_call_trace
                        .as_ref()
                        .and_then(|holder| holder.primitive.as_ref())
                    {
                        let result_roots = match primitive.result.as_ref() {
                            Some(
                                SelectedCallTraceSource::Building(_)
                                | SelectedCallTraceSource::AwaitingDetach(_),
                            ) => 1,
                            Some(SelectedCallTraceSource::Detaching(detach)) => detach.root_count(),
                            Some(SelectedCallTraceSource::Ready(_)) | None => 0,
                        };
                        counts[InterpreterExecutionRootRole::ResidentCallTraceSource as usize] =
                            counts[InterpreterExecutionRootRole::ResidentCallTraceSource as usize]
                                .checked_add(primitive.arguments.len())
                                .and_then(|count| count.checked_add(result_roots))
                                .expect("retained call primitive root geometry fits usize");
                    }
                    counts[InterpreterExecutionRootRole::ResidentMatchSpecTestSource as usize] =
                        self.selected_match_spec_test
                            .as_ref()
                            .map(SelectedMatchSpecOwner::holder)
                            .map_or(0, |holder| match &holder.stage {
                                SelectedMatchSpecStage::Detaching(detach) => detach.root_count(),
                                SelectedMatchSpecStage::Terminal {
                                    render:
                                        MatchSpecDiagnosticRender {
                                            phase: MatchSpecDiagnosticPhase::SourceWord(_),
                                            ..
                                        },
                                    ..
                                } => 1,
                                SelectedMatchSpecStage::Evaluating {
                                    primitive: Some(primitive),
                                    ..
                                } => primitive
                                    .arguments
                                    .len()
                                    .checked_add(match &primitive.result {
                                        Some(
                                            SelectedCallTraceSource::Building(_)
                                            | SelectedCallTraceSource::AwaitingDetach(_),
                                        ) => 1,
                                        Some(SelectedCallTraceSource::Detaching(detach)) => {
                                            detach.root_count()
                                        }
                                        Some(SelectedCallTraceSource::Ready(_)) | None => 0,
                                    })
                                    .expect("match-spec primitive root geometry fits usize"),
                                _ => 0,
                            });
                    counts[InterpreterExecutionRootRole::ResidentLexicalSemantic as usize] =
                        self.resident_lexical_semantic.root_count();
                    counts[InterpreterExecutionRootRole::ResidentNifInit as usize] = self
                        .resident_nif_init
                        .as_ref()
                        .map_or(Some(0), |holder| {
                            1usize.checked_add(match holder.stage.as_ref() {
                                Some(ResidentNifInitStage::Detaching(detach)) => {
                                    detach.root_count()
                                }
                                _ => 0,
                            })
                        })
                        .and_then(|count| {
                            count.checked_add(
                                self.resident_rustler_call
                                    .as_ref()
                                    .map_or(0, ResidentRustlerCallHolder::root_count),
                            )
                        })
                        .expect("resident NIF callback root count fits usize");
                    counts[InterpreterExecutionRootRole::ResidentCompletedReturn as usize] =
                        self.completed_return.as_ref().map_or(0, |holder| {
                            1 + holder.detach.as_ref().map_or(
                                0,
                                dreamvm_gc::ProcessOwnedTermCohortDetachSession::root_count,
                            )
                        });
                    counts[InterpreterExecutionRootRole::ResidentPortSource as usize] = self
                        .resident_port_source
                        .as_ref()
                        .and_then(|holder| holder.detach.as_ref())
                        .map_or(0, ResidentPortSourceStage::root_count);
                    counts[InterpreterExecutionRootRole::ResidentEts as usize] = self
                        .resident_ets
                        .iter()
                        .chain(
                            self.parked_resident_ets_folds
                                .iter()
                                .flat_map(ResidentEtsOwner::iter),
                        )
                        .map(|holder| {
                            holder
                                .insert_batch
                                .as_ref()
                                .map_or(0, selected_ets_insert::Batch::root_count)
                                + holder
                                    .source_detach
                                    .as_ref()
                                    .map_or(0, |(_, detach)| detach.root_count())
                                + holder
                                    .counter
                                    .as_ref()
                                    .map_or(0, ResidentEtsCounter::root_count)
                                + usize::from(holder.key_root.is_some())
                                + usize::from(holder.candidate_root.is_some())
                                + usize::from(holder.default_root.is_some())
                                + usize::from(holder.result_root.is_some())
                                + usize::from(holder.heir_data_root.is_some())
                                + usize::from(holder.fold_fun_root.is_some())
                                + usize::from(holder.fold_acc_root.is_some())
                        })
                        .try_fold(0usize, usize::checked_add)
                        .expect("resident ETS root count overflowed");
                    counts[InterpreterExecutionRootRole::ResidentWritableConstruction as usize] =
                        self.resident_writable_construction
                            .as_ref()
                            .map_or(0, |holder| holder.roots.len() + 1);
                    counts[InterpreterExecutionRootRole::ResidentPutRecord as usize] = self
                        .resident_put_record
                        .as_ref()
                        .map_or(0, |holder| holder.values.len());
                    counts[InterpreterExecutionRootRole::ResidentModuleInfo as usize] =
                        usize::from(self.resident_module_info.is_some());
                    counts[InterpreterExecutionRootRole::ResidentStatelessBif as usize] = self
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .map_or(0, |holder| {
                            holder
                                .arguments
                                .len()
                                .checked_add(1)
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .init_notification
                                            .as_ref()
                                            .and_then(|call| call.detach.as_ref())
                                            .map_or(0, |detach| detach.root_count()),
                                    )
                                })
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .exception
                                            .as_ref()
                                            .map_or(0, ResidentException::term_root_count),
                                    )
                                })
                                .and_then(|count| {
                                    count.checked_add(holder.once_terminal.as_ref().map_or(
                                        0,
                                        ResidentStatelessBifOnceTerminal::execution_root_count,
                                    ))
                                })
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .config_fd
                                            .as_ref()
                                            .map_or(0, |call| call.root_count()),
                                    )
                                })
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .code_atomic_load
                                            .as_ref()
                                            .map_or(0, |call| call.root_count()),
                                    )
                                })
                                .and_then(|count| {
                                    count.checked_add(
                                        holder
                                            .remote_flag
                                            .as_ref()
                                            .map_or(0, |call| call[0].root_count()),
                                    )
                                })
                                .expect("stateless BIF root count overflowed")
                        });
                }
            }
            InterpreterExecutionRootLifecycle::Hibernate0
            | InterpreterExecutionRootLifecycle::Hibernate3 { .. } => {
                assert!(
                    self.exception.is_none(),
                    "hibernate root scope excludes an in-flight exception"
                );
                assert!(
                    self.yielding_bif.is_none(),
                    "hibernate root scope excludes yielding native work"
                );
                assert!(
                    self.pending_module_activation_retry.is_none(),
                    "hibernate root scope excludes module-activation retry state"
                );
                assert!(
                    self.resident_operand.is_none(),
                    "hibernate root scope excludes operand materialization"
                );
                assert!(
                    self.resident_get_map_elements.is_none(),
                    "hibernate root scope excludes GetMapElements settlement"
                );
                assert!(
                    self.resident_map_update.is_none(),
                    "hibernate root scope excludes map-update settlement"
                );
                assert!(
                    self.resident_persistent_term.is_none(),
                    "hibernate root scope excludes persistent-term settlement"
                );
                assert!(
                    self.selected_trace_pattern_compile.is_none(),
                    "hibernate root scope excludes trace-pattern source settlement"
                );
                assert!(
                    self.resident_lexical_semantic.identity.is_none()
                        && self.resident_lexical_semantic.roots.is_empty()
                        && self.resident_lexical_semantic.semantics.is_clear(),
                    "hibernate root scope excludes lexical semantic settlement"
                );
                assert!(
                    self.resident_nif_init.is_none(),
                    "hibernate root scope excludes NIF-init settlement"
                );
                assert!(
                    self.resident_ets.is_none() && self.parked_resident_ets_folds.is_empty(),
                    "hibernate root scope excludes ETS settlement"
                );
                assert!(
                    self.resident_writable_construction.is_none(),
                    "hibernate root scope excludes writable construction"
                );
                assert!(
                    self.resident_module_info.is_none(),
                    "hibernate root scope excludes module-info materialization"
                );
                assert!(
                    self.gates.resident_stateless_bif().is_none(),
                    "hibernate root scope excludes stateless BIF dispatch"
                );
                assert!(
                    self.parked_direct_process_bif_trap.is_none(),
                    "hibernate root scope excludes a parked direct process BIF trap"
                );
            }
        }

        match lifecycle {
            InterpreterExecutionRootLifecycle::Running { .. }
            | InterpreterExecutionRootLifecycle::Hibernate0 => {
                let pending = self
                    .pending_dynamic_apply_outer
                    .iter()
                    .map(|outer| outer.arity)
                    .try_fold(
                        usize::from(self.pending_callable_admission_root.is_some()),
                        usize::checked_add,
                    )
                    .and_then(|count| {
                        count.checked_add(usize::from(
                            self.pending_dynamic_apply_ready_result.is_some(),
                        ))
                    })
                    .expect("dynamic apply root count fits usize");
                counts[InterpreterExecutionRootRole::PendingApply as usize] = pending;
                counts[InterpreterExecutionRootRole::ModuleActivationRetry as usize] =
                    self.pending_module_activation_retry_root_count();
            }
            InterpreterExecutionRootLifecycle::Hibernate3 { .. } => {
                assert!(
                    self.pending_callable_admission_root.is_none(),
                    "hibernate/3 root scope excludes callable-admission roots"
                );
                assert!(
                    self.pending_dynamic_apply_outer.is_empty(),
                    "hibernate/3 root scope excludes dynamic apply inputs"
                );
                assert!(self.pending_dynamic_apply_ready_result.is_none());
                assert!(
                    self.pending_module_activation_retry.is_none(),
                    "hibernate/3 root scope excludes module-activation retry state"
                );
            }
        }
        InterpreterExecutionRootCounts { counts }
    }

    /// Complete register and stack extents retained while a native trap waits.
    #[doc(hidden)]
    #[must_use]
    pub fn suspended_execution_root_extents(&self) -> (usize, usize) {
        (self.x_regs.len(), self.y_stack.len())
    }

    /// Retire latent Y-register storage beyond an already validated root extent.
    ///
    /// The scheduler computes `extent` from this interpreter's current frame
    /// and catch state, then invokes this only after collection has rewritten
    /// every retained slot. Keeping the storage mutation here preserves the
    /// private register-bank boundary.
    #[doc(hidden)]
    pub fn truncate_suspended_y_roots(&mut self, extent: usize) {
        assert!(
            extent >= self.y_top,
            "a suspended Y-root truncation cannot discard the active frame"
        );
        self.y_stack.truncate(extent);
    }

    /// Exact initialized Y-frame extent retained by the current instruction.
    #[doc(hidden)]
    #[must_use]
    pub fn initialized_y_root_extent(&self) -> usize {
        self.y_top
    }

    /// Replace one failed resident transaction with its defined exception.
    ///
    /// The scheduler calls this only after the unpublished transaction has
    /// failed or its exact abort rejected a stale request. Every private
    /// request holder is retired before the replacement becomes visible, so a
    /// same-IP retry cannot rediscover an abandoned recipe. An exception that
    /// was being unwound is replaced as part of the same terminal rather than
    /// leaving two competing exception authorities.
    #[doc(hidden)]
    pub fn finish_resident_transaction_failure(&mut self, exception: ResidentException) {
        self.pending_dynamic_apply_outer.clear();
        self.pending_dynamic_apply_replay = false;
        self.pending_dynamic_apply_ready_result = None;
        self.pending_resident_exception_materialization = None;
        self.pending_resident_exception_unwind = None;
        if let Some(holder) = self.resident_map_update.take() {
            let restored = holder
                .roots
                .get(holder.destination_root_ordinal)
                .copied()
                .expect("a resident map-update holder retains its destination snapshot");
            *self.prepared_operand_destination_slot(holder.dst) = restored;
        }
        self.resident_module_info = None;
        self.resident_introspect_source = None;
        self.withdraw_resident_init_notification();
        self.clear_resident_stateless_bif();
        self.parked_direct_process_bif_trap = None;
        contain_inline_owned_drop(self.pending_process_bif_completion.take());
        contain_inline_owned_drop(self.resident_rustler_call.take());
        self.resident_lexical_semantic.clear();
        self.cancel_current_ets_holder();
        contain_inline_owned_drop(self.completed_return.take());
        contain_inline_owned_drop(self.resident_port_source.take());
        contain_inline_owned_drop(self.parked_port_request.take());
        self.cancel_ets_holders_from(0);
        self.clear_selected_trace_pattern_compile();
        self.exception = Some(exception);
    }

    /// Decrement the reduction counter by `cost`.
    ///
    /// Called by `#[bif]`-generated wrappers after scaling the raw BIF
    /// cost by `P::COST_MULTIPLIER_NUMERATOR / P::COST_MULTIPLIER_DENOMINATOR`.
    /// Uses saturating subtraction so that `fcalls` stays within `i32` range
    /// even under extreme BIF costs; the scheduler integration detects
    /// `fcalls <= 0` via `P::YieldStrategy::should_yield`.
    pub fn charge_reductions(&mut self, cost: u32) {
        let cost = cost.min(i32::MAX as u32) as i32;
        self.fcalls = self.fcalls.saturating_sub(cost);
    }

    fn charge_raw_reductions(&mut self, raw: u32) {
        let scaled = raw
            .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
            .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0);
        self.charge_reductions(scaled);
    }

    /// Begin the original scheduler's next reduction slot.
    #[doc(hidden)]
    pub fn reset_slot_reductions(&mut self) {
        self.fcalls = P::SLOT_BUDGET;
        self.virtual_reduction_adjustment = 0;
    }

    /// Completed ordinary work in the running slot, excluding virtual work.
    #[doc(hidden)]
    pub fn current_slot_reductions(&self) -> u64 {
        i64::from(P::SLOT_BUDGET)
            .saturating_sub(i64::from(self.fcalls))
            .saturating_sub(self.virtual_reduction_adjustment)
            .max(0) as u64
    }

    fn charge_virtual_reductions(&mut self, raw: u32) {
        let scaled = raw
            .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
            .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0)
            .min(i32::MAX as u32) as i32;
        if scaled == 0 {
            return;
        }
        let before = self.fcalls;
        // DREAM keeps a normalized positive budget even while save_calls is
        // enabled. OTP's saved-calls -CONTEXT_REDS floor is therefore zero in
        // this representation (bif.h::ERTS_VBUMP_REDS).
        self.fcalls = self.fcalls.saturating_sub(scaled).max(0);
        // Preserve the original visible ordinary-work receipt even if that
        // work had already overshot before this virtual operation clamps it.
        self.virtual_reduction_adjustment = self
            .virtual_reduction_adjustment
            .saturating_add(i64::from(before) - i64::from(self.fcalls));
    }

    /// Align remaining slot reductions with OTP's `ERTS_VBUMP_LEAVE_REDS_INTERNAL`.
    ///
    /// Leaves at most `leave_reds` reductions remaining in the current slot,
    /// absorbing the difference into virtual reduction adjustment so public
    /// reductions are unaffected.
    #[doc(hidden)]
    pub fn bump_leave_reductions(&mut self, leave_reds: i32) {
        if self.fcalls > leave_reds {
            let before = self.fcalls;
            self.fcalls = leave_reds;
            self.virtual_reduction_adjustment = self
                .virtual_reduction_adjustment
                .saturating_add(i64::from(before) - i64::from(self.fcalls));
        }
    }

    /// Charge a selected stateless BIF's pre-evaluated raw cost.
    #[doc(hidden)]
    pub fn charge_resident_stateless_bif_cost(&mut self, raw: u32) {
        self.charge_raw_reductions(raw);
    }

    /// Charge one bounded selected persistent-term scan slice.
    #[doc(hidden)]
    pub fn charge_persistent_term_work(&mut self, work: usize) {
        self.charge_raw_reductions(u32::try_from(work).unwrap_or(u32::MAX));
    }
}

fn selected_application_env_value(
    registry: &ResidentEtsRegistry,
    caller: &Pid,
    app: &'static str,
    key: &'static str,
) -> Option<erly_etf::Term> {
    let mut query = registry
        .begin_ac_tab_host_query(
            caller,
            ResidentAcTabHostKey::Environment {
                application: erly_symbols::Atom::known(app),
                key: erly_symbols::Atom::known(key),
            },
        )
        .ok()??;
    loop {
        match query.advance().ok()? {
            ResidentAcTabHostQueryStep::Pending => {}
            ResidentAcTabHostQueryStep::Found { value } => {
                return value.and_then(|value| dreamvm_etf::owned_to_etf(value).ok());
            }
            ResidentAcTabHostQueryStep::Missing => return None,
        }
    }
}

const MODULE_DISPATCH_SHARD_COUNT: usize = 64;

type ModuleDispatchBucket = triomphe::Arc<HashMap<AtomIndex, Arc<ActivatedExecutionModule>>>;

/// A fallible module-dispatch snapshot preparation failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum ModuleDispatchTableError {
    /// The required module bucket capacity overflowed.
    #[error("module dispatch bucket capacity overflowed")]
    CapacityOverflow,
    /// A module bucket allocation could not be reserved or constructed.
    #[error("module dispatch bucket allocation failed")]
    Allocation,
}

/// One immutable module-dispatch snapshot with shared module-keyed buckets.
///
/// Scheduler publications replace only buckets that contain changed module
/// keys. Readers keep the snapshot root they acquired, and unchanged buckets
/// remain shared with it.
#[doc(hidden)]
#[derive(Clone)]
pub struct ModuleDispatchTable {
    buckets: [Option<ModuleDispatchBucket>; MODULE_DISPATCH_SHARD_COUNT],
    len: usize,
}

impl Default for ModuleDispatchTable {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| None),
            len: 0,
        }
    }
}

impl ModuleDispatchTable {
    /// Look up one exact module key.
    #[doc(hidden)]
    pub fn get(&self, module: &AtomIndex) -> Option<&Arc<ActivatedExecutionModule>> {
        self.buckets[dispatch_shard(module)].as_deref()?.get(module)
    }

    /// Whether this snapshot contains one exact module key.
    #[doc(hidden)]
    pub fn contains_key(&self, module: &AtomIndex) -> bool {
        self.get(module).is_some()
    }

    /// Number of module keys in this snapshot.
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether this snapshot has no module keys.
    #[doc(hidden)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Iterate over all activated owners in this snapshot.
    #[doc(hidden)]
    pub fn values(&self) -> impl Iterator<Item = &Arc<ActivatedExecutionModule>> {
        self.buckets
            .iter()
            .filter_map(Option::as_deref)
            .flat_map(|bucket| bucket.values())
    }

    /// Prepare a successor that replaces or adds these module keys.
    ///
    /// The changed standard-library maps and their shared bucket roots are
    /// allocated fallibly. The caller publishes the returned table only after
    /// every other part of its composite successor is ready.
    ///
    /// # Errors
    /// Returns [`ModuleDispatchTableError::CapacityOverflow`] if a bucket
    /// capacity cannot be represented, or [`ModuleDispatchTableError::Allocation`]
    /// if a bucket allocation is refused.
    #[doc(hidden)]
    pub fn try_insert_modules(
        &self,
        additions: &[(AtomIndex, Arc<ActivatedExecutionModule>)],
    ) -> Result<Self, ModuleDispatchTableError> {
        let mut changed = [false; MODULE_DISPATCH_SHARD_COUNT];
        let mut addition_counts = [0usize; MODULE_DISPATCH_SHARD_COUNT];
        for (module, _) in additions {
            let shard = dispatch_shard(module);
            changed[shard] = true;
            addition_counts[shard] = addition_counts[shard]
                .checked_add(1)
                .ok_or(ModuleDispatchTableError::CapacityOverflow)?;
        }

        let mut staged: [Option<HashMap<AtomIndex, Arc<ActivatedExecutionModule>>>;
            MODULE_DISPATCH_SHARD_COUNT] = std::array::from_fn(|_| None);
        for shard in 0..MODULE_DISPATCH_SHARD_COUNT {
            if !changed[shard] {
                continue;
            }
            let current = self.buckets[shard].as_deref();
            let capacity = current
                .map_or(0, HashMap::len)
                .checked_add(addition_counts[shard])
                .ok_or(ModuleDispatchTableError::CapacityOverflow)?;
            let mut bucket = HashMap::new();
            bucket
                .try_reserve(capacity)
                .map_err(|_| ModuleDispatchTableError::Allocation)?;
            if let Some(current) = current {
                bucket.extend(
                    current
                        .iter()
                        .map(|(module, owner)| (module.clone(), Arc::clone(owner))),
                );
            }
            staged[shard] = Some(bucket);
        }

        let mut next_len = self.len;
        for (module, owner) in additions {
            let shard = dispatch_shard(module);
            let bucket = staged[shard].as_mut().expect("staged bucket initialized");
            if bucket.insert(module.clone(), Arc::clone(owner)).is_none() {
                next_len = next_len
                    .checked_add(1)
                    .ok_or(ModuleDispatchTableError::CapacityOverflow)?;
            }
        }

        let mut next_buckets: [Option<ModuleDispatchBucket>; MODULE_DISPATCH_SHARD_COUNT] =
            std::array::from_fn(|_| None);
        for shard in 0..MODULE_DISPATCH_SHARD_COUNT {
            if let Some(bucket) = staged[shard].take() {
                next_buckets[shard] = Some(
                    triomphe::Arc::try_new(bucket)
                        .map_err(|_| ModuleDispatchTableError::Allocation)?,
                );
            } else {
                next_buckets[shard] = self.buckets[shard].clone();
            }
        }

        Ok(Self {
            buckets: next_buckets,
            len: next_len,
        })
    }

    /// Build the removal successor used after CodeServer has committed a
    /// delete. This keeps the existing infallible delete contract.
    #[doc(hidden)]
    pub fn without_module(&self, module: &AtomIndex) -> Self {
        let shard = dispatch_shard(module);
        let Some(current) = self.buckets[shard].as_deref() else {
            return self.clone();
        };
        let mut bucket = (*current).clone();
        if bucket.remove(module).is_none() {
            return self.clone();
        }
        let mut next_buckets: [Option<ModuleDispatchBucket>; MODULE_DISPATCH_SHARD_COUNT] =
            std::array::from_fn(|s| {
                if s == shard {
                    None
                } else {
                    self.buckets[s].clone()
                }
            });
        if !bucket.is_empty() {
            next_buckets[shard] = Some(triomphe::Arc::new(bucket));
        }
        Self {
            buckets: next_buckets,
            len: self.len - 1,
        }
    }
}

fn dispatch_shard(module: &AtomIndex) -> usize {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    module.hash(&mut hasher);
    hasher.finish() as usize & (MODULE_DISPATCH_SHARD_COUNT - 1)
}

/// VM-owned monotonic code-load epoch.
///
/// Bumped -- RELEASE-ordered, AFTER the new code is installed -- by the
/// scheduler-side module registry's composite publication and delete removal.
///
/// Readers observe the new epoch with Acquire ordering after publication.
#[derive(Debug, Default)]
pub struct CodeLoadEpoch(Arc<std::sync::atomic::AtomicU64>);

impl CodeLoadEpoch {
    /// Construct a fresh epoch for one VM or standalone interpreter context.
    pub fn new() -> Self {
        Self::default()
    }

    /// Read the current generation with Acquire ordering.
    #[inline]
    pub fn load(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Advance the generation after installing a new dispatch-table snapshot.
    #[inline]
    pub fn bump(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Borrow the original epoch atomic for one scoped native invocation.
    #[inline]
    pub fn as_atomic(&self) -> &std::sync::atomic::AtomicU64 {
        &self.0
    }

    /// The shared counter itself, for the code server that advances it from
    /// inside its own lock on every change to what a module name resolves to.
    #[inline]
    pub fn shared_atomic(&self) -> Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.0)
    }

    /// Address used by generated `CallExt` guards.
    ///
    /// Generated code may embed this address only while its cache retains the
    /// owning `Arc<CodeLoadEpoch>`.
    #[inline]
    pub fn atomic_addr(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
}

/// The MFA a direct external call names, with its atoms already fetched.
struct DirectCallTarget<'a> {
    dest: &'a ExtFunc,
    module: &'a AtomIndex,
    function: &'a AtomIndex,
}

/// Exact generation outcome for one ordinary direct-MFA user-module call.
///
/// A live code server is the sole name-based authority: its current generation
/// either owns the export, owns the missing-export terminal, or is absent. The
/// process module table is consulted only by registry-free compatibility paths.
enum DirectMfaTargetResolution {
    CurrentExport {
        owner: ExecutionModuleOwner,
        entry_ip: usize,
    },
    CurrentMissingExport {
        owner: ExecutionModuleOwner,
    },
    Absent,
}

/// Resolve one runtime-selected MFA against the VM's exact current code.
///
/// A live code server is authoritative even when the process's dispatch-table
/// snapshot predates activation, replacement, or deletion. Registry-free
/// compatibility paths retain the exact running owner for a same-module
/// target and otherwise consult their immutable module-table snapshot.
fn resolve_dynamic_mfa_target(
    running_owner: &ExecutionModuleOwner,
    module_table: Option<&Arc<ModuleDispatchTable>>,
    code_server: Option<&Mutex<dreamvm_code_server::CodeServer>>,
    target_module: &AtomIndex,
    target_function: &AtomIndex,
    arity: u32,
) -> DirectMfaTargetResolution {
    let owner = if let Some(server) = code_server {
        let current = server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(target_module.atom());
        let Some(current) = current else {
            return DirectMfaTargetResolution::Absent;
        };
        ExecutionModuleOwner::callable(current)
    } else if running_owner.module().module_name() == target_module.atom() {
        running_owner.shared_execution_handle()
    } else {
        let Some(module) = module_table.and_then(|table| table.get(target_module)) else {
            return DirectMfaTargetResolution::Absent;
        };
        ExecutionModuleOwner::activated(Arc::clone(module))
    };

    match owner
        .module()
        .resolve_exported_function(target_function.atom(), arity)
    {
        Some(entry_ip) => DirectMfaTargetResolution::CurrentExport { owner, entry_ip },
        None => DirectMfaTargetResolution::CurrentMissingExport { owner },
    }
}

fn resolve_direct_mfa_target(
    caller_module: &ActiveExecutionModule,
    caller_ip: usize,
    module_table: Option<&Arc<ModuleDispatchTable>>,
    code_load_epoch: &CodeLoadEpoch,
    code_server: Option<&Mutex<dreamvm_code_server::CodeServer>>,
    target: DirectCallTarget<'_>,
) -> DirectMfaTargetResolution {
    let DirectCallTarget {
        dest,
        module: target_module,
        function: target_function,
    } = target;
    if let Some(server) = code_server {
        // Read the epoch before taking the lock. A change that lands after this
        // read can only make what is stored below look older than it is, so a
        // later call misses and resolves again.
        let epoch = code_load_epoch.load();
        let caller = caller_module.owner().activated_module();
        if let Some((callable, entry_ip)) = caller.cached_remote_target(caller_ip, epoch) {
            return DirectMfaTargetResolution::CurrentExport {
                owner: ExecutionModuleOwner::callable(callable),
                entry_ip,
            };
        }
        let (current, epoch_is_servers) = {
            let server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The cache is only as good as the epoch's tie to the server. A
            // server that advances some other counter is resolved every time.
            let tied =
                Arc::as_ptr(server.callable_epoch()) as usize == code_load_epoch.atomic_addr();
            (server.admit_current_module(target_module.atom()), tied)
        };
        return match current {
            Some(callable) => {
                match callable
                    .module()
                    .module()
                    .resolve_exported_function(target_function.atom(), dest.arity)
                {
                    Some(entry_ip) => {
                        if epoch_is_servers {
                            caller.cache_remote_target(caller_ip, epoch, &callable, entry_ip);
                        }
                        DirectMfaTargetResolution::CurrentExport {
                            owner: ExecutionModuleOwner::callable(callable),
                            entry_ip,
                        }
                    }
                    None => DirectMfaTargetResolution::CurrentMissingExport {
                        owner: ExecutionModuleOwner::callable(callable),
                    },
                }
            }
            None => DirectMfaTargetResolution::Absent,
        };
    }

    let Some(module) = module_table.and_then(|table| table.get(target_module)) else {
        return DirectMfaTargetResolution::Absent;
    };
    let owner = ExecutionModuleOwner::activated(Arc::clone(module));
    match module
        .module()
        .resolve_exported_function(target_function.atom(), dest.arity)
    {
        Some(entry_ip) => DirectMfaTargetResolution::CurrentExport { owner, entry_ip },
        None => DirectMfaTargetResolution::CurrentMissingExport { owner },
    }
}

/// Whether `m` is sticky in OTP's sense: `module_loaded(M) andalso flagged`.
///
/// OTP's `code_server.erl::is_sticky/2` AND-s the per-module sticky flag with
/// the global `module_loaded` predicate. DREAM's registry-level
/// [`CodeServer::is_sticky`] only sees the code-server `curr` slot, which misses
/// preloaded / auto-loaded stdlib modules (`lists`, ...) that are callable via
/// the interpreter's flat dispatch `module_table` yet were never registered in
/// `curr`. This helper reproduces the wider `module_loaded/1` union (module_table
/// OR code-server current) AND-ed with the registry's flag-only
/// [`CodeServer::is_flagged_sticky`], so `code:is_sticky/1` and the sticky
/// load-path guards agree with OTP for those modules too.
fn module_is_sticky(ctx: &ProcessBifCtx<'_>, m: &erly_symbols::Atom) -> bool {
    let flagged = ctx
        .code_server
        .as_deref()
        .map(|mu| mu.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
        .as_deref()
        .is_some_and(|server| server.is_flagged_sticky(m));
    if !flagged {
        return false;
    }
    // module_loaded/1 union: dispatch module_table OR code-server current.
    let in_module_table = ctx.module_table.as_ref().is_some_and(|mt| {
        ctx.atom_table
            .intern(m.as_str())
            .is_ok_and(|idx| mt.contains_key(&idx))
    });
    let in_code_server = ctx
        .code_server
        .as_deref()
        .map(|mu| mu.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
        .as_deref()
        .is_some_and(|server| server.is_loaded(m));
    in_module_table || in_code_server
}

/// Which callable generation a local closure dispatches into.
///
/// DREAM resolves the closure's logical ErlFunEntry identity against current
/// first. This deliberately makes an identical-byte reload current even when
/// old has the same identity. Old is consulted only when a distinct current
/// generation does not own the fun. This models OTP's code-indexed fun-entry
/// dispatch without inventing a hidden creator serial. Purge closes that old
/// entry before process-code scanning. `call_fun` then splits an unavailable
/// entry into `badfun` when current code exists and `undefined_lambda/3` when
/// no current generation exists (`erts/emulator/beam/beam_common.c`).
#[derive(Debug)]
pub(crate) enum LocalFunGeneration {
    /// The matching current or old generation admitted this invocation. The
    /// lease proves that admission and remains with the activation or its
    /// resumable continuation.
    Callable(ExecutionModuleOwner),
    /// The matching old generation is closed while purge scanning runs.
    Pending(dreamvm_code_server::CallableGenerationRetry),
    /// No callable generation defines the fun, but some generation of its
    /// module is current: OTP's `beam_unloaded_fun` + `modp->curr.code_hdr !=
    /// NULL` arm, which raises `badfun`.
    Unloaded,
    /// No generation of the module is loaded: OTP's `beam_unloaded_fun` +
    /// no-current-code arm, which autoloads through
    /// `error_handler:undefined_lambda/3` and raises `undef` when that fails.
    NoModule,
}

#[derive(Clone)]
struct SelectedFunDispatchMetadata {
    module: AtomIndex,
    function: AtomIndex,
    arity: u32,
    fun_label: u32,
    index: u32,
    new_uniq: Option<[u8; 16]>,
    kind: dreamvm_term::FunKind,
    environment_len: usize,
}

impl From<RegionSetFunMetadata> for SelectedFunDispatchMetadata {
    fn from(metadata: RegionSetFunMetadata) -> Self {
        let arity = metadata.arity();
        let fun_label = metadata.fun_label();
        let index = metadata.index();
        let new_uniq = metadata.new_uniq().copied();
        let kind = metadata.kind();
        let environment_len = metadata.environment_len();
        let (module, function) = metadata.into_names();
        Self {
            module,
            function,
            arity,
            fun_label,
            index,
            new_uniq,
            kind,
            environment_len,
        }
    }
}

/// Observe the installed local-fun name without acquiring callable authority.
///
/// OTP's `erl_fun.c::erts_get_fun_mfa` follows the active fun entry address.
/// Purge preparation withdraws that address before execution leases retire.
fn selected_local_fun_info_name(
    metadata: &RegionSetFunMetadata,
    code_server: Option<&Mutex<dreamvm_code_server::CodeServer>>,
) -> Option<erly_symbols::Atom> {
    let digest = metadata.new_uniq().copied()?;
    let server = code_server?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = server.entry(metadata.module().atom())?;
    let resolve = |module: &ActivatedExecutionModule| {
        let resolution =
            module
                .module()
                .resolve_wire_lambda(metadata.index(), metadata.arity(), digest)?;
        module
            .atom(resolution.function)
            .map(|name| name.atom().clone())
    };
    if let Some(name) = entry.current_module().and_then(resolve) {
        return Some(name);
    }
    let old = server.callable_generation_snapshot(
        metadata.module().atom(),
        dreamvm_code_server::ModuleGeneration::Old,
    )?;
    if old.lifecycle != dreamvm_code_server::CallableGenerationLifecycle::Old {
        return None;
    }
    entry.old_module().and_then(resolve)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectedApplyListShape {
    Proper(usize),
    Badarg,
    SystemLimit,
}

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
fn classify_selected_apply_list(
    terms: &dreamvm_process::ProcessTermContext<'_>,
    list: ExecutionWord,
    element_limit: usize,
) -> Result<SelectedApplyListShape, InterpError> {
    let visit = with_selected_resident_term(terms, list, |list| {
        list.visit_list(element_limit, |_| true).map_err(|_| ())
    })
    .map_err(|_| InterpError::MalformedLexicalOperand)?;
    Ok(match visit {
        RegionSetListVisit::Proper { elements } => SelectedApplyListShape::Proper(elements),
        RegionSetListVisit::Limit { .. } => SelectedApplyListShape::SystemLimit,
        RegionSetListVisit::Improper { .. }
        | RegionSetListVisit::Cycle { .. }
        | RegionSetListVisit::Stopped { .. } => SelectedApplyListShape::Badarg,
    })
}

fn resolve_selected_wire_local_fun(
    mut metadata: SelectedFunDispatchMetadata,
    module: &ActivatedExecutionModule,
) -> Option<SelectedFunDispatchMetadata> {
    if metadata.fun_label != u32::MAX || metadata.kind != dreamvm_term::FunKind::Local {
        return Some(metadata);
    }
    let resolution = metadata.new_uniq.as_ref().and_then(|digest| {
        module
            .module()
            .resolve_wire_lambda(metadata.index, metadata.arity, *digest)
    })?;
    metadata.function = module
        .atom(resolution.function)
        .expect("a resolved local fun name was activated with its module")
        .clone();
    metadata.fun_label = resolution.fun_label;
    Some(metadata)
}

fn acquire_selected_local_fun_generation(
    metadata: &SelectedFunDispatchMetadata,
    code_server: Option<&Mutex<dreamvm_code_server::CodeServer>>,
) -> LocalFunGeneration {
    let Some(server) = code_server else {
        return LocalFunGeneration::Unloaded;
    };
    let guard = server
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.admit_local_fun_identity(metadata.module.atom(), metadata.new_uniq.as_ref()) {
        CallableGenerationAdmission::Callable(lease) => {
            LocalFunGeneration::Callable(ExecutionModuleOwner::callable(lease))
        }
        CallableGenerationAdmission::Pending(retry) => LocalFunGeneration::Pending(retry),
        CallableGenerationAdmission::Unloaded => LocalFunGeneration::Unloaded,
        CallableGenerationAdmission::NoModule => LocalFunGeneration::NoModule,
    }
}

/// Admit one external `fun M:F/A` invocation into the module's latest current
/// generation.
///
/// An external fun always calls the latest code for its module
/// (`erts/preloaded/src/erlang.erl`'s `fun_info/1` documentation; OTP resolves
/// it through the export entry, which the loader repoints on every load). The
/// code server admits its exact current record. A missing code server fails
/// closed; activated snapshots are never converted into execution authority.
///
/// `None` means no generation of the module is current, which leaves the
/// caller's existing autoload or `undef` handling in charge. A poisoned lock is
/// recovered: a panic under the guard must not fail every later call.
#[inline]
fn acquire_external_fun_generation(
    module: &AtomIndex,
    code_server: Option<&Mutex<dreamvm_code_server::CodeServer>>,
) -> Option<ExecutionModuleOwner> {
    let server = code_server?;
    let guard = server
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .admit_current_module(module.atom())
        .map(ExecutionModuleOwner::callable)
}

/// Owned loaded-resource state for one linked process-BIF invocation.
///
/// Resolution happens before the mutable call `Env` exists. The capability is
/// owned so the code-server lock and resident borrow can be released
/// before user native code runs.
struct LoadedResourceCallRoute {
    capability: dreamvm_resources::LoadedResourceCallCapability,
}

impl LoadedResourceCallRoute {
    fn new(
        interception: &'static dreamvm_code_server::nif_interception::ModuleNifInterception,
        resources: Arc<dreamvm_resources::NativeResourceSet>,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> Self {
        Self {
            capability: dreamvm_resources::LoadedResourceCallCapability::new(
                interception.module,
                resources,
                identity_domain,
            ),
        }
    }

    fn into_capability(self) -> dreamvm_resources::LoadedResourceCallCapability {
        self.capability
    }
}

/// Require both the exact Rustler module declaration and the native owner of
/// the selected process-BIF slot. A same-named BIF from another linked crate
/// must never borrow this generation's resource registrations.
fn linked_resource_call_owner(
    process_bif_table: &ProcessBifTable,
    idx: usize,
    module: &str,
) -> Option<&'static dreamvm_code_server::nif_interception::ModuleNifInterception> {
    let entry = process_bif_table.entry_view(idx)?;

    let expected_pole = dreamvm_bif_traits::BifCostPole::Process;

    if entry.pole != expected_pole
        || entry.module != module
        || entry.cost_metadata.authoring_surface
            != dreamvm_bif_traits::NativeAuthoringSurface::Rustler
    {
        return None;
    }
    let interception = dreamvm_code_server::nif_interception::module_interception(module)?;
    (entry.native_impl == interception.native_impl).then_some(interception)
}

/// Whether one exact process-BIF slot belongs to a native module whose BEAM
/// wrapper must complete its load transaction before native dispatch.
fn process_bif_target_requires_wrapper(
    process_bif_table: &ProcessBifTable,
    idx: usize,
    module: &str,
) -> bool {
    let Some(entry) = process_bif_table.entry_view(idx) else {
        return false;
    };
    if entry.module != module
        || entry.cost_metadata.authoring_surface
            != dreamvm_bif_traits::NativeAuthoringSurface::Rustler
    {
        return false;
    }
    dreamvm_code_server::nif_interception::module_interception(module)
        .is_some_and(|interception| entry.native_impl == interception.native_impl)
}

/// Resolve one exact pending/current/old `DreamModule` generation while the
/// code-server lock is held, then return only owned state.
fn exact_loaded_resource_call_route(
    process_bif_table: &ProcessBifTable,
    idx: usize,
    target: &ActivatedExecutionModule,
    ctx: &ProcessBifCtx<'_>,
) -> Option<LoadedResourceCallRoute> {
    let interception = linked_resource_call_owner(
        process_bif_table,
        idx,
        target.module().module_name().as_str(),
    )?;
    let identity_domain = ctx.services.identity_domain().clone();
    let resources = {
        let code_server = ctx.code_server.as_ref()?;
        let code_server = code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        code_server.module_nif_resources(target)?
    };
    Some(LoadedResourceCallRoute::new(
        interception,
        resources,
        identity_domain,
    ))
}

/// Resolve a cross-module call against the code server's current generation.
///
/// The module-table snapshot is deliberately not authoritative here: it may
/// lag a just-published replacement. The registry lock selects and clones the
/// current executable plus its exact resource set as one operation.
fn current_loaded_resource_call_route(
    process_bif_table: &ProcessBifTable,
    idx: usize,
    module: &str,
    ctx: &ProcessBifCtx<'_>,
) -> Option<LoadedResourceCallRoute> {
    let interception = linked_resource_call_owner(process_bif_table, idx, module)?;
    let module_atom = ctx.atom_table.by_name(interception.module)?;
    let identity_domain = ctx.services.identity_domain().clone();
    let resources = {
        let code_server = ctx.code_server.as_ref()?;
        let code_server = code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = code_server.current_module(module_atom.atom())?;
        code_server.module_nif_resources(target)?
    };
    Some(LoadedResourceCallRoute::new(
        interception,
        resources,
        identity_domain,
    ))
}

// ---------------------------------------------------------------------------
// Dispatcher<P>
// ---------------------------------------------------------------------------

/// Per-slot bytecode dispatcher, generic over [`SchedulingPolicy`].
///
/// Holds the mutable execution context for one scheduler slot so the giant
/// opcode match can live in [`dispatch_instr`] without threading every field
/// as a function argument. The public surface (`new` / `with_preemptible` /
/// `run`) is the stable API the scheduler and tests see.
///
/// [`dispatch_instr`]: Dispatcher::dispatch_instr
/// The dispatch-site policy used by [`Dispatcher::dispatch_resolved_mfa`].
///
/// Every MFA-resolving opcode -- the direct `CallExt` / `CallExtOnly` pair AND
/// the dynamic `Apply` / `ApplyLast` / `CallFun` / `erlang:apply/{2,3}` sites --
/// funnels its intercept-chain + BIF/process-BIF/HO-table/runtime-BIF tail
/// through the one shared method. The site carries the only two things that
/// vary across callers within that shared chain:
///
/// 1. `is_tail` -- the IP-advance policy (`ip += 1` for a non-tail call,
///    pop-the-frame `tail_return_step` for a tail call). Already threaded
///    through every `try_intercept_*` helper and `finish_intercept_value`.
/// 2. the exception-wrapping policy -- the *direct* sites raise a BIF/process-BIF
///    exception verbatim (the surrounding interpreted frame supplies the top
///    stack entry); the *dynamic apply* sites synthesise a `{M, F, Args}` top
///    frame, matching OTP's `EXF_ARGLIST` behaviour for the apply boundary.
///
/// The user-module / autoload "Fallback 3" tail is NOT part of the shared
/// method: each site keeps its own frame-management (push a `ReturnFrame` vs
/// tail-swap `cur_module`) verbatim and runs it on a `FallThrough` outcome.
/// The exact `erlang:node/1` Bif1 process route also uses [`Self::CallExt`]
/// because its fixed opcode has the same non-tail direct exception policy.
#[derive(Clone, Copy)]
enum DispatchSite {
    /// `call_ext`, or the exact `node/1` Bif1 route: non-tail direct call.
    CallExt,
    /// `call_ext_only` / `call_ext_last` -- tail direct call; verbatim.
    CallExtOnly,
    /// `Apply` opcode -- non-tail dynamic apply; `{M,F,Args}` top frame.
    Apply,
    /// `ApplyLast` opcode -- tail dynamic apply; `{M,F,Args}` top frame.
    ApplyLast,
    /// External-fun `call_fun` arm -- non-tail; `{M,F,Args}` top frame.
    CallFun,
    /// External-fun `call_fun_last` arm -- tail; `{M,F,Args}` top frame.
    CallFunLast,
    /// `erlang:apply/2` external-fun intercept -- carries `is_tail`; `{M,F,Args}`.
    Apply2 { is_tail: bool },
    /// `erlang:apply/3` intercept -- carries `is_tail`; `{M,F,Args}` top frame.
    Apply3 { is_tail: bool },
}

impl DispatchSite {
    /// Tail-call IP-advance policy for this site.
    fn is_tail(self) -> bool {
        match self {
            DispatchSite::CallExt | DispatchSite::Apply | DispatchSite::CallFun => false,
            DispatchSite::CallExtOnly | DispatchSite::ApplyLast | DispatchSite::CallFunLast => true,
            DispatchSite::Apply2 { is_tail } | DispatchSite::Apply3 { is_tail } => is_tail,
        }
    }

    fn is_direct(self) -> bool {
        matches!(self, DispatchSite::CallExt | DispatchSite::CallExtOnly)
    }

    /// Trace-event label for this site (matches the historical per-site labels).
    fn trace_label(self) -> &'static str {
        match self {
            DispatchSite::CallExt => "CallExt",
            DispatchSite::CallExtOnly => "CallExtOnly",
            DispatchSite::Apply => "Apply",
            DispatchSite::ApplyLast => "ApplyLast",
            DispatchSite::CallFun => "CallFun",
            DispatchSite::CallFunLast => "CallFunLast",
            DispatchSite::Apply2 { is_tail: false } => "ApplyFun",
            DispatchSite::Apply2 { is_tail: true } => "ApplyFunLast",
            DispatchSite::Apply3 { is_tail: false } => "CallExtApply3",
            DispatchSite::Apply3 { is_tail: true } => "CallExtOnlyApply3",
        }
    }
}

/// Lowered registry hints carried together through one MFA dispatch preflight.
struct MfaDispatchHints {
    static_bif: Option<BifRef>,
    process_bif: Option<u32>,
}

fn runtime_dispatch_requires_register_restore(step: &Result<DispatchStep, InterpError>) -> bool {
    if matches!(step, Err(InterpError::ModuleNotLoaded { .. })) {
        return true;
    }

    {
        matches!(
            step,
            Err(InterpError::ModuleInfoMaterializationRequested { .. })
        )
    }
}

/// Whether one selected dynamic-MFA dispatch will re-enter the unchanged
/// `apply/{2,3}` instruction after a same-instruction scheduler stage.
///
/// Every listed request either owns its expanded arguments in a process
/// holder or is source-free. Call-trace evaluation retains its target
/// identity, routes, and workspace. A selected map query owns its expanded
/// operands and result in the original map holder, so outer apply registers
/// must be restored before its same-IP terminal replay. Trace-pattern
/// compilation retains its
/// already detached source or compiled program, and an enable or disable
/// generation conflict reconstructs its source-free request after replay. A
/// runtime-debugger send retains its message roots and route in the resident
/// stateless holder.
///
/// Persistent-term and ETS settlements, lexical semantic workspace, root, and
/// service requests, trace semantic services, and the initial trace-pattern
/// source request are deliberately absent: their schedulers still borrow the
/// expanded X prefix until settlement. The original outer inputs instead
/// remain in the process-owned dynamic-apply frames and are restored at the
/// next slot entry.
fn selected_dynamic_mfa_requires_register_restore(
    step: &Result<DispatchStep, InterpError>,
) -> bool {
    runtime_dispatch_requires_register_restore(step)
        || matches!(
            step,
            Err(InterpError::ModuleActivationPending { .. }
                | InterpError::StatelessBifDispatchRequested { .. }
                | InterpError::StatelessBifSettlementReady { .. }
                | InterpError::GetMapElementsSettlementRequested { .. }
                | InterpError::CallablePurgePending { .. }
                | InterpError::SelectedCallTraceEmissionRequested { .. }
                | InterpError::RuntimeDebuggerSendRequested { .. })
        )
}

/// These same-IP services still consume the expanded target X prefix as their
/// source. Keep every enclosing dynamic apply frame in process-owned roots
/// until the scheduler settles or aborts the source transaction.
fn selected_dynamic_apply_retains_outer(step: &Result<DispatchStep, InterpError>) -> bool {
    matches!(
        step,
        Err(InterpError::ProcessBifSettlementReady
            | InterpError::PersistentTermSettlementRequested { .. }
            | InterpError::EtsSettlementRequested { .. }
            | InterpError::LexicalSemanticWorkspaceRequested { .. }
            | InterpError::LexicalSemanticRootRequested { .. }
            | InterpError::LexicalSemanticService { .. }
            | InterpError::SelectedTraceSemanticService { .. }
            | InterpError::SelectedTracePatternSourceRequested { .. })
    )
}

/// Outcome of [`Dispatcher::dispatch_resolved_mfa`].
///
/// `Handled` means the shared chain claimed the MFA (an intercept fired, or it
/// resolved to a BIF / process-BIF / HO-table / runtime-BIF / ETS BIF). The
/// inner `Result` is the dispatch step to return (or the error to propagate).
///
/// `FallThrough` means the MFA is none of those: the caller runs its own
/// user-module / autoload tail (which differs per site in frame management).
// Preserve the completed inline interpreter handoff without allocating a box.
#[allow(clippy::large_enum_variant)]
enum MfaDispatchOutcome {
    Handled(Result<DispatchStep, InterpError>),
    FallThrough,
}

/// Frame policy for an undefined-function handler entry.
#[derive(Clone, Copy)]
enum UndefinedFunctionEntryMode {
    Opcode { is_tail: bool },
}

impl UndefinedFunctionEntryMode {
    fn is_tail(self) -> bool {
        match self {
            Self::Opcode { is_tail } => is_tail,
        }
    }
}

/// One scheduler slot's worth of bytecode dispatch over a single process.
///
/// Borrows the running `ProcessImpl`, the current module, the BIF table, and
/// (when on-slot) the `ProcessBifCtx`, and drives the opcode trampoline. MFA
/// resolution for every external-call / apply / call_fun site funnels through
/// the shared `dispatch_resolved_mfa` choke-point.
pub struct Dispatcher<'a, 'ctx, P: SchedulingPolicy> {
    process: &'a mut ProcessImpl<P>,
    cur_module: ActiveExecutionModule,
    bif_table: &'a dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&'a mut ProcessBifCtx<'ctx>>,
    preemptible: bool,
    /// Source instructions already dispatched in this retained scheduler slot.
    /// Updated only at a selected native-entry handoff or callback.
    slot_steps: u32,
    #[cfg(test)]
    test_inline_stateless_bif_invocations: usize,
    #[cfg(test)]
    test_inline_stateless_bif_direct_completions: usize,
    /// RAII guard for the dispatch-trace pid thread-local. Dropped after
    /// every other field on `Dispatcher` -- struct fields drop in
    /// declaration order, so listing this last means it tears down last,
    /// restoring the prior trace-pid only after any side effects from
    /// trailing dispatcher state are done. The leading underscore tells
    /// the borrow checker we hold it solely for `Drop`.
    _trace_pid_guard: TracePidGuard,
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Preserve the current recording route until its original scheduling boundary.
    #[doc(hidden)]
    pub fn defer_saved_call_refresh(&mut self) {
        self.gates.set_saved_call_refresh_pending(true);
    }

    /// Release a deferred recording route at an actual execution handoff.
    #[doc(hidden)]
    pub fn release_saved_call_refresh(&mut self) -> bool {
        self.gates.take_saved_call_refresh_pending()
    }

    /// Synchronize the recording cache without treating Service as schedule-in.
    #[doc(hidden)]
    pub fn sync_saved_call_recording(&mut self, depth: Option<usize>) {
        if !self.gates.saved_call_refresh_pending() {
            self.save_calls_depth = depth;
        }
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Capture the original sending process stack before its event program runs.
    ///
    /// # Errors
    /// Returns an existing semantic-service retry on dump allocation refusal,
    /// or a semantic-service failure when no original dispatch module is retained.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "the original interpreter error retains its move-only request inline"
    )]
    pub fn selected_message_trace_dump(&self) -> Result<Vec<u8>, InterpError> {
        let owner =
            self.dispatch_module
                .as_ref()
                .ok_or(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.ip,
                    allocation_retry: false,
                })?;
        self.capture_selected_context(&owner.dispatch_borrow(), false)
            .map(|(_, dump)| dump)
    }

    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "context capture preserves the original inline interpreter error and request owner"
    )]
    fn capture_selected_context(
        &self,
        current: &ExecutionModuleDispatchBorrow,
        tail_call: bool,
    ) -> Result<(Option<(Atom, Atom, u32)>, Vec<u8>), InterpError> {
        if self.has_retained_native_callers() {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.ip,
                allocation_retry: false,
            });
        }
        let mfa = |module: &ExecutionModuleDispatchBorrow, ip| {
            module.function_at_ip(ip).map(|function| {
                (
                    module.atom(module.name).atom().clone(),
                    module.atom(function.name).atom().clone(),
                    function.arity,
                )
            })
        };
        let mut caller = if tail_call {
            None
        } else {
            mfa(current, self.ip)
        };
        let mut dump = Vec::new();
        let mut written = 0;
        let mut append = |written: &mut usize,
                          frame: Option<(Atom, Atom, u32)>|
         -> Result<(), InterpError> {
            if *written == dreamvm_error::DEFAULT_BACKTRACE_SIZE {
                return Ok(());
            }
            if let Some((module, function, arity)) = frame {
                let capacity = module
                    .as_str()
                    .len()
                    .checked_add(function.as_str().len())
                    .and_then(|length| length.checked_add(13))
                    .ok_or(SelectedCallTraceEmissionFailure::Publication)?;
                dump.try_reserve(capacity).map_err(|_| {
                    InterpError::SelectedTraceSemanticService {
                        resume_ip: self.ip,
                        allocation_retry: true,
                    }
                })?;
                use std::io::Write;
                writeln!(
                    &mut dump,
                    "{}:{}/{}",
                    module.as_str(),
                    function.as_str(),
                    arity
                )
                .map_err(|_| InterpError::SelectedTraceSemanticService {
                    resume_ip: self.ip,
                    allocation_retry: true,
                })?;
                *written += 1;
            }
            Ok(())
        };
        append(&mut written, mfa(current, self.ip))?;
        let mut active = None;
        for frame in self.call_stack.iter().rev() {
            if written >= dreamvm_error::DEFAULT_BACKTRACE_SIZE && (!tail_call || caller.is_some())
            {
                break;
            }
            if frame.return_ip == TAIL_TRACE_RETURN_SENTINEL
                || frame
                    .return_trace
                    .as_ref()
                    .is_some_and(|mark| mark.native_origin.is_some())
            {
                continue;
            }

            let (module, cp) = if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                // The root termination sentinel is not a BEAM continuation.
                // ETS callbacks retain their actual caller in the parked fold.
                let parent = frame.resident_ets_fold.and_then(|sentinel| {
                    self.parked_resident_ets_folds
                        .iter()
                        .rev()
                        .find(|holder| holder.generation == sentinel.generation)
                });
                let Some(parent) = parent else {
                    break;
                };
                (&parent.owner, parent.resume_ip.saturating_add(1))
            } else {
                let module = match &frame.return_module {
                    Some(owner) => {
                        active = Some(owner.dispatch_borrow());
                        active.as_ref().expect("a return owner was installed")
                    }
                    None => active.as_ref().unwrap_or(current),
                };
                (module, frame.return_ip)
            };
            let frame = mfa(module, cp);
            if tail_call && caller.is_none() {
                caller = frame.clone();
            }
            append(&mut written, frame)?;
            if written >= dreamvm_error::DEFAULT_BACKTRACE_SIZE && (!tail_call || caller.is_some())
            {
                break;
            }
        }
        Ok((caller, dump))
    }

    pub(crate) fn debugger_entry_pending(&self) -> bool {
        self.call_stack.last().is_some_and(|frame| {
            frame
                .debugger_saved_x
                .is_some_and(|bank| bank.entry_pending)
        }) || self
            .gates
            .selected_completed_call_trace_entry()
            .as_ref()
            .is_some_and(|entry| {
                entry.trace_frame_depth.is_some_and(|depth| {
                    depth + 1 == self.call_stack.len()
                        && depth > 0
                        && self.call_stack[depth - 1]
                            .debugger_saved_x
                            .is_some_and(|bank| bank.entry_pending)
                })
            })
    }
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    /// Create a new dispatcher for one scheduler slot.
    ///
    /// Performs the dispatch_loop prologue: restores `cur_module` from
    /// `process.dispatch_module` (resume after park) or clones the entry
    /// module (fresh entry), populates `process.module` / `bif_table` /
    /// `module_table`, and sets the dispatch-trace pid thread-local.
    ///
    /// # Panics
    ///
    /// Panics if a callable resume needs to seed `process.module` but its
    /// direct home module was not already installed.
    pub fn new(
        process: &'a mut ProcessImpl<P>,
        _module: &ActivatedExecutionModule,
        bif_table: &'a dreamvm_bif_erlang::BifTable,
        proc_ctx: Option<&'a mut ProcessBifCtx<'ctx>>,
    ) -> Self {
        let cur_module = ActiveExecutionModule::new(
            process
                .dispatch_module
                .take()
                .expect("an executable dispatcher is seeded with an activated module owner"),
        );
        assert!(
            process.module.is_some(),
            "an executable dispatcher retains its activated home module"
        );
        // Fallback for the single-call / test entry points (`run_function`,
        // `call_function`) that do NOT pre-seed `process.bif_table`: deep-clone
        // the table into a fresh `Arc` so recursive BIF re-entry has a table.
        //
        // The SCHEDULER hot path (`Scheduler::run_one`) pre-seeds
        // `process.bif_table` with a clone of its single shared
        // `Arc<BifTable>` (a refcount bump) BEFORE dispatch, so this deep clone
        // never runs per spawned process. The deep clone cost ~126 kB of heap
        // per process and was the dominant per-process RSS component before the
        // pre-seed landed. The measurement came from the retired predecessor
        // to `scripts/perf-process-density.py`; see docs/crates/dreamvm-interp.md.
        process
            .bif_table
            .get_or_insert_with(|| Arc::new(bif_table.clone()));
        if let Some(ctx) = proc_ctx.as_ref()
            && let Some(mt) = ctx.module_table.as_ref()
        {
            // Only bump the refcount when the process's cached pointer differs
            // from the scheduler's current snapshot. On steady-state slots the
            // Arc pointer is stable (modules load rarely), so this turns the
            // unconditional per-slot atomic increment into a pointer compare.
            if !process
                .module_table
                .as_ref()
                .is_some_and(|existing| Arc::ptr_eq(existing, mt))
            {
                process.module_table = Some(Arc::clone(mt));
            }
        }
        if let Some(ctx) = proc_ctx.as_ref() {
            if !process
                .code_load_epoch
                .as_ref()
                .is_some_and(|epoch| Arc::ptr_eq(epoch, &ctx.code_load_epoch))
            {
                process.code_load_epoch = Some(Arc::clone(&ctx.code_load_epoch));
            }
        } else if process.code_load_epoch.is_none() {
            process.code_load_epoch = Some(Arc::new(CodeLoadEpoch::new()));
        }

        let trace_pid_guard = TracePidGuard::install(process.pid.id() as u64);

        Self {
            process,
            cur_module,
            bif_table,
            proc_ctx,
            preemptible: true,
            slot_steps: 0,
            #[cfg(test)]
            test_inline_stateless_bif_invocations: 0,
            #[cfg(test)]
            test_inline_stateless_bif_direct_completions: 0,
            _trace_pid_guard: trace_pid_guard,
        }
    }

    /// Builder: set whether this slot is preemptible (reduction-boundary yield).
    ///
    /// Defaults to `true`. Pass `false` for the `run` / `call_function` /
    /// `apply_fun` recursive paths that must run to completion.
    pub fn with_preemptible(mut self, preemptible: bool) -> Self {
        self.preemptible = preemptible;
        self
    }

    /// Seed the exact source-step count carried by a resumed scheduler slot.
    ///
    /// This is used by the scheduler when a synchronous native boundary
    /// restores the same slot with a new Dispatcher. A fresh scheduler slot
    /// keeps the default zero count.
    #[doc(hidden)]
    pub fn with_slot_steps(mut self, steps: u32) -> Self {
        self.slot_steps = steps;
        self
    }

    /// Read the exact source-step count for a same-slot continuation.
    #[doc(hidden)]
    pub fn slot_steps(&self) -> u32 {
        self.slot_steps
    }

    fn selected_operand_class(&self, operand: &Operand) -> Result<LexicalTermClass, InterpError> {
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        if let Some(word) = resident_lexical_word(operand, self.process)? {
            return terms
                .owner_lexical_class(word)
                .map_err(|_| InterpError::MalformedLexicalOperand)?
                .map_err(|_| InterpError::MalformedLexicalOperand);
        }
        with_lexical_operand(
            operand,
            self.process,
            self.cur_module.activated_module(),
            terms,
            |term| {
                term.class()
                    .map_err(|_| InterpError::MalformedLexicalOperand)
            },
        )
    }

    fn selected_class_guard(
        &mut self,
        fail: &Label,
        operand: &Operand,
        passed: impl FnOnce(LexicalTermClass) -> bool,
    ) -> Result<DispatchStep, InterpError> {
        if passed(self.selected_operand_class(operand)?) {
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        } else {
            self.record_guard_fail(fail)
        }
    }

    /// Run the dispatch trampoline until the process halts, parks, or yields.
    ///
    /// **Slot-entry exception drain**: before executing any instruction, consume
    /// a pending `process.exception` (if present) and route it through the normal
    /// `raise_exception` path. This is the consumer that the scheduler's
    /// trap-resume path relies on: when a blocking I/O BIF's future resolves with
    /// `Err(exc)`, `resume_completed_traps` writes the exception onto
    /// `process.exception` and re-enqueues the process; the next slot's
    /// `run()` entry picks it up here.
    ///
    /// The `#[bif]`-generated pool wrappers call `BifProcess::set_exception` on
    /// the same field when the pool/JIT dispatch path is active; that path is not
    /// yet wired into the interpreter (BifTable still routes through the shim),
    /// but the slot-entry drain is already correct for it when it lands.
    ///
    /// # Errors
    ///
    /// [`InterpError`] doubles as this trampoline's control-flow signal
    /// channel, not only its error type; most variants are the scheduler's
    /// normal way to learn the process stopped executing for a
    /// non-completion reason, not a bug:
    ///
    /// - Scheduling / blocking signals the caller must act on:
    ///   `WaitingForMessage`, `WaitingForTimeout`, `AwaitingMailbox`,
    ///   `MailboxAwaitContinue`, `Yielded`, `DeferredMessageBuildYielded`,
    ///   `Hibernate`, `Trapped`, `ApplyFunRequested`,
    ///   and `HaltCalled`.
    /// - `Exception(exc)`: an Erlang exception propagated uncaught to the
    ///   top of the call stack; becomes the process's exit reason.
    /// - `ModuleNotLoaded` / `FunctionNotFound`: the target module or
    ///   function is not resolvable (a real `undef` condition).
    /// - `InstructionPointerOutOfRange`, `UnsupportedInstruction`,
    ///   `InvalidLabel`, `GuardFailedNoBranch`, `RegisterOutOfBounds`: an
    ///   interpreter or bytecode consistency bug, per
    ///   `docs/stewardship/resilience.md`'s fail-fast-on-invariant
    ///   discipline; see each variant's own doc for the specific
    ///   precondition it guards.
    pub fn run(mut self) -> Result<ProcessWord, InterpError> {
        self.run_in_place()
    }

    /// Run the ordinary slot while retaining the dispatcher value for a
    /// scheduler-owned cold entry attempt.
    #[doc(hidden)]
    pub fn run_in_place(&mut self) -> Result<ProcessWord, InterpError> {
        let result = self.run_slot();
        if result.is_err() {
            // Prologue signal drains can request resident service before the
            // dispatch loop reaches its explicit park arms. Preserve the same
            // active module owner for every error terminal, including those
            // early boundaries, so a resumed module-local IP keeps its owner.
            self.save_dispatch_module();
        }
        result
    }

    /// Run the ordinary slot while retaining its original owner for one cold
    /// dispatcher-backed native entry request.
    ///
    /// The scheduler uses this boundary to run a selected native entry before
    /// the active slot's Dispatcher and ProcessBifCtx are released. Every
    /// other exit follows the normal owner-save path.
    #[doc(hidden)]
    pub fn run_for_native_term_entry(&mut self) -> Result<ProcessWord, InterpError> {
        let result = self.run_slot();
        let retain_dispatch_owner = match &result {
            Err(InterpError::NativeLocalCallEntryRequested(request)) => {
                request.entry_mode().retains_dispatcher()
            }
            _ => false,
        };
        if retain_dispatch_owner && self.cur_module.0.is_none() {
            // Ordinary Return can already park the actual restored caller
            // before requesting native reentry. Move that same owner back
            // into this Dispatcher for its lexical loan, without cloning it.
            self.cur_module = ActiveExecutionModule::new(
                self.process
                    .dispatch_module
                    .take()
                    .expect("native return retains its original dispatch owner"),
            );
        }
        if !retain_dispatch_owner {
            self.save_dispatch_module();
        }
        result
    }

    /// Dispatch one scheduler slot through the ordinary interpreter.
    fn run_slot(&mut self) -> Result<ProcessWord, InterpError> {
        if self.retained_external_caller_requires_materialization() {
            return Err(self.request_retained_external_materialization(false));
        }
        if self
            .process
            .gates
            .resident_code_mutation_retirement()
            .is_some()
        {
            self.save_dispatch_module();
            return Err(InterpError::ResidentSourceRetirementRequired {
                resume_ip: self.process.ip,
            });
        }
        let pending_purge_scan = self.has_pending_purge_scan();

        let drain_load_binary_hard_signals = self.process.has_retained_load_binary_signal_barrier();

        let defer_load_binary_hard_signals = drain_load_binary_hard_signals
            || (pending_purge_scan
                && matches!(
                    self.process.pending_load_binary_purge.as_ref(),
                    Some(PendingLoadBinaryPurge::Initial(_))
                ));

        if !defer_load_binary_hard_signals
            && self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.running_slot)
                .is_some_and(|slot| slot.drain_high_priority_signals_before_dispatch)
            && let Some(context) = self.proc_ctx.as_deref_mut()
        {
            drain_signals(context)?;
        }

        if let Some(holder) = self.process.completed_return.as_ref() {
            return Ok(holder.root);
        }

        if let Some(request) = self.process.parked_port_request.take() {
            return Err(InterpError::ResidentPortSettlementRequested { request });
        }

        // Serve pending system code checks before running the slot body.

        // Finish a parked `code:purge` / `soft_purge` live-frame scan whose
        // cross-process verdicts have now all been collected.
        // The scan was parked + trapped in `try_purge_orchestrate` pass 1; the
        // trap future gated this resume on every reply cell being delivered, so
        // the verdicts are in hand. Compute + apply them and write the result into
        // `X[0]`, at the post-call IP the trap convention left us at, before any
        // slot instruction runs -- so the resumed `code:purge` call observes its
        // own return value. A near-free `is_none` probe on every other slot.
        if pending_purge_scan && let Some(future) = self.finish_pending_purge_scan() {
            // Hard purge may need several bounded victim batches. Re-trap at
            // the already-advanced post-call IP until the current batch is
            // observably absent from the VM live set; no BEAM instruction
            // from the caller runs between batches.
            //
            // Save the module FIRST. `Dispatcher::new` TAKES `dispatch_module`
            // into `cur_module` at slot entry, and the dispatch loop's own park
            // arms are what normally put it back. A park returned from this
            // prologue never reaches them, so the field would stay `None` and
            // the scheduler's next slot would resolve `resume_ip` against the
            // process's ENTRY module instead of the one the purge call sits in.
            // That is invisible only while the two coincide, which is why a
            // `code:purge/1` issued from the caller's own module survived while
            // `erlang:purge_module/1` -- whose call site is in preloaded
            // `erlang` -- resumed at an ip with no instruction behind it and
            // aborted the VM with `InstructionPointerOutOfRange`.
            self.save_dispatch_module();
            return Err(InterpError::Trapped {
                resume_ip: self.process.ip,
                future: DebugFuture(future),
            });
        }
        if let Some(future) = self.finish_pending_load_binary_purge() {
            // The validated candidate and VM-wide code-operation claim remain
            // in the code service. This process owns only the purge handshake,
            // so park at the already-advanced call IP while either the exact
            // old-generation attempt or the retained operation completes.
            self.save_dispatch_module();
            return Err(InterpError::Trapped {
                resume_ip: self.process.ip,
                future: DebugFuture(future),
            });
        }
        if drain_load_binary_hard_signals {
            // Every fatal signal is deferred while this process owns the hard
            // auto-purge scan, including external exits and the coordinator's
            // own old-code kill. The scan is gone by this final completion
            // slot, so carry one exact drain obligation through the private
            // handshake and never execute post-load bytecode first.
            if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                drain_signals(ctx)?;
            }
        }

        let drain_completed_purge_signals = pending_purge_scan;

        if drain_completed_purge_signals {
            // A selected purge caller may have received an exit while its
            // barrier was parked. The scheduler deliberately leaves that
            // signal queued so neither soft-scan waits nor hard-purge victim
            // batches can be discarded. Now that the barrier is complete,
            // apply the signal before the post-purge continuation can execute.
            if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                drain_signals(ctx)?;
            }
        }

        // Active socket delivery can reserve an inbox signal slot while a
        // large charlist payload is built in this process's mailbox residency.
        // Drain that
        // placeholder before any bytecode can inspect the mailbox. A bounded
        // slice returns the internal deferred-build yield, which `run()` maps
        // to the ordinary runnable-process continuation path.
        let deferred_message = {
            let fallback = &self.process.pid;
            self.proc_ctx
                .as_deref()
                .is_some_and(|ctx| ctx.resident_ops.has_deferred_message_builders(fallback))
        };

        if deferred_message && let Some(ctx) = self.proc_ctx.as_deref_mut() {
            drain_signals(ctx)?;
        }

        // Apply pending signals before either hibernate continuation resumes.
        // The MFA form runs arbitrary user code from an empty
        // stack -- there is no `loop_rec` between the wake and the first
        // instruction to drain that signal at. So apply it here, exactly where
        // OTP's `erts_proc_sig_fetch` runs it: `erts_hibernate`
        // (`beam_common.c`) leaves the process message-driven and the fetch
        // happens as the woken process is scheduled in, BEFORE
        // `beam_run_process` applies the MFA.
        //
        // Without this an `exit(Pid, kill)` -- unconditional and untrappable --
        // merely WOKE the target, which then ran its resume function to
        // completion and exited with that function's own reason. Measured
        // against OTP 29.0.5 on a process parked at
        // `erlang:hibernate(erlang, error, [dont_wake_me])`: OTP answers the
        // monitor `killed` and logs nothing, DREAM answered
        // `{dont_wake_me, [{erlang, error, 1, []}]}` and logged a crash report
        // per victim. `ets_SUITE:evil_rename` kills 30 000 such processes
        // through `wait_for_test_procs(true)`.
        if self.process.hibernate_park.is_some()
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
        {
            drain_signals(ctx)?;
        }

        // Clear the parked lifecycle immediately before resumed code runs.
        // A same-slot introspect above still observes the parked lifecycle;
        // only the MFA form overrides its current function and stacktrace.
        self.process.hibernate_park = None;

        // Defensive: clear any stale `pending_self_gc` one-shot at slot entry.
        // The flag is table-global, set fresh by a self-GC BIF DURING this slot
        // and drained on the immediate yield. The only way it could survive a
        // slot boundary is a non-preemptible nested context that armed it and
        // then ended the slot before the outer preemptible loop drained it; in
        // that case the per-process GC request already drove the GC, so
        // the leftover one-shot is spurious. Clearing it here keeps it from
        // firing a no-op yield on the next process to run.
        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            ctx.resident_ops.clear_slot_entry_one_shots();
        }

        // Resume one bounded slice of process-owned native CPU work before
        // bytecode continues. This is intentionally not an async trap: the
        // process remained Runnable and was re-enqueued at the back of its
        // priority queue. The continuation owns and exposes its live terms to
        // the scheduler GC while it is between turns.

        // A resolved static native external fun selected by a higher-order BIF
        // has no bytecode entry IP. Consume its staged execution through the
        // ordinary MFA funnel before fetching an instruction. The state becomes
        // NativeInFlight before the body runs, so a trap, yield, or await cannot
        // dispatch it twice.
        self.process.restore_direct_callable_admission();
        self.process.restore_module_activation_retry_x0();

        if self.process.has_resident_exception() {
            if self.process.has_retained_native_callers() {
                self.save_dispatch_module();
                return Err(InterpError::ResidentExceptionReady);
            }
            self.process.terminate_on_resume = false;
            self.process.resume_via_sentinel_return = false;
            self.process.cancel_direct_process_bif_tail_return();
            let current_owner = self.cur_module.owner();
            let current = current_owner.dispatch_borrow();
            let request = self
                .process
                .request_resident_exception_unwind(&current, current_owner)
                .map_err(InterpError::ResidentExceptionUnwindFailed)?;
            self.save_dispatch_module();
            return Err(InterpError::ResidentExceptionUnwindRequested { request });
        }
        // Top-level trapping-tail-call termination (one-shot). A trapping BIF
        // tail-called as the last expression of a top-level function parked with
        // this flag armed (empty call stack -> no frame to resume into). The
        // scheduler has now written the resolved trap result into `x_regs[0]`;
        // terminate the process with it, mirroring OTP's CP-return into the
        // process-exit continuation. Checked once per slot entry, never in the
        // hot loop.
        if self.process.terminate_on_resume {
            self.process.terminate_on_resume = false;
            return Ok(self.process.x_regs[0]);
        }
        // A direct selected tail process BIF has already completed its body and
        // installed its private result/trap terminal. Consume only the scalar
        // return continuation here, through the canonical return path. No BIF
        // argument, effect, or body authority survives to this prologue.

        if self.process.direct_tail_return_pending {
            let step = match self.tail_return_step() {
                Ok(step) => step,
                Err(error) => {
                    if matches!(
                        &error,
                        InterpError::NativeLocalCallEntryRequested(request)
                            if request.is_return_resume()
                    ) {
                        // The actual Return has already popped its frame and
                        // restored the caller. Native reentry parks after that
                        // effect; the next slot must not Return a second time.
                        self.process.direct_tail_return_pending = false;
                    }
                    self.save_dispatch_module();
                    return Err(error);
                }
            };
            self.process.direct_tail_return_pending = false;
            match step {
                DispatchStep::Continue => {
                    if self.check_post_bif_gc_yield() {
                        return self.finalize_step(DispatchStep::Yield {
                            resume_ip: self.process.ip,
                        });
                    }
                }
                other => return self.finalize_step(other),
            }
        }
        // Sentinel / HO-continuation trapping-tail-call resume (one-shot). A
        // trapping BIF tail-called as the last expression of a closure body run
        // by a native HO BIF (`ets:foldl/3`, `lists:filtermap/2`, ...) parked
        // with this flag armed -- either with the `APPLY_FUN_RETURN_SENTINEL`
        // re-pushed on the call stack (`trap_terminating_sentinel`) or with an
        // empty call stack and the continuation still in `pending_apply_fun`
        // (`trap_terminating_top_level`'s HO-callback variant). The scheduler has
        // now written the resolved trap result into `x_regs[0]`; run
        // `tail_return_step`, which (via `return_terminal`) routes the result to
        // the correct terminal -- HALT (top-level closure, no pending
        // continuation) or HO-continuation resume (native HO BIF). It may switch
        // `cur_module`/`ip`, so run it before the loop-local `module_arc` is
        // cloned below. Checked once per slot entry, never in the hot loop.
        if self.process.resume_via_sentinel_return {
            self.process.resume_via_sentinel_return = false;
            let step = match self.tail_return_step() {
                Ok(step) => step,
                Err(error) => {
                    if matches!(
                        &error,
                        InterpError::SelectedTraceSemanticService { .. }
                            | InterpError::SelectedCallTraceEmissionRequested { .. }
                    ) {
                        // Publication/source retry must not redispatch the
                        // already completed native body at the retained IP.
                        self.process.resume_via_sentinel_return = true;
                    }
                    self.save_dispatch_module();
                    return Err(error);
                }
            };
            match step {
                DispatchStep::Continue => {
                    // HO continuation resumed (next closure entry or outer
                    // resume_ip set): fall through into the dispatch loop.
                }
                other => return self.finalize_step(other),
            }
        }

        // A call whose body was settled outside this loop (a map update, a
        // yielding BIF, a tail return) has already advanced past the
        // instruction that paid for its admission, and nothing else consumes
        // that receipt. One still naming the resume position is kept.
        self.retire_paid_call_source_after_transition();

        if self
            .process
            .parked_direct_process_bif_trap
            .as_ref()
            .is_some_and(|holder| {
                matches!(
                    holder.stage,
                    ParkedResidentProcessBifTrapStage::BeforeBody
                        | ParkedResidentProcessBifTrapStage::Declined
                )
            })
        {
            let step = match self.resume_process_bif_prebody() {
                Ok(step) => step,
                Err(error) => {
                    self.save_dispatch_module();
                    return Err(error);
                }
            };
            match step {
                DispatchStep::Continue => {}
                other => return self.finalize_step(other),
            }
        }

        if self.call_prebody_stop_due()
            && self
                .process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.prebody_request.is_some())
        {
            self.save_dispatch_module();
            return self.finalize_step(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        if let Some(request) = self
            .process
            .take_stateless_bif_prebody(self.cur_module.owner())
            .map_err(InterpError::StatelessBifDispatchFailed)?
        {
            self.save_dispatch_module();
            return Err(InterpError::StatelessBifDispatchRequested { request });
        }

        if self.process.pending_dynamic_apply_replay {
            self.process.pending_dynamic_apply_ready_result = None;
            let retry = self.process.pending_dynamic_apply_outer.first();
            if let Some(outer) = retry
                && self.process.exception.is_none()
                && outer.resume_ip == self.process.ip
                && outer.owner.same_owner(self.cur_module.owner())
            {
                // A source settlement may already have put its ready terminal
                // in X0. The outer apply needs X0 to redispatch, but the
                // target's terminal needs that exact result when it commits.
                if matches!(
                    self.process
                        .resident_persistent_term
                        .as_ref()
                        .map(|holder| &holder.stage),
                    Some(ResidentPersistentTermStage::Ready)
                ) || matches!(
                    self.process
                        .resident_ets
                        .as_ref()
                        .map(|holder| &holder.stage),
                    Some(ResidentEtsStage::Ready)
                ) || self
                    .process
                    .selected_match_spec_test
                    .as_ref()
                    .is_some_and(|owner| {
                        matches!(&owner.holder().stage,
                            SelectedMatchSpecStage::Terminal { render, .. }
                                if matches!(render.phase, MatchSpecDiagnosticPhase::Installed))
                    })
                {
                    self.process.pending_dynamic_apply_ready_result =
                        self.process.x_regs.first().copied();
                }
                self.process.x_regs[..outer.arity].copy_from_slice(&outer.roots[..outer.arity]);
            }
            self.process.pending_dynamic_apply_outer.clear();
            self.process.pending_dynamic_apply_replay = false;
        }

        // Hold the active module's `Arc` in a loop-local, detached from the
        // `&mut self` borrow that `dispatch_instr` needs. This is the A1
        // optimization: the per-instruction `Arc::clone(&self.cur_module)` was
        // pure borrow-checker tax (one atomic RMW pair per instruction). The
        // active module changes only on cross-module call/return/jump, where an
        // opcode body reassigns `self.cur_module`; we detect that with a cheap
        // pointer compare and re-clone the `Arc` only on an actual switch, not
        // once per instruction.
        let mut module_arc = self.cur_module.owner().dispatch_borrow();
        // STATE-RESIDENCY EXPERIMENT. The two hottest pieces of dispatch state --
        // `ip` and `fcalls` -- live behind the `self.process: &mut ProcessImpl`
        // pointer, so the compiler reloads them from `[process + off]` (a double
        // indirection: `self` itself spills to the stack) at the top of every
        // iteration and stores `fcalls` back every iteration. Hoist both into
        // loop-local variables so they can stay register-resident across the loop,
        // the way LuaJIT/CPython keep PC/reduction-counter register-pinned.
        //
        // INVARIANT: the loop-locals are authoritative inside the loop. The
        // canonical `self.process.ip` / `.fcalls` are kept in sync as follows:
        //   - `ip` is threaded by `&mut` into `dispatch_instr` and the hot
        //     handlers, which advance/branch it IN THE LOCAL instead of through
        //     `[self.process + off]`. At every BOUNDARY where control leaves the
        //     loop or enters code that reads the canonical field (the cold
        //     dispatch fallthrough, exception/apply/yield paths, every return
        //     out of `run`), the local is flushed to `self.process.ip` first and
        //     reloaded after if that path may have moved it. Hot guards branch in
        //     the local and flush only before their error paths.
        //   - `fcalls` is never touched by the TRIVIAL straight-line handlers
        //     (Label/Line/Move/Allocate/Deallocate/TestHeap), so across those --
        //     the hottest opcodes -- it stays a pure local, removing a guaranteed
        //     per-iteration load + saturating-sub + store. The handlers that DO
        //     charge BIF reductions (`charge_reductions` into
        //     `self.process.fcalls`) run under `with_canonical_state`, which
        //     flushes the local in and reloads it out, so the charge is preserved.
        //     `fcalls` is otherwise flushed to the canonical field only at
        //     boundaries that observe it (the yield path and any return out of
        //     `run`).
        let mut ip: usize = self.process.ip;
        let mut fcalls: i32 = self.process.fcalls;
        // Slot-length safety valve, counted in dispatched instructions rather
        // than reductions. See `SLOT_STEP_CAP`.
        let mut steps: u32 = self.slot_steps;
        // Gates raised since the slot's owner last ran are rebuilt from the
        // live state, so a transfer or a settlement between slots is seen.
        self.process.refresh_dispatch_obligations();
        loop {
            // One word says whether any per-instruction obligation can hold.
            // The ordinary instruction takes the fast path through this test.
            let gated = self.instruction_is_gated();
            if gated {
                if self
                    .process
                    .gates
                    .resident_code_mutation_retirement()
                    .is_some()
                {
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    self.save_dispatch_module();
                    return Err(InterpError::ResidentSourceRetirementRequired { resume_ip: ip });
                }
                if self.selected_native_trace_completion_ready(ip) {
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    let step = match self.op_return() {
                        Ok(step) => step,
                        Err(error) => {
                            self.save_dispatch_module();
                            return Err(error);
                        }
                    };
                    ip = self.process.ip;
                    fcalls = self.process.fcalls;
                    match step {
                        DispatchStep::Continue => continue,
                        other => return self.finalize_step(other),
                    }
                }

                if self
                    .process
                    .gates
                    .selected_completed_call_trace_entry()
                    .as_ref()
                    .is_some_and(|entry| {
                        entry.ip != ip || !entry.owner.same_owner(self.cur_module.owner())
                    })
                {
                    // The actual native frame owns pending terminal marks. This
                    // completed admission record owns no roots or body effects.
                    *self.process.gates.selected_completed_call_trace_entry_mut() = None;
                }
            }

            // Refresh the loop-local only when an opcode actually switched the
            // active module (cross-module call/return, exception unwind into a
            // handler module). `Arc::ptr_eq` is a non-atomic pointer compare; the
            // `Arc::clone` (atomic increment) runs only on a real switch.
            if !module_arc.same_owner(self.cur_module.owner()) {
                module_arc = self.cur_module.owner().dispatch_borrow();
            }
            #[cfg(feature = "scoped-term-control-jit")]
            if gated
                && let Some(request) = self.selected_native_term_effect_resume(ip, fcalls, steps)
            {
                return Err(InterpError::NativeLocalCallEntryRequested(request));
            }
            let instr = match module_arc.instructions.get(ip) {
                Some(i) => i,
                None => {
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    return Err(InterpError::InstructionPointerOutOfRange {
                        ip,
                        module: module_arc.module_name().as_str().to_owned(),
                    });
                }
            };
            if matches!(instr, Instruction::NifStartBifIntercept { .. })
                && self.process.has_retained_native_callers()
            {
                // Loaded native entries can bypass the MFA funnel, including
                // through local calls. Publish before provider effects or this
                // instruction's debit, preserving the original unpaid source.
                self.process.ip = ip;
                self.process.fcalls = fcalls;
                self.save_dispatch_module();
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: ip,
                    allocation_retry: false,
                });
            }
            let mut fcalls_before_instruction = fcalls;
            let (
                resumed_local_entry,
                paid_call_source,
                paid_stateless_source,
                semantic_continuation,
                mut cost,
            ) = if gated {
                let resumed_local_entry = self
                    .process
                    .gates
                    .admitted_beam_call_entry()
                    .as_ref()
                    .is_some_and(|entry| {
                        entry.ip == ip && Arc::ptr_eq(&entry.owner, &self.cur_module.owner().record)
                    });
                assert!(
                    self.process.gates.admitted_beam_call_entry().is_none() || resumed_local_entry,
                    "unfinished local entry retains its exact admitted owner and IP"
                );
                let paid_call_source = self
                    .process
                    .gates
                    .paid_call_source()
                    .as_ref()
                    .is_some_and(|source| source.matches(self.cur_module.owner(), ip));
                assert!(
                    self.process.gates.paid_call_source().is_none() || paid_call_source,
                    "unfinished call admission retains its exact paid source"
                );
                let semantic_continuation = self
                    .process
                    .selected_trace_pattern_call_cost_already_paid(ip)
                    || self
                        .process
                        .native_instruction_already_paid(ip, self.cur_module.owner());

                let retained_binary_match_debit = self
                    .process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .filter(|holder| {
                        holder.resume_ip == ip
                            && holder.target == ResidentBifTarget::BinaryMatch
                            && holder.owner.same_owner(self.cur_module.owner())
                    })
                    .and_then(|holder| holder.binary_match.as_ref())
                    .and_then(|answer| match answer.operation {
                        ResidentBinaryMatchOperation::Match {
                            instruction_ip,
                            opcode_debit,
                        } if instruction_ip == ip => opcode_debit,
                        _ => None,
                    });
                let paid_stateless_source = self
                    .process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .is_some_and(|holder| {
                        holder.opcode_paid
                            && holder.resume_ip == ip
                            && holder.owner.same_owner(self.cur_module.owner())
                    });
                let cost = if semantic_continuation
                    || resumed_local_entry
                    || paid_stateless_source
                    || paid_call_source
                {
                    0
                } else {
                    retained_binary_match_debit
                        .unwrap_or_else(|| self.selected_instruction_cost(instr, &module_arc, ip))
                };
                (
                    resumed_local_entry,
                    paid_call_source,
                    paid_stateless_source,
                    semantic_continuation,
                    cost,
                )
            } else {
                // No retained instruction obligation is active.
                let cost = self.selected_instruction_cost(instr, &module_arc, ip);
                (false, false, false, false, cost)
            };
            fcalls = fcalls.saturating_sub(cost as i32);
            steps = steps.saturating_add(1);
            #[cfg(feature = "test-observability")]
            {
                dispatch_observation::note_instruction();
                if gated {
                    dispatch_observation::note_gate_check();
                }
            }

            // K3 alloc-pressure: yield the slot when the reduction budget is
            // spent OR the running process has crossed its young-generation
            // soft cap mid-slot. The latter is the DREAM analogue of C BEAM
            // running `erts_garbage_collect` from the `test_heap`/`HAlloc`
            // overflow path (`erl_gc.c`, driven by `beam_common.c`'s heap-need
            // check): a process that allocates a large list/binary within one
            // slot must not grow its young region unbounded waiting on the
            // reduction budget. Forcing the yield here routes through the same
            // path as a reduction-exhaustion yield -- `dispatch_module` is
            // saved and `Yielded` returned -- so the scheduler's slot-boundary
            // GC fires immediately with a sound rootset and bounds the young
            // gen. `young_alloc_pressure()` reads a thread-local bool (a single
            // `Cell::get`). The selected term owner raises it when the
            // running young generation crosses its soft cap.
            let external_call_admission = matches!(
                instr,
                Instruction::CallExt { .. }
                    | Instruction::CallExtOnly { .. }
                    | Instruction::CallFun { .. }
                    | Instruction::CallFun2 { .. }
                    | Instruction::CallFunLast { .. }
                    | Instruction::CallFun2Last { .. }
                    | Instruction::Apply { .. }
                    | Instruction::ApplyLast { .. }
            );
            let call_or_return_admission = external_call_admission
                || matches!(
                    instr,
                    Instruction::Call { .. } | Instruction::CallOnly { .. } | Instruction::Return
                );
            if self.preemptible
                && P::ALLOW_PREEMPTION
                && !resumed_local_entry
                && ((cost != 0
                    && P::YieldStrategy::should_yield(fcalls)
                    && !call_or_return_admission)
                    || steps >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure())
            {
                // Boundary: flush the loop-locals so the signal drain and the
                // scheduler observe the live position/budget.
                self.process.ip = ip;
                self.process.fcalls = fcalls;

                // Zero-cost straight-line instructions reach the original next
                // call or return checkpoint even if preparation spent the
                // budget. OTP's Move uses Goto(dis_next), not DISPATCH.
                // Internal pressure and instruction-limit stops need their own
                // authored context. A callsite's target arity is not its frame.
                if self
                    .process
                    .gates
                    .debugger_x_context()
                    .as_ref()
                    .is_none_or(|context| context.ip != ip)
                {
                    self.process.gates.expire_debugger_x_context();
                }

                let receive_candidate_active = self.process.has_active_resident_receive_candidate();

                if !receive_candidate_active && let Some(ctx) = self.proc_ctx.as_deref_mut() {
                    drain_signals(ctx)?;
                }
                self.process.release_saved_call_refresh();
                self.save_dispatch_module();
                return Err(InterpError::Yielded { resume_ip: ip });
            }

            if !paid_stateless_source
                && (paid_call_source
                    || (external_call_admission
                        && self.preemptible
                        && P::ALLOW_PREEMPTION
                        && (P::YieldStrategy::should_yield(fcalls)
                            || self.original_call_has_pending_controls())))
            {
                if self.process.gates.paid_call_source().is_none() {
                    *self.process.gates.paid_call_source_mut() = Some(PaidCallSource {
                        owner: Arc::clone(&self.cur_module.owner().record),
                        ip,
                    });
                }
                // The actual source debit precedes admission. Same-IP services
                // neither refund it nor debit it again when their body resumes.
                fcalls_before_instruction = fcalls;
                cost = 0;
            }
            let deferred_saved_call_refresh = self.process.gates.saved_call_refresh_pending();
            // The retirement record is a large by-value struct. With no native
            // call state published there is nothing to retire, so skip building
            // and moving it on every instruction.
            let consumed_native_debit = (self.process.gates.bits() & dispatch_gates::NATIVE_STATE
                != 0
                && self.process.has_native_call_state())
            .then(|| {
                self.process.consume_native_instruction_debit(
                    ip,
                    self.cur_module.owner(),
                    deferred_saved_call_refresh,
                )
            });
            // The stopped view expires before the original register bank can
            // change. A later park must publish its own exact context.
            self.process.gates.expire_debugger_x_context();
            match self.dispatch_instr(
                instr,
                &module_arc,
                fcalls_before_instruction,
                &mut ip,
                &mut fcalls,
            ) {
                Ok(()) => {
                    self.finish_successful_instruction_postlude(&mut ip, &mut fcalls)?;
                    continue;
                }
                Err(DispatchStop::Step(step)) => {
                    // Boundary: a terminal step leaves the loop. The handler set
                    // any `resume_ip` it needs inside `step`; flush the locals so
                    // the canonical fields match before `finalize_step`.
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    return self.finalize_step(step);
                }

                Err(DispatchStop::Error(e @ InterpError::Yielded { resume_ip }))
                    if deferred_saved_call_refresh
                        && !self.process.gates.saved_call_refresh_pending()
                        && resume_ip == ip
                        && module_arc.same_owner(self.cur_module.owner()) =>
                {
                    // This original call/receive checkpoint has not executed
                    // its body or admitted history/trace work. Its replay pays
                    // the sole opcode charge, as with other pre-body service.
                    let restored = consumed_native_debit.is_none_or(|consumed| {
                        consumed.restore(self.process, ip, self.cur_module.owner())
                    });
                    assert!(
                        restored,
                        "a pre-body checkpoint retains its original native debit"
                    );
                    self.process.ip = ip;
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::LexicalSemanticWorkspaceRequested { resume_ip },
                )) => {
                    self.process.ip = resume_ip;
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::ResidentReceiveService { resume_ip, .. },
                )) => {
                    self.process.ip = resume_ip;
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(e @ InterpError::ResidentSignalServiceBoundary)) => {
                    // The scheduler has not folded the resident signal prefix,
                    // so this instruction has not observed mailbox state or
                    // performed its body. Its same-IP service replay bears the
                    // sole opcode charge after the owner service settles.
                    self.process.ip = ip;
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ (InterpError::LexicalSemanticService { resume_ip, .. }
                    | InterpError::LexicalSemanticRootRequested { resume_ip, .. }),
                )) => {
                    // Hot guards advance loop-local IP without updating the
                    // canonical field. Child-root admission resumes that same
                    // instruction just like semantic Service does.
                    self.process.ip = resume_ip;
                    self.process.fcalls = fcalls;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(e @ InterpError::LexicalSemanticFailure(_))) => {
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::OperandMaterializationRequested { .. },
                )) => {
                    // Materialization is preparation for this exact Move, not
                    // execution of it. Restore the pre-instruction budget so
                    // the same-IP ready-holder consumer bears the sole opcode
                    // charge when the scheduler immediately re-enters us.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::SelectValMaterializationRequested { .. },
                )) => {
                    // The source and cases have only been qualified. Restore
                    // the pre-instruction budget so the ready-target replay
                    // bears the sole SelectVal reduction and branch effect.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::PutRecordMaterializationRequested { .. },
                )) => {
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(InterpError::BinaryMatchConstructionRequested {
                    mut request,
                })) => {
                    request.opcode_debit = Some(cost);
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(InterpError::BinaryMatchConstructionRequested { request });
                }

                Err(DispatchStop::Error(
                    e @ (InterpError::PutListConstructionRequested { .. }
                    | InterpError::PutTupleConstructionRequested { .. }),
                )) => {
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(InterpError::MapUpdateSettlementRequested { request })) => {
                    self.process.fcalls = fcalls;
                    match self.try_settle_lexical_map_update(request) {
                        Ok(Ok(())) => {
                            ip = self.process.ip;
                            fcalls = self.process.fcalls;
                            continue;
                        }
                        Ok(Err(failure)) => {
                            self.save_dispatch_module();
                            return Err(InterpError::MapUpdateSettlementFailed(failure));
                        }
                        Err(request) => {
                            self.save_dispatch_module();
                            return Err(InterpError::MapUpdateSettlementRequested { request });
                        }
                    }
                }

                Err(DispatchStop::Error(InterpError::GetMapElementsSettlementRequested {
                    request,
                })) => {
                    self.process.fcalls = fcalls;
                    match self.try_settle_lexical_get_map_elements(request) {
                        Ok(Ok(())) => {
                            ip = self.process.ip;
                            fcalls = self.process.fcalls;
                            continue;
                        }
                        Ok(Err(failure)) => {
                            self.save_dispatch_module();
                            return Err(InterpError::GetMapElementsSettlementFailed(failure));
                        }
                        Err(request) => {
                            self.save_dispatch_module();
                            return Err(InterpError::GetMapElementsSettlementRequested { request });
                        }
                    }
                }

                Err(DispatchStop::Error(InterpError::StatelessBifDispatchRequested {
                    mut request,
                })) => {
                    if !semantic_continuation && self.call_prebody_stop_due() {
                        self.process
                            .park_stateless_bif_prebody(request)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        *self.process.gates.paid_call_source_mut() = None;
                        self.save_dispatch_module();
                        return self.finalize_step(DispatchStep::Yield { resume_ip: ip });
                    }
                    self.process.fcalls = fcalls_before_instruction;
                    let inline = self.try_inline_stateless_bif_request(
                        &mut request,
                        !semantic_continuation,
                        None,
                    );
                    match inline {
                        Ok(InlineStatelessBifSettlement::Direct) => {
                            let opcode_debit = cost as i32;
                            fcalls = self.process.fcalls.saturating_sub(opcode_debit);
                            ip = ip
                                .checked_add(1)
                                .expect("a completed CallExt advances one instruction");
                            self.process.ip = ip;
                            self.process.fcalls = fcalls;
                            // The direct terminal completes this original call,
                            // including any admission debit retained on retry.
                            if self.process.gates.paid_call_source().is_some() {
                                *self.process.gates.paid_call_source_mut() = None;
                            }

                            self.finish_successful_instruction_postlude(&mut ip, &mut fcalls)?;
                            continue;
                        }
                        Ok(InlineStatelessBifSettlement::Replay) => {
                            // Replay keeps the sole execution owner in this borrower.
                            fcalls = self.process.fcalls;
                            continue;
                        }
                        Ok(InlineStatelessBifSettlement::Pending(invocation)) => {
                            self.save_dispatch_module();
                            return Err(InterpError::StatelessBifSettlementReady {
                                request,
                                invocation,
                            });
                        }
                        Err(error) => {
                            self.process
                                .publish_resident_stateless_bif_inline_admission(&mut request)
                                .map_err(InterpError::StatelessBifDispatchFailed)?;
                            self.save_dispatch_module();
                            return Err(error);
                        }
                        Ok(InlineStatelessBifSettlement::Declined) => {}
                    }
                    self.process
                        .publish_resident_stateless_bif_inline_admission(&mut request)
                        .map_err(InterpError::StatelessBifDispatchFailed)?;
                    // The holder is prepublication: no callback, retained BIF
                    // effect, destination, or IP advance has committed. Restore
                    // the lexical opcode cost so same-IP replay bears it exactly
                    // once after terminal settlement.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(InterpError::StatelessBifDispatchRequested { request });
                }

                Err(DispatchStop::Error(
                    e @ InterpError::ModuleInfoMaterializationRequested { .. },
                )) => {
                    // The enclosing call has not executed. Immediate replay
                    // bears its sole reduction after the fused result commits.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::PersistentTermSettlementRequested { .. },
                )) => {
                    // The table operation has not executed. Its same-IP
                    // terminal replay bears the sole opcode reduction charge.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::SelectedTracePatternSourceRequested { .. },
                )) => {
                    // Source detachment is preparation for this exact trace
                    // call. Same-IP replay bears the sole opcode reduction.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }

                Err(DispatchStop::Error(
                    e @ InterpError::ResidentExceptionMaterializationRequested { .. },
                )) => {
                    // The faulting call has executed and bears this instruction's
                    // sole reduction charge. Materialization replaces the pending
                    // scalar fault with its process-resident exception before the
                    // next dispatch entry, so no same-IP instruction replay occurs.
                    self.process.fcalls = fcalls;
                    self.save_dispatch_module();
                    return Err(e);
                }
                Err(DispatchStop::Error(e @ InterpError::ModuleActivationPending { .. })) => {
                    // Reservation waiting is preparation for the exact direct
                    // runtime operation. The replayed instruction bears the
                    // only opcode charge.
                    self.process.fcalls = fcalls_before_instruction;
                    self.save_dispatch_module();
                    return Err(e);
                }
                Err(DispatchStop::Error(mut e @ InterpError::NativeLocalCallEntryRequested(_))) => {
                    // A dispatcher-backed cold entry is completed by the scheduler while
                    // this exact Dispatcher and its ProcessBifCtx are still
                    // live. Declined entries resume ordinary dispatch with
                    // the same owner and accepted call.
                    self.process.fcalls = fcalls;
                    let retains_dispatch = match &e {
                        InterpError::NativeLocalCallEntryRequested(request) => {
                            request.entry_mode().retains_dispatcher()
                        }
                        _ => false,
                    };
                    if retains_dispatch {
                        if let InterpError::NativeLocalCallEntryRequested(request) = &mut e {
                            request.set_slot_steps(steps);
                        }
                        self.slot_steps = steps;
                        return Err(e);
                    }
                    self.save_dispatch_module();
                    return Err(e);
                }
                Err(DispatchStop::Error(e @ InterpError::ProcessBifSettlementReady)) => {
                    // The completed original call owns its destination and
                    // continuation; it never re-executes this source opcode.
                    *self.process.gates.paid_call_source_mut() = None;
                    self.save_dispatch_module();
                    return Err(e);
                }
                Err(DispatchStop::Error(e)) => {
                    // Boundary: a cold/call handler that returns an Err may have
                    // set `self.process.ip` itself (cross-module resume targets).
                    // Flush only `fcalls`; leave the handler's `self.process.ip`.
                    self.process.fcalls = fcalls;
                    self.save_dispatch_module();
                    return Err(e);
                }
            }
        }
    }

    /// Map a terminal `DispatchStep` to the matching `Result`.
    ///
    /// `DispatchStep::Halt` is a normal process exit: maps to `Ok(term)` so the
    /// scheduler's `Ok(return_value)` arm calls `exit_process(Normal)` to fan
    /// out DOWN/EXIT signals to monitors/links.
    ///
    /// `DispatchStep::HaltCaller` is the `erlang:halt` flush-drain case: maps to
    /// `Err(InterpError::HaltCalled)` so the scheduler skips `exit_process` and
    /// does NOT propagate signals (OTP's `erts_halt` bypasses
    /// `erts_do_exit_process`).
    fn finalize_step(&mut self, step: DispatchStep) -> Result<ProcessWord, InterpError> {
        match step {
            DispatchStep::Continue => {
                unreachable!("finalize_step called with Continue")
            }
            // The result term rides in `x_regs[0]` (op_return's empty-stack
            // path put it there), NOT on the variant -- read it back here so
            // `DispatchStep` stays drop-free.
            DispatchStep::Halt => Ok(self.process.x_regs[0]),
            DispatchStep::HaltCaller => Err(InterpError::HaltCalled),
            DispatchStep::Yield { resume_ip } => {
                self.process.release_saved_call_refresh();
                self.save_dispatch_module();
                Err(InterpError::Yielded { resume_ip })
            }
            DispatchStep::Wait { resume_ip } => {
                // OTP beam_jit_wait_locked publishes arity zero: an accepted
                // receive wait has no live X values. Retained holders and Y
                // roots keep their own original inventory roles.
                self.process.x_regs.fill(self.process.nil_word);
                self.process.release_saved_call_refresh();
                self.save_dispatch_module();
                Err(InterpError::WaitingForMessage { resume_ip })
            }
            DispatchStep::WaitTimeout {
                resume_ip,
                timeout_ip,
                timeout_ms,
            } => {
                // The timeout operand is already classified into this scalar.
                self.process.x_regs.fill(self.process.nil_word);
                self.process.release_saved_call_refresh();
                self.save_dispatch_module();
                Err(InterpError::WaitingForTimeout {
                    resume_ip,
                    timeout_ip,
                    timeout_ms,
                })
            }
        }
    }

    fn finish_successful_instruction_postlude(
        &mut self,
        ip: &mut usize,
        fcalls: &mut i32,
    ) -> Result<bool, InterpError> {
        let action = self.proc_ctx.as_deref_mut().map_or(
            dreamvm_process::ResidentInstructionAction::Continue,
            |ctx| ctx.resident_ops.take_instruction_action(self.preemptible),
        );
        if action == dreamvm_process::ResidentInstructionAction::Yield {
            self.process.ip = *ip;
            self.process.fcalls = *fcalls;
            self.save_dispatch_module();
            return Err(InterpError::Yielded { resume_ip: *ip });
        }
        let self_signal_drain = action == dreamvm_process::ResidentInstructionAction::DrainSignals;
        if self_signal_drain {
            self.process.ip = *ip;
            self.process.fcalls = *fcalls;
            if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                drain_signals(ctx)?;
            }
        }
        Ok(self_signal_drain)
    }

    /// Save the current module into the process's `dispatch_module` field
    /// for slot-resume, skipping the Arc::clone when the module hasn't
    /// changed since the last save (the common case: same process, same
    /// module across many yields/waits).
    #[inline]
    fn save_dispatch_module(&mut self) {
        if self.process.dispatch_module.is_none() && self.cur_module.0.is_some() {
            self.process.dispatch_module = Some(self.cur_module.take());
        }
    }

    /// Trap from a trapping BIF tail-called as the LAST expression of a
    /// top-level function (empty call stack -- no caller frame to resume into).
    ///
    /// OTP compiles such a site to a bare `call_ext_only` whose saved CP is the
    /// process-exit continuation: the BIF traps, the scheduler later reschedules
    /// it, and the resume "returns" into that CP, terminating the process with
    /// the BIF's result. DREAM has no real frame to pop, so it arms the
    /// `terminate_on_resume` one-shot and parks with `InterpError::Trapped`. On
    /// wake, `resume_completed_traps` writes the future's result into
    /// `x_regs[0]`; the next `Dispatcher::run` slot entry observes the flag and
    /// terminates the process with `x_regs[0]` (the OTP CP-return semantics).
    ///
    /// `resume_ip` is set to the current `ip` (the `call_ext_only` site). It is
    /// never actually dispatched -- the slot-entry one-shot returns before the
    /// loop runs -- but a valid in-range IP keeps the scheduler's bookkeeping
    /// (trace hooks, `ip`-reading diagnostics) well-defined on the resume slot.
    ///
    /// HO-BIF-callback variant (`pending_apply_fun` non-empty): the empty call
    /// stack does NOT mean a top-level process return -- it means a native
    /// higher-order BIF (`ets:foldl/3`, `lists:filtermap/2`, ...) ran the closure
    /// body on its own slot and the body's frame has already unwound, while the
    /// fold/map continuation still lives in `pending_apply_fun`. Terminating the
    /// process here would abandon the rest of the fold (the C-BEAM-divergent
    /// "returns after the first trapping element" bug). Instead arm the
    /// `resume_via_sentinel_return` one-shot so the wake runs `tail_return_step`
    /// -> `return_terminal`, threading
    /// the BIF's result back into the iteration.
    fn trap_terminating_top_level(
        &mut self,
        future: dreamvm_process::TrapFuture,
    ) -> Result<DispatchStep, InterpError> {
        {
            self.process.terminate_on_resume = true;
        }
        Err(InterpError::Trapped {
            resume_ip: self.process.ip,
            future: DebugFuture(future),
        })
    }

    /// Trap from a trapping BIF tail-called as the LAST expression of a closure
    /// body whose return frame is the [`APPLY_FUN_RETURN_SENTINEL`] barrier --
    /// the spawned-fun / `apply(F, [])` shape (B-CT-TRAP).
    ///
    /// A Common Test testcase runs as a spawned fun; its body tail-calls into
    /// `io:format/_`, which traps. The closure entry (`setup_closure_entry`)
    /// pushed the sentinel as the *only* frame, so a tail-BIF trap finds the
    /// sentinel on top with no real caller frame to resume into. Previously this
    /// raised `UnsupportedInstruction { "trap_from_top_level_tail_call" }` ->
    /// scheduler panic.
    ///
    /// On a normal return such a closure runs `tail_return_step`'s sentinel arm,
    /// which routes the result to the correct terminal: a TOP-LEVEL closure
    /// (`pending_apply_fun` empty -- spawned fun / `apply(F, [])`) HALTs the
    /// process with `x_regs[0]`; a native-HO-BIF closure (`pending_apply_fun`
    /// non-empty -- `lists:filtermap`, `ets:foldl`, ...) resumes the HO
    /// continuation through the sentinel return. A trap must
    /// reach that same terminal once the BIF completes, so this re-pushes the
    /// sentinel `frame` the caller popped, arms the `resume_via_sentinel_return`
    /// one-shot, and parks with `InterpError::Trapped`. On wake
    /// `resume_completed_traps` writes the future's result into `x_regs[0]` and
    /// the next slot entry runs `tail_return_step` on the restored sentinel --
    /// the io_request round-trip completes and the closure finishes exactly as
    /// OTP runs it (a spawned `fun() -> io:format(...) end` exits `normal`; a
    /// `lists:filtermap` callback's io is threaded back into the fold).
    ///
    /// Mirrors [`Self::trap_terminating_top_level`] (the EMPTY-call-stack entry-
    /// MFA shape) but for the sentinel frame: same park-and-one-shot mechanism,
    /// routed through the sentinel return rather than a bare process exit.
    fn trap_terminating_sentinel(
        &mut self,
        frame: ReturnFrame,
        future: dreamvm_process::TrapFuture,
    ) -> Result<DispatchStep, InterpError> {
        // Restore the sentinel the caller popped: the slot-entry one-shot runs
        // `tail_return_step`, which pops + interprets it on wake.
        self.process.push_return_frame(frame);
        self.process.resume_via_sentinel_return = true;
        Err(InterpError::Trapped {
            resume_ip: self.process.ip,
            future: DebugFuture(future),
        })
    }

    /// The terminal step when a return / tail-return unwinds with NO real caller
    /// frame left on the call stack.
    ///
    fn return_terminal(&mut self) -> Result<DispatchStep, InterpError> {
        // A process about to terminate normally must first process any pending
        // signals. The load-bearing case is a self-targeted exit signal that
        // was queued but never drained because the entry function returned
        // before reaching a receive/yield boundary -- e.g.
        // `spawn(fun() -> exit(self(), kill) end)`. OTP applies the self-exit
        // synchronously (`erts_proc_sig_send_exit` for an `op == EXIT` signal to
        // self forces the process exiting), so a monitor/link observes `killed`,
        // NOT `normal`. Without this drain DREAM lets the process exit `normal`
        // and the observable death reason silently diverges -- a real
        // BEAM-compat bug for any code that relies on `exit(self(), Reason)`
        // taking effect at the tail of a process body.
        //
        // `drain_signals` returns `Err(InterpError::Exception)` when a pending
        // signal is lethal (the abnormal/kill arms); that error becomes the
        // process's exit reason. A non-lethal pending signal (a trapped exit
        // converted to a mailbox message, or a normal exit silently consumed)
        // drains harmlessly and the process still Halts with X[0].
        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            drain_signals(ctx)?;
        }
        Ok(DispatchStep::Halt)
    }

    fn tail_return_step(&mut self) -> Result<DispatchStep, InterpError> {
        match self.op_return() {
            Ok(step) => Ok(step),
            Err(error) => {
                if matches!(
                    &error,
                    InterpError::SelectedTraceSemanticService { .. }
                        | InterpError::SelectedCallTraceEmissionRequested { .. }
                ) && !self.process.direct_tail_return_pending
                {
                    // Publication/source retry must not redispatch the
                    // already completed native body at the retained IP.
                    self.process.resume_via_sentinel_return = true;
                }
                Err(error)
            }
        }
    }

    /// `true` when a `unicode:characters_to_binary/3` CallExt carries a UTF-16 /
    /// UTF-32 IN or OUT encoding the native `/3` BIF cannot convert, so dispatch
    /// must fall through to the loaded `unicode.beam` `/3` body.
    ///
    /// `characters_to_binary/3` is pure Erlang in OTP
    /// (`lib/stdlib/src/unicode.erl:345` `characters_to_binary_int/3`, which
    /// walks the UTF-16 / UTF-32 grammar via `cbv` / `i_trans`). DREAM's native
    /// `/3` only re-encodes between `utf8` / `latin1`; a UTF-16 / UTF-32 IN *or*
    /// OUT encoding skips the native BIF and falls through (the `FallThrough`
    /// arm dispatches the loaded `unicode.beam` `/3` body, which IS the real
    /// pure-Erlang conversion -- no trap-export plumbing needed).
    ///
    /// The `/2` cases are handled separately by
    /// [`Self::try_intercept_unicode_encoding_trap`]: their loaded bodies are
    /// `nif_error(undef)` stubs, so they need an explicit redirect to `*_int/2`
    /// rather than a plain fall-through.
    ///
    /// A non-UTF-16/32 encoding (and a junk encoding -- a `badarg` the native
    /// BIF raises identically to the C BIF) stays on the native fast path.
    fn unicode_bif_defers_to_bytecode(&self, module: &str, func: &str, arity: u32) -> bool {
        if module != "unicode" || func != "characters_to_binary" || arity != 3 {
            return false;
        }
        // characters_to_binary/3: x[1] = InEncoding, x[2] = OutEncoding.

        {
            let Some(terms) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
                return false;
            };
            [self.process.x_regs[1], self.process.x_regs[2]]
                .into_iter()
                .any(|encoding| {
                    with_selected_resident_term(terms, encoding, |encoding| {
                        Self::selected_is_utf16_or_utf32_encoding(&encoding)
                    })
                    .unwrap_or(false)
                })
        }
    }

    fn selected_is_utf16_or_utf32_encoding(encoding: &RegionSetTermRef<'_>) -> Result<bool, ()> {
        if encoding.atom_name_is("utf16").map_err(|_| ())?
            || encoding.atom_name_is("utf32").map_err(|_| ())?
        {
            return Ok(true);
        }
        if encoding.tuple_arity().map_err(|_| ())? != Some(2) {
            return Ok(false);
        }
        let family = encoding
            .with_tuple_element(0, |family| {
                Ok::<_, RegionSetTermProjectionRejection>(
                    family.atom_name_is("utf16")? || family.atom_name_is("utf32")?,
                )
            })
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        let byte_order = encoding
            .with_tuple_element(1, |byte_order| {
                Ok::<_, RegionSetTermProjectionRejection>(
                    byte_order.atom_name_is("big")? || byte_order.atom_name_is("little")?,
                )
            })
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        Ok(family && byte_order)
    }

    /// `unicode:characters_to_binary/2` / `characters_to_list/2` with any
    /// encoding other than `latin1`, `unicode`, or `utf8`: redirect to the
    /// pure-Erlang `unicode:characters_to_binary_int/2` /
    /// `characters_to_list_int/2`.
    ///
    /// This is the DREAM analogue of the C BIF's `BIF_TRAP2`
    /// (`erl_unicode.c:953,1142`): `unicode_characters_to_binary_2` /
    /// `unicode_characters_to_list_2` handle only `latin1` / `unicode` / `utf8`
    /// and trap every other encoding to the exported `*_int/2` helper. DREAM's
    /// native `/2` BIFs are the C-BIF equivalents (same encoding gate), but DREAM
    /// has no trap-export plumbing, and the loaded `unicode.beam`'s `/2` body is
    /// a bare `erlang:nif_error(undef)` stub -- so a plain fall-through would
    /// raise `undef`. Instead this redirects to the `*_int/2` export (real pure
    /// Erlang, same two args: Data, Encoding) via the user-module dispatch path.
    ///
    /// Returns `None` for anything that is not this exact case, leaving the BIF
    /// table / fall-through untouched. (`/3` needs no redirect: OTP's `/3` is
    /// itself pure Erlang, so `unicode_bif_defers_to_bytecode` lets it fall
    /// through to the loaded `unicode.beam` `/3` body directly.)
    fn try_intercept_unicode_encoding_trap(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "unicode" || arity != 2 {
            return None;
        }
        let int_func = match func_name {
            "characters_to_binary" => "characters_to_binary_int",
            "characters_to_list" => "characters_to_list_int",
            _ => return None,
        };

        let needs_trap = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.term_context)
            .is_some_and(|terms| {
                with_selected_resident_term(terms, self.process.x_regs[1], |encoding| {
                    Ok(!(encoding.atom_name_is("latin1").map_err(|_| ())?
                        || encoding.atom_name_is("unicode").map_err(|_| ())?
                        || encoding.atom_name_is("utf8").map_err(|_| ())?))
                })
                .unwrap_or(false)
            });

        if !needs_trap {
            return None;
        }
        // Synthetic redirects retain canonical atom-table identities without
        // constructing an owning term or fabricating an activated image locus.
        let atoms = self.proc_ctx.as_deref()?.atom_table;
        let target = atoms
            .intern("unicode")
            .and_then(|module| atoms.intern(int_func).map(|function| (module, function)));
        let (unicode_mod, int_fn_atom) = match target {
            Ok(target) => target,
            Err(_) => {
                return Some(Err(self
                    .process
                    .request_system_limit_materialization()
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
        };
        // The two args (Data, Encoding) are already in x_regs[0..2] -- the trap
        // forwards them unchanged, so no register shuffle is needed.
        Some(self.dispatch_synthetic_user_mfa(unicode_mod, int_fn_atom, 2, is_tail))
    }

    /// Dispatch a runtime-selected user MFA without fabricating portable atom
    /// loci. Synthetic interpreter redirects use this narrow route because an
    /// [`ExtFunc`] may contain only atom-image loci from a real instruction.
    fn dispatch_synthetic_user_mfa(
        &mut self,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        let (target_owner, entry_ip) =
            self.resolve_runtime_user_mfa(module, function, arity, is_tail)?;
        let target_borrow = target_owner.dispatch_borrow();
        let return_trace = self.selected_call_trace_preflight(&target_borrow, entry_ip, is_tail)?;

        if is_tail {
            self.enter_tail_module(target_owner);
            self.push_tail_trace_return_frame(return_trace);
        } else {
            let caller = self.cur_module.replace(target_owner);
            self.process.push_return_frame(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module: Some(caller),
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_trace,

                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        self.process.ip = entry_ip;
        Ok(DispatchStep::Continue)
    }

    /// Resolve a runtime-selected bridge before consuming the original call's
    /// admission. Autoload retries therefore retain its exact arguments and mark.
    fn resolve_runtime_user_mfa(
        &mut self,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
        is_tail: bool,
    ) -> Result<(ExecutionModuleOwner, usize), InterpError> {
        let target = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.module_table.as_ref())
            .or(self.process.module_table.as_ref())
            .and_then(|table| table.get(&module))
            .cloned();
        let can_autoload = self
            .proc_ctx
            .as_ref()
            .is_some_and(|ctx| ctx.code_server.is_some());
        let Some(target) = target else {
            {
                if can_autoload && !self.process.autoload_already_failed(&module) {
                    trace_dispatch(
                        if is_tail { "CallExtOnly" } else { "CallExt" },
                        module.atom().as_str(),
                        function.atom().as_str(),
                        arity,
                        DispatchOutcome::Autoload,
                    );
                    self.save_dispatch_module();
                    return Err(InterpError::ModuleNotLoaded {
                        module,
                        resume_ip: self.process.ip,
                    });
                }
                trace_dispatch(
                    if is_tail { "CallExtOnly" } else { "CallExt" },
                    module.atom().as_str(),
                    function.atom().as_str(),
                    arity,
                    DispatchOutcome::Undef,
                );
                return Err(self
                    .process
                    .request_synthetic_undef_materialization(
                        module.atom().clone(),
                        function.atom().clone(),
                        arity as usize,
                        is_tail,
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            };
        };
        let target_owner = ExecutionModuleOwner::activated(target);
        let target_borrow = target_owner.dispatch_borrow();
        let Some(entry_ip) = target_borrow.resolve_exported_function(function.atom(), arity) else {
            return Err(self
                .process
                .request_synthetic_undef_materialization(
                    module.atom().clone(),
                    function.atom().clone(),
                    arity as usize,
                    is_tail,
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        };

        Ok((target_owner, entry_ip))
    }

    /// Keep OTP's distribution supervisor path, replacing only its concrete
    /// native transport and cookie children. Other starts remain ordinary bytecode.
    fn try_intercept_net_kernel_child(
        &mut self,
        module: &str,
        function: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module != "gen_server" || function != "start_link" || arity != 4 {
            return None;
        }
        let terms = self.proc_ctx.as_deref()?.term_context?;
        let child = with_selected_resident_term(terms, self.process.x_regs[0], |name| {
            if name.tuple_arity().map_err(|_| ())? != Some(2) {
                return Ok(None);
            }
            let local = name
                .with_tuple_element(0, |field| field.as_atom().map_err(|_| ()))
                .map_err(|_| ())?
                .ok_or(())??;
            if local.as_ref().map(Atom::as_str) != Some("local") {
                return Ok(None);
            }
            let child = name
                .with_tuple_element(1, |field| field.as_atom().map_err(|_| ()))
                .map_err(|_| ())?
                .ok_or(())??;
            Ok(match child.as_ref().map(Atom::as_str) {
                Some("net_kernel") => Some(("net_kernel", "start_net_kernel")),
                Some("auth") => Some(("auth", "start_auth")),
                _ => None,
            })
        })
        .ok()??;
        if !with_selected_resident_term(terms, self.process.x_regs[1], |module| {
            module
                .as_atom()
                .map(|atom| atom.as_ref().map(Atom::as_str) == Some(child.0))
                .map_err(|_| ())
        })
        .ok()?
            || !with_selected_resident_term(terms, self.process.x_regs[2], |options| {
                if child.0 == "auth" {
                    Ok::<_, ()>(options.is_nil())
                } else {
                    Ok(matches!(
                        options.class().map_err(|_| ())?,
                        LexicalTermClass::Map { .. }
                    ))
                }
            })
            .ok()?
            || !with_selected_resident_term(terms, self.process.x_regs[3], |options| {
                Ok::<_, ()>(options.is_nil())
            })
            .ok()?
        {
            return None;
        }
        // This original admitted start distinguishes managed absence from an
        // unmanaged host's explicit seed, without retaining managed cookie data.
        let auth_cookies = if child.0 == "auth" {
            Some(Arc::clone(
                &self.proc_ctx.as_deref()?.vm_registries?.cookies,
            ))
        } else {
            None
        };
        // Qualify the original exported surface before resolving the bridge.
        // If gen_server is absent, its ordinary fallback owns autoload/errors.
        let original = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.module_table.as_ref())
            .or(self.process.module_table.as_ref())?
            .get(&AtomIndex::pack(Atom::known("gen_server"), 0, 0))?
            .clone();
        let original = ExecutionModuleOwner::activated(original);
        let original_ip = original
            .dispatch_borrow()
            .resolve_exported_function(&Atom::known("start_link"), 4)?;
        Some((|| {
            let (target, entry_ip) = self.resolve_runtime_user_mfa(
                AtomIndex::pack(Atom::known("dreamvm_boot_driver"), 0, 0),
                AtomIndex::pack(Atom::known(child.1), 0, 0),
                4,
                is_tail,
            )?;
            // The funnel already admitted THIS gen_server call. Transfer that
            // mark exactly as ordinary user fallback does, never preflight a
            // different helper MFA at the same replay IP.
            let return_trace = self.selected_call_trace_preflight(
                &original.dispatch_borrow(),
                original_ip,
                is_tail,
            )?;
            if let Some(cookies) = auth_cookies {
                cookies
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .owner = dreamvm_bif_erlang::vm_registries::CookieOwner::Absent;
            }
            let native_caller = self.process.commit_native_external_caller(
                self.cur_module.owner(),
                self.process.ip,
                is_tail,
            );
            if is_tail {
                drop(native_caller);
                self.enter_tail_module(target);
                self.push_tail_trace_return_frame(return_trace);
            } else {
                let caller = self.cur_module.replace(target);
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_trace,
                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller,
                });
            }
            self.process.ip = entry_ip;
            Ok(DispatchStep::Continue)
        })())
    }

    /// Build one undefined-call argument list through the resident lexical
    /// holder before an error-handler reroute mutates the module or call stack.
    fn replay_selected_error_handler_reroute_args(
        &mut self,
        destination: Register,
        arity: u32,
        is_tail: bool,
    ) -> Result<(), InterpError> {
        let site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        let replay_ready = self
            .process
            .selected_erl_debugger_reroute_args_replay_ready(
                site,
                destination,
                is_tail,
                &owner,
                arity as usize,
            );
        self.process.reserve_selected_erl_debugger_reroute_args(
            site,
            destination,
            is_tail,
            owner,
            arity as usize,
        )?;
        if !replay_ready {
            return Err(ResidentStatelessBifFailure::StaleRequest.into());
        }
        Ok(())
    }

    /// Classify and, when possible, dispatch an undefined
    /// `target_module:target_function/arity` call through the process's
    /// configured error handler.
    ///
    /// OTP's `call_error_handler` (`beam_common.c`) ALWAYS calls
    /// `<ErrorHandlerModule>:undefined_function(M, F, Args)` first, whether
    /// or not the target module exists -- the DEFAULT `error_handler`
    /// module's own body is what runs `code:ensure_loaded/1` and retries.
    /// DREAM's D1b autoload machinery (`signal_autoload`) already fast-paths
    /// that default behaviour without executing `error_handler.beam`'s
    /// bytecode, so this only needs to fire for a genuinely non-default
    /// handler (e.g. Elixir's `Kernel.ErrorHandler`, installed by
    /// `Kernel.ParallelCompiler` on every compiler worker process). A custom
    /// handler whose module or `undefined_function/3` export is unavailable is
    /// a terminal miss: OTP raises `undef` for the original target MFA and
    /// does not fall through to the stock handler's autoload or target-module
    /// hook.
    fn try_dispatch_error_handler(
        &mut self,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
        arity: u32,
        is_tail: bool,
    ) -> Result<UndefinedFunctionHandlerDisposition, InterpError> {
        self.try_dispatch_error_handler_with_entry(
            target_module,
            target_function,
            arity,
            UndefinedFunctionEntryMode::Opcode { is_tail },
        )
    }

    fn try_dispatch_error_handler_with_entry(
        &mut self,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
        arity: u32,
        entry_mode: UndefinedFunctionEntryMode,
    ) -> Result<UndefinedFunctionHandlerDisposition, InterpError> {
        let is_tail = entry_mode.is_tail();
        let Some(handler) = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.resident_ops.error_handler(&self.process.pid))
        else {
            return Ok(UndefinedFunctionHandlerDisposition::StockDefault);
        };
        if handler.atom() == error_handler_atom_index().atom() {
            return Ok(UndefinedFunctionHandlerDisposition::StockDefault);
        }
        let Some(handler_mod) = self
            .proc_ctx
            .as_ref()
            .and_then(|c| c.module_table.as_ref())
            .and_then(|mt| mt.get(&handler).cloned())
        else {
            return Ok(UndefinedFunctionHandlerDisposition::CustomMissingTerminal);
        };
        let entry_ip = handler_mod
            .module()
            .resolve_exported_function(undefined_function_atom_index().atom(), 3);
        let Some(ip) = entry_ip else {
            return Ok(UndefinedFunctionHandlerDisposition::CustomMissingTerminal);
        };

        {
            self.replay_selected_error_handler_reroute_args(Register::X(2), arity, is_tail)?;
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
            let target_module = terms
                .atom_word(target_module)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            let target_function = terms
                .atom_word(target_function)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            self.process
                .finish_selected_erl_debugger_reroute_args(Register::X(2))?;

            if is_tail {
                self.enter_tail_module(ExecutionModuleOwner::activated(handler_mod));
            } else {
                let caller = self
                    .cur_module
                    .replace(ExecutionModuleOwner::activated(handler_mod));
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_trace: None,

                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller: None,
                });
            }
            self.process.ip = ip;
            self.process.x_regs[0] = target_module;
            self.process.x_regs[1] = target_function;
            Ok(UndefinedFunctionHandlerDisposition::CustomDispatched)
        }
    }

    /// Dispatch to the target module's own `'$handle_undefined_function'/2`,
    /// returning `true` when the call stack now points at it.
    ///
    /// This is the second half of what OTP's DEFAULT `error_handler` does, and
    /// the half DREAM's hoisted fast path was missing. `undefined_function/3`
    /// runs `ensure_loaded`, then `function_exported`, and only then
    /// `call_undefined_function_handler/3`, which is:
    ///
    /// ```erlang
    /// call_undefined_function_handler(Module, Func, Args) ->
    ///     Handler = '$handle_undefined_function',
    ///     case erlang:function_exported(Module, Handler, 2) of
    ///         false -> crash(Module, Func, Args);
    ///         true  -> Module:Handler(Func, Args)
    ///     end.
    /// ```
    ///
    /// (`lib/kernel/src/error_handler.erl`, OTP 29.0.5.)
    ///
    /// Two ordering facts this relies on. It is consulted only when the module
    /// IS loaded — `ensure_loaded` failing goes straight to `crash`, so an
    /// absent module never reaches the hook. And it runs only under the
    /// *default* handler, because a custom `process_flag(error_handler, M)`
    /// replaces `undefined_function/3` wholesale; hence every caller tries
    /// [`Self::try_dispatch_error_handler`] first.
    ///
    /// The hook is what Elixir protocol consolidation and several mocking
    /// libraries build on, so a module defining it saw `undef` on DREAM where
    /// OTP dispatched.
    fn try_dispatch_module_undefined_handler(
        &mut self,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
        arity: u32,
        is_tail: bool,
    ) -> Result<bool, InterpError> {
        self.try_dispatch_module_undefined_handler_with_entry(
            target_module,
            target_function,
            arity,
            UndefinedFunctionEntryMode::Opcode { is_tail },
            None,
        )
    }

    fn try_dispatch_module_undefined_handler_with_entry(
        &mut self,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
        arity: u32,
        entry_mode: UndefinedFunctionEntryMode,
        admitted_target_owner: Option<ExecutionModuleOwner>,
    ) -> Result<bool, InterpError> {
        let is_tail = entry_mode.is_tail();
        let handler_name = handle_undefined_function_atom_index();
        let Some(module_owner) = admitted_target_owner.or_else(|| {
            self.proc_ctx
                .as_ref()
                .and_then(|c| c.module_table.as_ref())
                .and_then(|mt| mt.get(target_module).cloned())
                .map(ExecutionModuleOwner::activated)
        }) else {
            return Ok(false);
        };
        // `function_exported/3`, not merely "defined": OTP consults the export
        // table, so a module with a *private* `'$handle_undefined_function'/2`
        // still crashes with `undef`.
        let module_ir = module_owner.module();
        if !module_ir.metadata.exports.iter().any(|(name, arity)| {
            module_owner
                .activated_module()
                .atom(*name)
                .is_some_and(|name| name == handler_name)
                && *arity == 2
        }) {
            return Ok(false);
        }
        let entry_ip = module_ir
            .functions
            .iter()
            .find(|f| {
                module_owner
                    .activated_module()
                    .atom(f.name)
                    .is_some_and(|name| name == handler_name)
                    && f.arity == 2
            })
            .and_then(|f| module_ir.label_offsets.get(&f.entry))
            .copied();
        let Some(ip) = entry_ip else {
            return Ok(false);
        };

        {
            self.replay_selected_error_handler_reroute_args(Register::X(1), arity, is_tail)?;
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
            let target_function = terms
                .atom_word(target_function)
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            self.process
                .finish_selected_erl_debugger_reroute_args(Register::X(1))?;

            if is_tail {
                self.enter_tail_module(module_owner);
            } else {
                let caller = self.cur_module.replace(module_owner);
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_trace: None,

                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller: None,
                });
            }
            self.process.ip = ip;
            self.process.x_regs[0] = target_function;
            Ok(true)
        }
    }

    /// Signal the D1b auto-load hook for a cross-module miss.
    ///
    /// `is_tail` is `true` when the originating dispatch was a TAIL call
    /// (`call_ext_only` / `call_fun_last` / an `apply`-last form): a tail call
    /// discards the calling function's CP, so the eventual `undef` must omit
    /// the live raise-site frame to match OTP's `build_stacktrace`. See
    /// [`Exception::omit_raise_site_frame`].
    fn is_running_pending_on_load_for(&self, module: &Atom) -> bool {
        self.process.on_load_coordinator().is_some_and(|state| {
            state.module() == module && state.phase() == OnLoadCoordinatorPhase::CallingHook
        }) || self
            .cur_module
            .owner()
            .pending_on_load_lease()
            .is_some_and(|lease| lease.module().module().module_name() == module)
            || self.process.call_stack.iter().any(|frame| {
                frame
                    .return_module
                    .as_ref()
                    .and_then(ExecutionModuleOwner::pending_on_load_lease)
                    .is_some_and(|lease| lease.module().module().module_name() == module)
            })
    }

    fn first_load_on_load_retry(
        &self,
        module: &Atom,
    ) -> Option<dreamvm_code_server::CallableGenerationRetry> {
        let code_server = self.proc_ctx.as_ref()?.code_server.as_deref()?;
        let guard = code_server.lock().unwrap_or_else(|e| e.into_inner());
        guard.first_load_on_load_retry(module)
    }

    fn is_self_pending_first_load_on_load(&self, module: &Atom) -> bool {
        self.is_running_pending_on_load_for(module)
            && self.first_load_on_load_retry(module).is_some()
    }

    /// Autoload entry point after an absent module miss during direct dispatch.
    ///
    /// `is_tail` indicates whether the dispatch took place from a tail-call site
    /// (`call_ext_only` / `call_fun_last` / an `apply`-last form): a tail call
    /// discards the calling function's CP, so the eventual `undef` must omit
    /// the live raise-site frame to match OTP's `build_stacktrace`. See
    /// [`Exception::omit_raise_site_frame`].
    #[allow(clippy::too_many_arguments)]
    fn signal_autoload(
        &mut self,
        site: &'static str,
        target_module: AtomIndex,
        function_atom: AtomIndex,
        arity: u32,
        autoload_possible: bool,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        let function_name: &str = function_atom.atom().as_str();
        // OTP enters the process's configured error handler before the stock
        // `error_handler:undefined_function/3` body decides to load the target.
        // Only the stock handler may reach DREAM's hoisted autoload path. A
        // configured custom handler with no callable callback is already the
        // terminal `undef`; it cannot fall through to stock behavior.
        match self.try_dispatch_error_handler(&target_module, &function_atom, arity, is_tail)? {
            UndefinedFunctionHandlerDisposition::CustomDispatched => {
                return Ok(DispatchStep::Continue);
            }
            UndefinedFunctionHandlerDisposition::CustomMissingTerminal => {
                trace_dispatch(
                    site,
                    target_module.atom().as_str(),
                    function_name,
                    arity,
                    DispatchOutcome::Undef,
                );

                return Err(self
                    .process
                    .request_synthetic_undef_materialization(
                        target_module.atom().clone(),
                        function_atom.atom().clone(),
                        arity as usize,
                        is_tail,
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
            UndefinedFunctionHandlerDisposition::StockDefault => {}
        }
        if !autoload_possible
            || self.process.autoload_already_failed(&target_module)
            || self.is_self_pending_first_load_on_load(target_module.atom())
        {
            trace_dispatch(
                site,
                target_module.atom().as_str(),
                function_name,
                arity,
                DispatchOutcome::Undef,
            );

            return Err(self
                .process
                .request_synthetic_undef_materialization(
                    target_module.atom().clone(),
                    function_atom.atom().clone(),
                    arity as usize,
                    is_tail,
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }
        self.signal_stock_autoload(site, target_module, function_atom, arity)
    }

    /// Publish a stock-handler module miss after handler policy has settled.
    ///
    /// External higher-order callbacks classify their fallthrough before
    /// changing the rooted execution carrier. Keeping the bare publication
    /// here lets both direct CallFun and that carrier use the same autoload
    /// signal without running the handler decision twice.
    fn signal_stock_autoload(
        &mut self,
        site: &'static str,
        target_module: AtomIndex,
        function_atom: AtomIndex,
        arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        if !self.is_running_pending_on_load_for(target_module.atom())
            && let Some(retry) = self.first_load_on_load_retry(target_module.atom())
        {
            self.process.park_direct_callable_admission(retry);
            self.save_dispatch_module();
            return Err(InterpError::CallablePurgePending {
                resume_ip: self.process.ip,
            });
        }
        trace_dispatch(
            site,
            target_module.atom().as_str(),
            function_atom.atom().as_str(),
            arity,
            DispatchOutcome::Autoload,
        );
        self.save_dispatch_module();
        // Return the terminal InterpError directly rather than carrying the
        // Arc-backed module atom on `DispatchStep` (drop glue on every opcode).
        // This mirrors the other autoload sites that already signal
        // `Err(InterpError::ModuleNotLoaded)` directly; the dispatch_module save
        // above matches what the generic scheduler-error arm would do.
        Err(InterpError::ModuleNotLoaded {
            module: target_module,
            resume_ip: self.process.ip,
        })
    }

    /// Signal the stock `undefined_lambda/3` load attempt for a local fun whose
    /// defining generation is absent.
    ///
    /// A local fun is not an external MFA call. Its terminal remains the
    /// `{Fun, Args, []}` lambda frame, and a configured
    /// `undefined_function/3` handler has no authority over this path. The
    /// adjacent `undefined_lambda/3` custom-handler work remains deliberately
    /// separate.
    fn signal_local_fun_autoload(
        &mut self,
        site: &'static str,
        target_module: AtomIndex,
        function_atom: AtomIndex,
        arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        if !self.is_running_pending_on_load_for(target_module.atom())
            && let Some(retry) = self.first_load_on_load_retry(target_module.atom())
        {
            self.process.park_direct_callable_admission(retry);
            self.save_dispatch_module();
            return Err(InterpError::CallablePurgePending {
                resume_ip: self.process.ip,
            });
        }
        trace_dispatch(
            site,
            target_module.atom().as_str(),
            function_atom.atom().as_str(),
            arity,
            DispatchOutcome::Autoload,
        );
        self.save_dispatch_module();
        Err(InterpError::ModuleNotLoaded {
            module: target_module,
            resume_ip: self.process.ip,
        })
    }

    /// Dispatch a single instruction, returning the step outcome.
    ///
    /// After iter 42 Stage 2 each arm is a one-liner that delegates to an
    /// `op_*` method on `&mut self`. The per-opcode methods give Stage 3 and
    /// downstream iters (e.g. iter 43's per-arm trace knobs on `Allocate` /
    /// `InitYregs` / `RecvMarkerReserve` / `Move` / `Line` in the on_load
    /// worker) a dedicated place to hang opcode-specific instrumentation
    /// without growing the dispatcher itself.
    /// Hot-path instruction dispatch.
    ///
    /// This function handles only the small set of opcodes that dominate the
    /// compute-bound fib and sieve profiles. Everything else falls
    /// through the `_` arm to [`Self::dispatch_cold`], a `#[cold] #[inline(never)]`
    /// sibling that holds the ~105 rare opcode arms.
    ///
    /// Hoisting cold arms into a separate function keeps the hot dispatcher
    /// small and reduces sensitivity to code growth in uncommon opcodes. Both
    /// arms call the same opcode methods.
    fn dispatch_instr(
        &mut self,
        instr: &Instruction,
        module: &ExecutionModuleDispatchBorrow,
        fcalls_before_instruction: i32,
        ip: &mut usize,
        fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        // The opcode arms access self.process / self.proc_ctx / self.bif_table /
        // self.cur_module directly. Rust's disjoint-field-borrow rule keeps the
        // simultaneous &mut self.process + &self.cur_module patterns working in
        // the per-arm bodies. Helper-method calls (raise_exc-equivalent return,
        // self.signal_autoload, self.tail_return_step, self.float_op_result) take
        // &mut self, so the rebound-locals shape of the original dispatch_loop
        // would have collided with them; this direct-self shape lets Stage 2
        // hoist per-opcode arms into their own &mut self methods one at a time
        // with no further textual churn.
        //
        // STATE-RESIDENCY EXPERIMENT (see `run`): `ip` / `fcalls` are the
        // register-resident loop-locals. The trivial straight-line handlers
        // (Label/Line/Move/Allocate/Deallocate/TestHeap) take `&mut *ip` and
        // advance it WITHOUT touching `self.process.ip` or `self.process.fcalls`
        // -- the whole point of the lift, and these are the hottest opcodes.
        // Every other handler still addresses `self.process.ip` (branch targets,
        // call/return frames, the cold-path fallthrough, the guard `branch_on`
        // helper) and may charge BIF reductions into `self.process.fcalls`
        // (`charge_reductions`), so for those we flush BOTH locals into the
        // canonical fields, run the unchanged handler, and reload them via
        // [`Self::with_canonical_state`]. The guard helpers now branch through the
        // loop-local `ip` directly; they still borrow operands through the same
        // term APIs as the canonical helpers. The complex handlers are colder
        // than the trivial/guard path, so the flush/reload they pay is off the
        // hottest path.

        if self.process.gates.admitted_beam_call_entry().is_some() {
            return self.with_canonical_dispatch(ip, fcalls, |s| {
                let entry = s
                    .process
                    .gates
                    .admitted_beam_call_entry_mut()
                    .take()
                    .expect("validated original local entry");
                match entry.hooks {
                    AdmittedBeamEntryHooks::Local { label, kind } => s
                        .finish_local_call_entry(entry.arity, label, entry.ip, kind, None, false)
                        .map(|step| match step {
                            NativeTermCallOnlyStep::Dispatch(step) => step,
                            _ => unreachable!("resumed entry uses ordinary native admission"),
                        }),
                    AdmittedBeamEntryHooks::Native {
                        argument_arity,
                        kind,
                    } => s.selected_native_local_call_entry(argument_arity, entry.ip, kind),
                    AdmittedBeamEntryHooks::None => Ok(DispatchStep::Continue),
                }
            });
        }

        // HOT opcode set. The dynamic profile of the v0.6 compute-bound bar
        // workloads (fib: Label/Line/Move/GcBif2/SelectVal/Return/Call/IsInteger/
        // IsGe/Allocate/Deallocate; sieve adds IsNonemptyList/GetList/IsNeExact/
        // TestHeap/PutList/CallOnly/CallExt/IsNil) -- the union covers ~100% of
        // both workloads' dispatches. Keep these inline in `run`; route the rest
        // to `dispatch_cold`.
        match instr {
            // --- trivial straight-line handlers: pure local `*ip += 1` ---
            Instruction::Label { .. } => {
                if self
                    .process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .is_some_and(|holder| {
                        holder.resume_ip == *ip
                            && (holder.site == ResidentStatelessBifSite::NifStartBifIntercept
                                || holder.target == ResidentBifTarget::RuntimeDebuggerNotify)
                    })
                    || self.debugger_entry_pending()
                {
                    self.with_canonical_dispatch(ip, fcalls, |s| s.op_marker(module))
                } else {
                    module
                        .activated_module()
                        .record_function_coverage_at_entry_ip(*ip);
                    *ip += 1;
                    Ok(())
                }
            }

            // Source and coverage markers only advance. Instrumented body
            // markers enter the loaded debugger helper.
            Instruction::Line { .. } => self.op_line_marker(module, ip),
            Instruction::DebugLine { live, .. } => {
                self.with_canonical_dispatch(ip, fcalls, |this| this.op_debug_line(module, *live))
            }

            Instruction::Move { src, dst } => self.op_move_local(src, dst, module, ip),

            Instruction::Allocate { stack_need, live } => {
                self.op_allocate_local(stack_need, live, ip)
            }

            Instruction::AllocateHeap {
                stack_need,
                heap_need,
                live,
            } => self.op_allocate_heap_local(stack_need, heap_need, live, ip),

            Instruction::Deallocate { n } => self.op_deallocate_local(n, module, ip),

            Instruction::TestHeap { heap_need, live } => {
                self.op_test_heap_local(heap_need, live, ip)
            }

            // --- handlers that touch canonical `self.process.ip` ---
            Instruction::Return => self.with_canonical_dispatch(ip, fcalls, |s| s.op_return()),

            Instruction::Call { arity, label } => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call(arity, label, module))
            }

            Instruction::CallOnly { arity, label } => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call_only(arity, label, module))
            }

            Instruction::CallExt { arity, dest } => {
                self.op_call_ext_local(arity, dest, module, ip, fcalls)
            }

            // --- guard handlers: branch by updating loop-local `ip` ---
            Instruction::IsEqExact { fail, a, b } => {
                self.op_is_eq_exact_local(fail, a, b, module, ip, fcalls)
            }

            Instruction::IsGe { fail, a, b } => self.op_is_ge_local(fail, a, b, module, ip, fcalls),

            Instruction::IsLt { fail, a, b } => self.op_is_lt_local(fail, a, b, module, ip, fcalls),

            Instruction::IsInteger { fail, src } => self.op_is_integer_local(fail, src, module, ip),

            Instruction::IsNil { fail, src } => self.op_is_nil_local(fail, src, module, ip),

            Instruction::IsNonemptyList { fail, src } => {
                self.op_is_nonempty_list_local(fail, src, module, ip)
            }

            Instruction::IsNeExact { fail, a, b } => {
                self.op_is_ne_exact_local(fail, a, b, module, ip, fcalls)
            }

            Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            } => self.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif2(fail, live, bif, a, b, dst, module)
            }),

            Instruction::SelectVal { src, fail, cases } => {
                self.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_select_val(src, fail, cases, module)
                })
            }

            Instruction::GetList { src, hd, tl } => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_get_list(src, hd, tl, module))
            }

            Instruction::PutList { head, tail, dst } => {
                self.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_list(head, tail, dst, module, fcalls_before_instruction)
                })
            }

            Instruction::PutTuple { dst, elements } => {
                self.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_tuple(dst, elements, module, fcalls_before_instruction)
                })
            }

            _ => self.with_canonical_dispatch(ip, fcalls, |s| s.dispatch_cold(instr, module)),
        }
    }

    /// Run a handler that operates on the canonical `self.process.ip` /
    /// `self.process.fcalls`, bridging the loop-locals across it: flush both in,
    /// run the handler, reload the (possibly handler-moved / reduction-charged)
    /// values out. This is the residency-experiment adapter for the handlers that
    /// still address `self.process.ip` directly (branch targets, call/return
    /// frames, cold dispatch) and/or charge BIF reductions into
    /// `self.process.fcalls`. `#[inline(always)]` so the flush/reload folds into
    /// each call site with no extra frame.
    #[inline(always)]
    fn with_canonical_state(
        &mut self,
        ip: &mut usize,
        fcalls: &mut i32,
        f: impl FnOnce(&mut Self) -> Result<DispatchStep, InterpError>,
    ) -> Result<DispatchStep, InterpError> {
        self.process.ip = *ip;
        self.process.fcalls = *fcalls;
        let r = f(self);
        self.retire_paid_call_source_after_transition();
        self.process.retire_uncommitted_native_external_caller(
            self.cur_module.0.as_ref(),
            matches!(
                &r,
                Err(
                    InterpError::ResidentExceptionMaterializationRequested { .. }
                        | InterpError::ResidentExceptionUnwindRequested { .. }
                )
            ),
        );
        *ip = self.process.ip;
        *fcalls = self.process.fcalls;
        r
    }

    #[inline(always)]
    fn with_canonical_dispatch(
        &mut self,
        ip: &mut usize,
        fcalls: &mut i32,
        f: impl FnOnce(&mut Self) -> Result<DispatchStep, InterpError>,
    ) -> Result<(), DispatchStop> {
        match self.with_canonical_state(ip, fcalls, f) {
            Ok(step) => Self::continue_or_stop(step),
            Err(error) => Err(DispatchStop::Error(error)),
        }
    }

    #[inline(always)]
    fn continue_or_stop(step: DispatchStep) -> Result<(), DispatchStop> {
        match step {
            DispatchStep::Continue => Ok(()),
            step => Err(DispatchStop::Step(step)),
        }
    }

    /// Route `call_ext` through the canonical resident dispatch path.
    ///
    /// Lexical arguments cross the live resident stateless-BIF request and
    /// settlement boundary, including yielding append construction.
    #[inline(always)]
    fn op_call_ext_local(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
    ) -> Result<(), DispatchStop> {
        self.with_canonical_dispatch(ip, fcalls, |s| s.op_call_ext(arity, dest, module))
    }

    /// Cold-path instruction dispatch: every opcode the hot dispatcher does not
    /// handle inline. `#[cold]` + `#[inline(never)]` so LLVM never pulls these
    /// ~105 rare arms (and the flip-divergent term Drop/Clone glue they carry)
    /// back into `run`'s hot loop -- the whole point of the C14 split.
    ///
    /// See [`Self::dispatch_instr`]. The full match below is intentionally
    /// exhaustive (it repeats the hot arms too) so it remains a self-contained,
    /// total dispatcher; the hot arms are simply unreachable from here in
    /// practice. Keeping them costs nothing (this function is never on the hot
    /// path) and makes the cold table robust to future hot-set changes.
    #[cold]
    #[inline(never)]
    fn dispatch_cold(
        &mut self,
        instr: &Instruction,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        match instr {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::NifStart
            | Instruction::OnLoad => self.op_marker(module),
            Instruction::DebugLine { live, .. } => self.op_debug_line(module, *live),

            Instruction::NifStartBifIntercept { bif, arity } => {
                match self.op_nif_start_bif_intercept(*bif, *arity) {
                    Err(InterpError::ProcessBifNotHandled) => {
                        self.process.ip += 1;
                        Ok(DispatchStep::Continue)
                    }
                    result => result,
                }
            }

            Instruction::FuncInfo {
                module: fi_module,
                function: fi_function,
                arity: fi_arity,
            } => self.op_func_info(fi_module, fi_function, fi_arity, module),

            Instruction::Move { src, dst } => self.op_move(src, dst, module),

            Instruction::Return => self.op_return(),

            Instruction::Call { arity, label } => self.op_call(arity, label, module),

            Instruction::CallOnly { arity, label } => self.op_call_only(arity, label, module),

            Instruction::CallExt { arity, dest } => self.op_call_ext(arity, dest, module),

            Instruction::CallExtOnly { arity, dest } => self.op_call_ext_only(arity, dest, module),

            Instruction::Allocate { stack_need, live } => {
                self.op_allocate(stack_need, live, module)
            }

            Instruction::AllocateHeap {
                stack_need,
                heap_need,
                live,
            } => self.op_allocate_heap(stack_need, heap_need, live, module),

            Instruction::Deallocate { n } => self.op_deallocate(n, module),

            Instruction::IsEqExact { .. } => {
                unreachable!("selected exact equality is owned by the hot semantic dispatcher")
            }

            Instruction::IsGe { fail, a, b } => self.op_is_ge(fail, a, b, module),

            Instruction::IsLt { fail, a, b } => self.op_is_lt(fail, a, b, module),

            Instruction::IsInteger { fail, src } => self.op_is_integer(fail, src, module),

            Instruction::IsAtom { fail, src } => self.op_is_atom(fail, src, module),

            Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            } => self.op_gc_bif2(fail, live, bif, a, b, dst, module),

            Instruction::GcBif1 {
                fail,
                live,
                bif,
                a,
                dst,
            } => self.op_gc_bif1(fail, live, bif, a, dst, module),

            Instruction::GcBif3 {
                fail,
                live,
                bif,
                a,
                b,
                c,
                dst,
            } => self.op_gc_bif3(fail, live, bif, a, b, c, dst, module),

            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => self.op_bif2(fail, bif, a, b, dst, module),

            Instruction::Bif1 { fail, bif, a, dst } => self.op_bif1(fail, bif, a, dst, module),

            Instruction::Bif3 {
                fail,
                bif,
                a,
                b,
                c,
                dst,
            } => self.op_bif3(fail, bif, a, b, c, dst, module),

            Instruction::Fconv { src, dst } => self.op_fconv(src, dst, module),

            Instruction::FmoveToFReg { src, dst } => self.op_fmove_to_f_reg(src, dst, module),

            Instruction::FmoveFromFReg { src, dst } => self.op_fmove_from_f_reg(src, dst, module),

            Instruction::Fadd { a, b, dst, .. } => self.op_fadd(a, b, dst, module),
            Instruction::Fsub { a, b, dst, .. } => self.op_fsub(a, b, dst, module),
            Instruction::Fmul { a, b, dst, .. } => self.op_fmul(a, b, dst, module),
            Instruction::Fdiv { a, b, dst, .. } => self.op_fdiv(a, b, dst, module),

            Instruction::Fnegate { src, dst, .. } => self.op_fnegate(src, dst, module),

            Instruction::Bif0 { dest, dst } => self.op_bif0(dest, dst, module),

            Instruction::SelectVal { src, fail, cases } => {
                self.op_select_val(src, fail, cases, module)
            }

            Instruction::PutList { head, tail, dst } => {
                self.op_put_list(head, tail, dst, module, self.process.fcalls)
            }

            Instruction::PutTuple { dst, elements } => {
                self.op_put_tuple(dst, elements, module, self.process.fcalls)
            }

            Instruction::GetTupleElement { src, index, dst } => {
                self.op_get_tuple_element(src, index, dst, module)
            }

            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => self.op_is_tagged_tuple(fail, src, arity, tag, module),

            Instruction::IsPid { fail, src } => self.op_is_pid(fail, src, module),

            Instruction::IsList { fail, src } => self.op_is_list(fail, src, module),

            Instruction::IsNil { fail, src } => self.op_is_nil(fail, src, module),

            Instruction::IsAnyNativeRecord { fail, src } => {
                self.op_is_any_native_record(fail, src, module)
            }

            Instruction::IsNativeRecord {
                fail,
                rec,
                module: rec_module,
                name,
            } => self.op_is_native_record(fail, rec, rec_module, name, module),

            Instruction::GetRecordElements {
                fail,
                rec,
                elements,
            } => self.op_get_record_elements(fail, rec, elements, module),

            Instruction::IsRecordAccessible { fail, rec, scope } => {
                self.op_is_record_accessible(fail, rec, scope, module)
            }

            Instruction::GetRecordField {
                fail,
                rec,
                id,
                field,
                dst,
            } => self.op_get_record_field(fail, rec, id, field, dst, module),

            Instruction::PutRecord {
                id,
                src,
                dst,
                updates,
                ..
            } => self.op_put_record(id, src, dst, updates, module),

            Instruction::Swap { a, b } => self.op_swap(a, b, module),

            Instruction::TestHeap { heap_need, live } => self.op_test_heap(heap_need, live, module),

            Instruction::InitYregs { regs } => self.op_init_yregs(regs, module),

            Instruction::Send => self.op_send(module),

            Instruction::LoopRec { fail, dst } => self.op_loop_rec(fail, dst, module),

            Instruction::LoopRecEnd { start } => self.op_loop_rec_end(start, module),

            Instruction::RemoveMessage => self.op_remove_message(module),

            Instruction::Wait { start } => self.op_wait(start, module),

            Instruction::Jump { label } => self.op_jump(label, module),

            Instruction::CaseEnd { src } => self.op_case_end(src, module),

            Instruction::GetHd { src, dst } => self.op_get_hd(src, dst, module),

            Instruction::GetTl { src, dst } => self.op_get_tl(src, dst, module),

            Instruction::GetList { src, hd, tl } => self.op_get_list(src, hd, tl, module),

            Instruction::GetMapElements { fail, src, pairs } => {
                self.op_get_map_elements(fail, src, pairs, module)
            }

            Instruction::HasMapFields { fail, src, keys } => {
                self.op_has_map_fields(fail, src, keys, module)
            }

            Instruction::PutMapAssoc {
                fail,
                src,
                dst,
                live,
                pairs,
            } => self.op_put_map_assoc(fail, src, dst, live, pairs, module),

            Instruction::PutMapExact {
                fail,
                src,
                dst,
                live,
                pairs,
            } => self.op_put_map_exact(fail, src, dst, live, pairs, module),

            Instruction::IsMap { fail, src } => self.op_is_map(fail, src, module),

            Instruction::IsTuple { fail, src } => self.op_is_tuple(fail, src, module),

            Instruction::SelectTupleArity { src, fail, cases } => {
                self.op_select_tuple_arity(src, fail, cases, module)
            }

            Instruction::Trim { words, .. } => self.op_trim(words, module),

            Instruction::UpdateRecord {
                size,
                src,
                dst,
                updates,
            } => self.op_update_record(size, src, dst, updates, module),

            Instruction::WaitTimeout { start, timeout } => {
                self.op_wait_timeout(start, timeout, module)
            }

            Instruction::Timeout => self.op_timeout(module),

            Instruction::IsNonemptyList { fail, src } => {
                self.op_is_nonempty_list(fail, src, module)
            }

            Instruction::BadRecord { src } => self.op_bad_record(src, module),

            Instruction::Catch { y, fail } => self.op_catch(y, fail, module),

            Instruction::CatchEnd { y } => self.op_catch_end(y, module),

            Instruction::Try { y, fail } => self.op_try(y, fail, module),

            Instruction::TryCase { y } => self.op_try_case(y, module),

            Instruction::TryEnd { y } => self.op_try_end(y, module),

            Instruction::Raise { trace, reason } => self.op_raise(trace, reason, module),

            Instruction::MakeFun3(args) => self.op_make_fun3(
                &args.module,
                &args.function,
                &args.arity,
                &args.fun_label,
                &args.num_free,
                &args.dst,
                &args.env,
                &args.index,
                &args.old_index,
                &args.old_uniq,
                module,
            ),

            Instruction::CallFun { arity } => self.op_call_fun(arity, module),

            Instruction::CallFun2 { arity, fun_reg } => self.op_call_fun2(arity, fun_reg, module),

            Instruction::CallFunLast { arity, dealloc } => {
                self.op_call_fun_last(arity, dealloc, module)
            }

            Instruction::CallFun2Last {
                arity,
                fun_reg,
                dealloc,
            } => self.op_call_fun2_last(arity, fun_reg, dealloc, module),

            Instruction::Apply { arity } => self.op_apply(arity, module),

            Instruction::ApplyLast { arity, dealloc } => self.op_apply_last(arity, dealloc, module),

            Instruction::TestArity { fail, src, arity } => {
                self.op_test_arity(fail, src, arity, module)
            }

            Instruction::RecvMarkerReserve { dst } => self.op_recv_marker_reserve(dst, module),

            Instruction::RecvMarkerBind { marker, reference } => {
                self.op_recv_marker_bind(marker, reference, module)
            }

            Instruction::RecvMarkerClear { reference } => {
                self.op_recv_marker_clear(reference, module)
            }

            Instruction::RecvMarkerUse { reference } => self.op_recv_marker_use(reference, module),

            Instruction::BsStartMatch3 { mode, src, dst, .. } => {
                self.op_bs_start_match3(mode, src, dst, module)
            }
            Instruction::BsStartMatch4 { mode, src, dst, .. } => {
                self.op_bs_start_match4(mode, src, dst, module)
            }

            Instruction::BsGetTail { src, dst, .. } => self.op_bs_get_tail(src, dst, module),

            Instruction::BsMatch {
                fail,
                ctx,
                commands,
            } => self.op_bs_match(fail, ctx, commands, module),

            Instruction::BsGetPosition { ctx, dst, .. } => {
                self.op_bs_get_position(ctx, dst, module)
            }

            Instruction::BsSetPosition { ctx, pos } => self.op_bs_set_position(ctx, pos, module),

            Instruction::BsCreateBin {
                fail,
                live,
                dst,
                segments,
                ..
            } => self.op_bs_create_bin(fail, live, dst, segments, module),

            Instruction::BsSkipBits2 {
                fail,
                ms,
                size,
                unit,
            } => self.op_bs_skip_bits2(fail, ms, size, unit, module),

            Instruction::BsTestTail2 { fail, ms, bits } => {
                self.op_bs_test_tail2(fail, ms, bits, module)
            }

            Instruction::BsMatchString {
                fail,
                ms,
                bits,
                string,
            } => self.op_bs_match_string(fail, ms, bits, string, module),

            Instruction::BsGetBinary2 {
                fail,
                ms,
                size,
                size_all,
                unit,
                dst,
                ..
            } => self.op_bs_get_binary2(fail, ms, size, size_all, unit, dst, module),

            Instruction::BsGetInteger2 {
                fail,
                ms,
                size,
                unit,
                flags,
                dst,
                ..
            } => self.op_bs_get_integer2(fail, ms, size, unit, flags, dst, module),

            Instruction::BsGetFloat2 {
                fail,
                ms,
                size,
                unit,
                flags,
                dst,
                ..
            } => self.op_bs_get_float2(fail, ms, size, unit, flags, dst, module),

            Instruction::BsGetUtf8 { fail, ms, dst } => self.op_bs_get_utf8(fail, ms, dst, module),

            Instruction::BsSkipUtf8 { fail, ms } => self.op_bs_skip_utf8(fail, ms, module),

            Instruction::BsSkipUtf16 { fail, ms, flags } => {
                self.op_bs_skip_utf16(fail, ms, flags, module)
            }

            Instruction::BsSkipUtf32 { fail, ms, flags } => {
                self.op_bs_skip_utf32(fail, ms, flags, module)
            }

            Instruction::BsGetUtf16 {
                fail,
                ms,
                flags,
                dst,
            } => self.op_bs_get_utf16(fail, ms, flags, dst, module),

            Instruction::BsGetUtf32 {
                fail,
                ms,
                flags,
                dst,
            } => self.op_bs_get_utf32(fail, ms, flags, dst, module),

            Instruction::BsInitWritable => self.op_bs_init_writable(module),

            Instruction::IsNeExact { .. } => {
                unreachable!("selected exact inequality is owned by the hot semantic dispatcher")
            }

            Instruction::IsEq { fail, a, b } => self.op_is_eq(fail, a, b, module),

            Instruction::IsNe { fail, a, b } => self.op_is_ne(fail, a, b, module),

            Instruction::IsFloat { fail, src } => self.op_is_float(fail, src, module),

            Instruction::IsNumber { fail, src } => self.op_is_number(fail, src, module),

            Instruction::IsReference { fail, src } => self.op_is_reference(fail, src, module),

            Instruction::IsPort { fail, src } => self.op_is_port(fail, src, module),

            Instruction::IsBinary { fail, src } => self.op_is_binary(fail, src, module),

            Instruction::IsFunction { fail, src } => self.op_is_function(fail, src, module),

            Instruction::IsFunction2 { fail, src, arity } => {
                self.op_is_function2(fail, src, arity, module)
            }

            Instruction::IsBoolean { fail, src } => self.op_is_boolean(fail, src, module),

            Instruction::IsBitstring { fail, src } => self.op_is_bitstring(fail, src, module),

            Instruction::Badmatch { src } => self.op_badmatch(src, module),

            Instruction::RawRaise => self.op_raw_raise(module),

            Instruction::BuildStacktrace => self.op_build_stacktrace(module),

            Instruction::TryCaseEnd { src } => self.op_try_case_end(src, module),

            Instruction::IfEnd => self.op_if_end(module),
        }
    }

    /// Advance a metadata marker, or settle the exact retained local provider
    /// at its callee entry before executing the bytecode fallback.
    fn op_marker(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if self.debugger_entry_pending() {
            let owner = self.cur_module.owner().dispatch_borrow();
            self.finish_debugger_entry(&owner)?;
        }
        if let Some(holder) = self.process.gates.resident_stateless_bif().as_ref()
            && holder.resume_ip == self.process.ip
            && holder.target == ResidentBifTarget::RuntimeDebuggerNotify
        {
            let owner = self.cur_module.owner().dispatch_borrow();
            if !holder.owner.same_dispatch_owner(&owner) {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            }
            let function = owner
                .function_at_ip(self.process.ip)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let entry = function.entry;
            let arity = function.arity;
            return self
                .try_intercept_local_runtime_debugger(arity, entry, self.process.ip)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        }
        if let Some(holder) = self.process.gates.resident_stateless_bif().as_ref()
            && holder.resume_ip == self.process.ip
            && holder.site == ResidentStatelessBifSite::NifStartBifIntercept
        {
            let ResidentBifTarget::Stateless(bif) = holder.target else {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if !holder.owner.same_dispatch_owner(&owner) {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            }
            let function = owner
                .function_at_ip(self.process.ip)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let arity = function.arity;
            let entry = function.entry;
            if resolve_label(&self.cur_module, entry)? != self.process.ip
                || self.local_public_bif(arity, entry, self.process.ip) != Some(bif)
            {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            }
            self.cur_module
                .activated_module()
                .record_function_coverage_at_entry_ip(self.process.ip);
            match self.op_nif_start_bif_intercept(bif, arity) {
                Err(InterpError::ProcessBifNotHandled) => {
                    self.process.ip += 1;
                    return Ok(DispatchStep::Continue);
                }
                result => return result,
            }
        }
        if matches!(
            self.cur_module.instructions.get(self.process.ip),
            Some(Instruction::Label { .. })
        ) {
            self.cur_module
                .activated_module()
                .record_function_coverage_at_entry_ip(self.process.ip);
        } else if matches!(
            self.cur_module.instructions.get(self.process.ip),
            Some(Instruction::Line { .. })
        ) {
            self.cur_module
                .activated_module()
                .record_line_coverage_at_ip(self.process.ip);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    fn op_nif_start_bif_intercept(
        &mut self,
        bif: BifRef,
        arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        if let Some(idx) = self.bif_table.process_bif_index(bif) {
            if let Some(ctx) = self.proc_ctx.as_deref()
                && ctx.process_bif_table.rustler_call(idx).is_some()
                && exact_loaded_resource_call_route(
                    ctx.process_bif_table,
                    idx,
                    self.cur_module.owner().activated_module(),
                    ctx,
                )
                .is_none()
            {
                // Linking a callback does not replace the wrapper stub until
                // this exact generation commits load_nif. Execute its original
                // fallback, including the wrapper's chosen exception reason.
                self.process.ip += 1;
                return Ok(DispatchStep::Continue);
            }
            let selected = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.process_bif_table.selected_index(idx))
                .ok_or(InterpError::UnsupportedInstruction {
                    opcode: 0,
                    name: "selected_nif_start_legacy_process_bif",
                })?;
            return self.dispatch_direct_process_bif_x_prefix(
                selected,
                ResidentStatelessBifSite::NifStartBifIntercept,
                Register::X(0),
                Label::NO_FAIL,
                true,
                self.cur_module.owner().dispatch_borrow(),
                arity as usize,
                None,
            );
        }
        self.process.prepare_resident_stateless_bif_x_prefix(
            bif,
            ResidentStatelessBifSite::NifStartBifIntercept,
            Register::X(0),
            Label::NO_FAIL,
            true,
            self.cur_module.owner().dispatch_borrow(),
            arity as usize,
        )?;
        self.finish_resident_stateless_bif_replay()
    }

    /// func_info {module, function, arity} -- raise function_clause.
    ///
    /// In the C BEAM, `func_info` is the fall-through target when no
    /// clause of a multi-clause function matches (e.g. `select_val`'s
    /// default label). Reaching it means no clause matched, which in BEAM
    /// is a `function_clause` error.
    ///
    /// OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`.
    /// Semantics: `c_p->freason = EXC_FUNCTION_CLAUSE; goto find_func_info;`
    ///
    /// Opcode helper for [`Instruction::FuncInfo`].
    fn op_func_info(
        &mut self,
        fi_module: &ModuleAtomIndex,
        fi_function: &ModuleAtomIndex,
        fi_arity: &u32,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let _ = (fi_module, fi_function, module);
            let arity =
                usize::try_from(*fi_arity).map_err(|_| InterpError::MalformedLexicalOperand)?;
            Err(self
                .process
                .request_function_clause_materialization(arity)
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
        }
    }

    /// OTP collapses return-to frames only for the same trace session.
    fn selected_tail_chain_has_return_to(call_stack: &[ReturnFrame], session_id: u64) -> bool {
        for frame in call_stack.iter().rev() {
            if frame.return_trace.as_ref().is_some_and(|mark| {
                mark.routes
                    .iter()
                    .any(|route| route.session_id == session_id && route.return_to)
            }) {
                return true;
            }
            if frame.return_ip != TAIL_TRACE_RETURN_SENTINEL
                && frame.return_ip != APPLY_FUN_RETURN_SENTINEL
            {
                break;
            }
        }
        false
    }

    /// Whether the next instruction must run the full per-instruction checks.
    /// A clear word means no gated condition holds; debug builds prove it.
    #[inline(always)]
    fn instruction_is_gated(&mut self) -> bool {
        #[cfg(feature = "test-observability")]
        if dispatch_observation::all_slow() {
            return true;
        }
        if self.process.gates.bits() == 0 {
            debug_assert_eq!(
                self.process.dispatch_obligations(),
                0,
                "a dispatch obligation holds with its gate clear"
            );
            return false;
        }
        self.process.refresh_dispatch_obligations();
        true
    }

    /// A normal native result reached its exact caller CP. The frame retains
    /// all frozen event authority while X0 remains under the full inventory.
    fn selected_native_trace_completion_ready(&self, ip: usize) -> bool {
        let frame_mark = self
            .process
            .call_stack
            .last()
            .and_then(|frame| frame.return_trace.as_ref());
        let pending_mark = self
            .process
            .selected_call_trace
            .as_ref()
            .filter(|holder| {
                matches!(holder.purpose, SelectedCallTracePurpose::Return { frame_depth, .. }
                if frame_depth == self.process.call_stack.len())
            })
            .and_then(|holder| holder.armed_return_trace.as_ref());
        frame_mark
            .or(pending_mark)
            .and_then(|mark| mark.native_origin.as_ref())
            .is_some_and(|origin| {
                !origin.tail
                    && origin.ip.checked_add(1) == Some(ip)
                    && origin.owner.same_owner(self.cur_module.owner())
            })
    }

    /// Retain the frame and sole return value until every session publishes.
    /// No caller stack, CP, module or X register changes on a pending service.
    fn selected_return_trace_preflight(&mut self) -> Result<(), InterpError> {
        let depth = self.process.call_stack.len();
        if let Some(holder) = self.process.selected_call_trace.as_ref() {
            if !matches!(holder.purpose, SelectedCallTracePurpose::Return { frame_depth, .. }
                if frame_depth == depth)
                || holder.resume_ip != self.process.ip
            {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
        } else if !self
            .process
            .call_stack
            .last()
            .and_then(|frame| frame.return_trace.as_ref())
            .is_some_and(|mark| {
                mark.routes
                    .iter()
                    .any(|route| route.return_from || route.return_to)
            })
        {
            return Ok(());
        }
        self.selected_return_trace_service()
    }

    // Keep the cold holder and emission frame out of ordinary untraced returns.
    #[inline(never)]
    fn selected_return_trace_service(&mut self) -> Result<(), InterpError> {
        let depth = self.process.call_stack.len();
        if let Some(holder) = self.process.selected_call_trace.as_ref() {
            if !matches!(holder.purpose, SelectedCallTracePurpose::Return { frame_depth, .. }
                if frame_depth == depth)
                || holder.resume_ip != self.process.ip
            {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
        } else {
            let Some(mark) = self
                .process
                .call_stack
                .last()
                .and_then(|frame| frame.return_trace.as_ref())
            else {
                return Ok(());
            };
            if !mark
                .routes
                .iter()
                .any(|route| route.return_from || route.return_to)
            {
                return Ok(());
            }
            let frozen = mark
                .routes
                .iter()
                .find_map(|route| route.mark.as_ref())
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            let provider_generation = frozen.provider_generation();
            if mark
                .routes
                .iter()
                .filter_map(|route| route.mark.as_ref())
                .any(|route| route.provider_generation() != provider_generation)
            {
                return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
            }
            let (module, function, arity) = frozen.callee_mfa();
            let needs_value = mark.routes.iter().any(|route| route.return_from);
            let current = self.cur_module.owner().dispatch_borrow();
            let caller = if let Some(origin) = mark.native_bif_tail_origin() {
                // OTP call_light_bif_only dispatches a traced BIF as a normal
                // call, then returns through the original wrapper instruction.
                // A BEAM handoff clears this origin before installing its mark.
                if !origin.owner.same_owner(self.cur_module.owner()) {
                    return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
                }
                let function = current
                    .function_at_ip(origin.ip)
                    .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
                Some((
                    current.atom(current.name).atom().clone(),
                    current.atom(function.name).atom().clone(),
                    function.arity,
                ))
            } else {
                self.process
                    .call_stack
                    .iter()
                    .rev()
                    .find(|frame| {
                        frame.return_ip != TAIL_TRACE_RETURN_SENTINEL
                            && frame.return_ip != APPLY_FUN_RETURN_SENTINEL
                    })
                    .and_then(|frame| {
                        let owner = frame
                            .return_module
                            .as_ref()
                            .map(|owner| owner.dispatch_borrow());
                        let caller = owner.as_ref().unwrap_or(&current);
                        caller.function_at_ip(frame.return_ip).map(|function| {
                            (
                                caller.atom(caller.name).atom().clone(),
                                caller.atom(function.name).atom().clone(),
                                function.arity,
                            )
                        })
                    })
            };
            let generation = self
                .process
                .next_selected_call_trace_generation
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            let slot = SelectedCallTraceEvaluationOwner::reserve(self.process.ip)?;
            // All admission checks precede the move of the frame's sole marks.
            let mark = self
                .process
                .call_stack
                .last_mut()
                .and_then(|frame| frame.return_trace.take())
                .expect("return admission retains the exact frame marks");
            self.process.next_selected_call_trace_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            self.process.selected_call_trace = Some(SelectedCallTraceEvaluationOwner::publish(
                slot,
                SelectedCallTraceEvaluationHolder {
                    purpose: SelectedCallTracePurpose::Return {
                        frame_depth: depth,
                        caller,
                        return_to_phase: false,
                    },
                    generation,
                    resume_ip: self.process.ip,
                    provider_generation,
                    tracee: self.process.pid.clone(),
                    module,
                    function,
                    arity,
                    routes: Vec::new(),
                    supports_exception_trace: true,
                    include_global: false,
                    tail_call: false,
                    caller_mfa: None,
                    process_dump: Vec::new(),
                    caller_line: None,
                    stack_frames: Vec::new(),
                    next_route: 0,
                    workspace: None,
                    pending_emission: None,
                    meta_callback: None,
                    meta_probe_accepted: false,
                    armed_return_trace: Some(mark),
                    arguments_source: needs_value
                        .then(|| SelectedCallTraceSource::AwaitingDetach(self.process.x_regs[0])),
                    exact_inputs: None,
                    source_cache: Default::default(),
                    expression_result: None,
                    primitive: None,
                },
            ));
        }
        loop {
            let holder = self
                .process
                .selected_call_trace
                .as_mut()
                .expect("pending return owns its source and exact frame marks");
            let holder: &mut SelectedCallTraceEvaluationHolder = holder;
            if holder.pending_emission.is_some() {
                return Err(InterpError::SelectedCallTraceEmissionRequested {
                    request: SelectedCallTraceEmissionRequest::prepare(holder)?,
                });
            }
            if holder
                .arguments_source
                .as_ref()
                .is_some_and(|source| !matches!(source, SelectedCallTraceSource::Ready(_)))
            {
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                });
            }
            let marks = holder
                .armed_return_trace
                .as_ref()
                .expect("pending return owns its frame marks");
            if holder.next_route == marks.routes.len() {
                // Dropping the canonical source happens outside any transaction.
                if let Some(origin) = marks.native_origin.as_ref()
                    && self
                        .process
                        .gates
                        .selected_completed_call_trace_entry()
                        .as_ref()
                        .is_some_and(|entry| entry.generation == origin.generation)
                {
                    *self.process.gates.selected_completed_call_trace_entry_mut() = None;
                }
                let vm = self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.vm_registries)
                    .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
                let profiles = &mut self
                    .process
                    .selected_call_trace
                    .as_mut()
                    .expect("completed return retains its holder")
                    .armed_return_trace
                    .as_mut()
                    .expect("completed return retains its mark")
                    .profile_returns;
                dreamvm_bif_erlang::trace::restore_selected_call_profiles(
                    vm,
                    &self.process.pid,
                    profiles,
                    self.proc_ctx
                        .as_deref()
                        .and_then(|ctx| ctx.term_context)
                        .expect("profile accounting retains its current process heap")
                        .committed_allocation_words(),
                );
                self.process.clear_selected_call_trace();
                return Ok(());
            }
            let vm = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.vm_registries)
                .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
            let SelectedCallTracePurpose::Return {
                caller,
                return_to_phase,
                ..
            } = &mut holder.purpose
            else {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            };
            // OTP pushes each session's terminal frames above the prior session.
            let route = &marks.routes[marks.routes.len() - 1 - holder.next_route];
            let frozen = route
                .mark
                .as_ref()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            let silent = route.purpose
                == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Ordinary
                && dreamvm_bif_erlang::trace::selected_session_process_flags(
                    vm,
                    route.session_id,
                    &holder.tracee,
                )
                .is_some_and(|flags| flags & dreamvm_trace::flags::TRACE_SILENT != 0);
            let event = if silent {
                None
            } else if *return_to_phase {
                if route.return_to {
                    caller
                        .as_ref()
                        .map(|caller| frozen.return_to_event(holder.tracee.clone(), caller))
                } else {
                    None
                }
            } else if route.return_from {
                let Some(SelectedCallTraceSource::Ready(value)) = holder.arguments_source.as_ref()
                else {
                    return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
                };
                Some(frozen.return_from_event(holder.tracee.clone(), value.clone()))
            } else {
                None
            };
            if let Some((destination, recipe)) = event {
                holder.pending_emission = Some(SelectedCallTracePendingEmission {
                    meta_probe: false,
                    flags: frozen.flags(),
                    destination,
                    recipe,
                });
            } else if *return_to_phase {
                holder.next_route += 1;
                *return_to_phase = false;
            } else {
                *return_to_phase = true;
            }
        }
    }

    /// return
    /// Opcode helper for [`Instruction::Return`].
    fn op_return(&mut self) -> Result<DispatchStep, InterpError> {
        if let Some(bank) = self
            .process
            .call_stack
            .last()
            .and_then(|frame| frame.debugger_saved_x)
            && self
                .process
                .x_regs
                .try_reserve(bank.live.saturating_sub(self.process.x_regs.len()))
                .is_err()
        {
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        self.selected_return_trace_preflight()?;
        match self.process.pop_return_frame() {
            Some(mut frame) => {
                if let Some(mark) = frame.return_trace.as_mut() {
                    if !mark.profile_returns.is_empty() {
                        let vm = self
                            .proc_ctx
                            .as_deref()
                            .and_then(|ctx| ctx.vm_registries)
                            .expect("profiled return retains its exact running VM");
                        dreamvm_bif_erlang::trace::restore_selected_call_profiles(
                            vm,
                            &self.process.pid,
                            &mut mark.profile_returns,
                            self.proc_ctx
                                .as_deref()
                                .and_then(|ctx| ctx.term_context)
                                .expect("profile accounting retains its current process heap")
                                .committed_allocation_words(),
                        );
                    }
                    if let Some(origin) = mark.native_origin.as_ref()
                        && self
                            .process
                            .gates
                            .selected_completed_call_trace_entry()
                            .as_ref()
                            .is_some_and(|entry| entry.generation == origin.generation)
                    {
                        *self.process.gates.selected_completed_call_trace_entry_mut() = None;
                    }
                }
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                    if let Some(sentinel) = frame.resident_ets_fold {
                        if sentinel.call_depth != self.process.call_stack.len() {
                            return Err(InterpError::EtsSettlementFailed(
                                ResidentEtsFailure::StaleRequest,
                            ));
                        }
                        self.process.y_top = frame.caller_y_top;
                        self.process.restore_stack_words(frame.caller_stack_words);
                        if let Some(caller_module) = frame.return_module {
                            drop(self.cur_module.replace(caller_module));
                        }
                        self.process
                            .finish_ets_fold_callback(sentinel.generation, self.process.x_regs[0])
                            .map_err(InterpError::EtsSettlementFailed)?;
                        self.process.scrub_unrestorable_y_tail();
                        return Ok(DispatchStep::Continue);
                    }
                    // `apply_fun` barrier: closure body finished. Route through
                    // `return_terminal` (resume the HO continuation if pending,
                    // else Halt) -- the same terminal the trap+resume empty-stack
                    // path reaches.
                    return self.return_terminal();
                }
                if frame.return_ip == TAIL_TRACE_RETURN_SENTINEL {
                    // A `[local]`-breakpointed TAIL call (`op_call_only` /
                    // `call_ext_only`) inserted this trace-only frame. Fire
                    // `return_from` for the tail-called callee, then (if the
                    // process carries `return_to`) `return_to` for the real
                    // continuation below -- OTP orders `return_from` before
                    // `return_to`. Finally re-return through the REAL caller
                    // frame so the tail call's continuation is reached and the
                    // trace frame is invisible to control flow. The y_top /
                    // module restore is owned by the real frame -- this frame
                    // touches neither.

                    return self.op_return();
                }
                // Per-Return trace (companion to `tail_return`). The tail trace
                // fires from `tail_return_step` (BIF-tail-pop, call_ext_only
                // post-handle); this fires from the regular `Return` opcode
                // (non-tail call unwinding). Together they cover every
                // call_stack pop the dispatcher does, surfacing the
                // cross-module-return chain when iter 43-class diagnostics
                // need it. Enable with: DREAM_LOG=dreamvm_interp::return=trace
                tracing::trace!(
                    target: "dreamvm_interp::return",
                    pid = self.process.pid.id(),
                    from = self.cur_module.module_name().as_str(),
                    from_ip = self.process.ip,
                    to_ip = frame.return_ip,
                    to_mod = frame
                        .return_module
                        .as_ref()
                        .map(|m| m.module().module_name().as_str()),
                    "return",
                );
                if let Some(bank) = frame.debugger_saved_x {
                    if self.process.x_regs.len() < bank.live {
                        self.process
                            .x_regs
                            .resize(bank.live, self.process.nil_value());
                    }
                    for index in 0..bank.live {
                        self.process.x_regs[index] = self.process.y_stack[bank.start + index];
                    }
                    self.process.record_gc_live(
                        u32::try_from(bank.live).expect("validated debugger X extent"),
                    );
                }
                self.process.ip = frame.return_ip;
                // Restore the caller's Y-stack watermark. In OTP, the CP stored on
                // the stack between frames ensures E is always rewound to the caller's
                // frame boundary on Deallocate+return. DREAM separates the CP into
                // `call_stack`, so `Deallocate N` only moves `y_top` by N -- which is
                // wrong when the callee's final frame differs in size from what the
                // tail-call path left (the `call_last K < frame_size` bug). Restoring
                // `caller_y_top` here gives DREAM the same semantic as OTP's CP unwind.
                self.process.y_top = frame.caller_y_top;
                self.process.restore_stack_words(frame.caller_stack_words);
                self.process.scrub_unrestorable_y_tail();

                // O1: emit `return_from` when this frame was armed by a
                // `{return_trace}` / `{exception_trace}` match-spec action on
                // the call. OTP: `erts_trace_return` (`erl_trace.c:1062`) fires
                // `{trace, Pid, return_from, {M,F,Arity}, RetVal}` BEFORE the
                // `return_to` event. The return value is X[0].
                // The frame's trace mark (if any) drives BOTH `return_from` (for
                // the callee, fired now) and `return_to` (for the caller, fired
                // after the module switch below). Bound once so both consumers
                // share it.
                let _return_mark = frame.return_trace;

                let native_caller = frame.native_caller.take();
                // Cross-module return: switch self.cur_module back to the caller's module.
                if let Some(caller_module) = frame.return_module {
                    drop(self.cur_module.replace(caller_module));
                }

                // Chain B: emit `return_to` ONLY when the frame just popped was
                // armed at its call site -- i.e. the callee carried a `[local]`
                // call-trace breakpoint AND the process had the `return_to`
                // flag. OTP gates this the same way: the `beam_return_to_trace`
                // marker is pushed at the call to a locally-breakpointed
                // function (`beam_bp.c:1221`), so a return from an untraced
                // frame never fires `return_to` even while the flag is set
                // (`erts_trace_return_to`, `erl_trace.c:1038`). The reported MFA
                // is the CALLER (the function being returned TO), resolved at the
                // restored return IP in the now-active caller module.
                if let Some(attachment) = native_caller
                    && let Some(request) = self
                        .process
                        .restore_native_external_caller(attachment, self.cur_module.owner())
                {
                    return Err(InterpError::NativeLocalCallEntryRequested(request));
                }
            }
            None => return self.return_terminal(),
        };
        if self.preemptible
            && P::ALLOW_PREEMPTION
            && P::YieldStrategy::should_yield(self.process.fcalls)
        {
            // OTP DISPATCH_RETURN saves X0 after restoring the caller's CP.
            *self.process.gates.debugger_x_context_mut() = Some(SavedDebuggerXContext {
                owner: Arc::clone(&self.cur_module.owner().record),
                ip: self.process.ip,
                live: 1,
            });
            self.drain_admitted_stop_signals()?;
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        Ok(DispatchStep::Continue)
    }

    /// Run the local-call trace seam for a call into the function at
    /// `target_ip` in `self.cur_module`: bump call_count / call_time /
    /// call_memory, then (if this process carries trace flags) emit the
    /// `{trace, Pid, call, {M,F,Args}}` event subject to the MFA's match spec.
    ///
    /// Returns `Some(mark)` when the match spec ran `{return_trace}` /
    /// `{exception_trace}` so the caller can arm `return_from` -- the non-tail
    /// form (`op_call`) hangs it on the return frame it pushes; the tail form
    /// (`op_call_only`) inserts a [`TAIL_TRACE_RETURN_SENTINEL`] trace frame.
    ///
    /// Shared between the local NON-tail `call` and the local TAIL
    /// `call_only` / `call_last` opcodes. Both compile to a jump into a label
    /// in `cur_module`, and OTP's `local` breakpoint (`dbg:tpl`, the most
    /// common form) fires on EVERY call into the patterned MFA regardless of
    /// the tail/non-tail distinction. OTP: the generic `call` breakpoint
    /// (`beam_bp.c::erts_generic_breakpoint`) under the same `erts_call_trace`
    /// gating (`erl_trace.c:1173`).
    ///
    /// HOT-PATH GATE: every allocation here (the two MFA name strings, the
    /// O(n) `function_at_ip` scan, the args `Vec`) feeds only tracing /
    /// counting and is skipped entirely when no call_count/time/memory session
    /// is active AND this process has no trace flags -- the `fib`/`sieve`
    /// recursion spine pays nothing. OTP gets this free from its per-code
    /// breakpoint bit; DREAM gates on the VM-level counters.
    fn resolve_selected_call_input(
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        path: SelectedTraceInputPathId,
        arity: usize,
    ) -> Result<(SelectedCallTraceInput, u32), SelectedCallTraceInputFailure> {
        use selected_receive_trace_match::{
            SelectedReceiveTraceInputPathClassifier as Classifier,
            SelectedReceiveTraceInputPathProgress as Progress,
            SelectedReceiveTraceInputPathRejection as Rejection,
            SelectedReceiveTraceInputRoot as Root,
        };
        let mut classifier = Classifier::for_call(path, arity);
        let mut charged = 0u32;
        let path = loop {
            match classifier.resume(workspace, 64) {
                Ok(Progress::Pending { work_charged }) => {
                    charged =
                        charged.saturating_add(u32::try_from(work_charged).unwrap_or(u32::MAX));
                }
                Ok(Progress::Ready { path, work_charged }) => {
                    charged =
                        charged.saturating_add(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    break path;
                }
                Err(Rejection::Storage) => return Err(SelectedCallTraceInputFailure::Storage),
                Err(_) => return Err(SelectedCallTraceInputFailure::Invalid),
            }
        };
        let mut input = match path.root() {
            Root::ArgumentList(index) => SelectedCallTraceInput::ArgumentList(index),
            Root::Argument(_) => SelectedCallTraceInput::Argument,
            Root::SelfPid => SelectedCallTraceInput::SelfPid,
            Root::CallerMfa => SelectedCallTraceInput::CallerMfa,
            Root::ProcessDump => SelectedCallTraceInput::ProcessDump,
            Root::NodeName | Root::FromOrUndefined | Root::Message => {
                return Err(SelectedCallTraceInputFailure::Invalid);
            }
        };
        for step in path.nested_steps() {
            input = match (input, step) {
                (SelectedCallTraceInput::CallerMfa, SelectedTraceInputPathStep::Child(0)) => {
                    SelectedCallTraceInput::CallerModule
                }
                (SelectedCallTraceInput::CallerMfa, SelectedTraceInputPathStep::Child(1)) => {
                    SelectedCallTraceInput::CallerFunction
                }
                (SelectedCallTraceInput::CallerMfa, SelectedTraceInputPathStep::Child(2)) => {
                    SelectedCallTraceInput::CallerArity
                }
                _ => return Err(SelectedCallTraceInputFailure::Invalid),
            };
        }
        Ok((input, charged))
    }

    fn settle_rootless_selected_call_semantic(
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        request: SelectedTraceSemanticRequest,
        holder: &SelectedCallTraceEvaluationHolder,
    ) -> (dreamvm_ets::SelectedTraceSemanticReply, u32, bool) {
        let mut allocation_retry = false;
        let result = (|| {
            let arity = holder.arity as usize;
            match request.operation() {
                SelectedTraceSemanticOperation::Describe { input } => {
                    let (input, charged) =
                        match Self::resolve_selected_call_input(workspace, input, arity) {
                            Ok(input) => input,
                            Err(failure) => {
                                allocation_retry =
                                    matches!(failure, SelectedCallTraceInputFailure::Storage);
                                return (request.reply_rejected(), 1);
                            }
                        };
                    let shape = match input {
                        SelectedCallTraceInput::ArgumentList(index) if index == arity => {
                            SelectedTraceValueShape::Nil
                        }
                        SelectedCallTraceInput::ArgumentList(index) if index < arity => {
                            SelectedTraceValueShape::Cons
                        }
                        SelectedCallTraceInput::SelfPid => {
                            SelectedTraceValueShape::Pid(holder.tracee.to_erly().clone())
                        }
                        SelectedCallTraceInput::CallerMfa => match &holder.caller_mfa {
                            Some(_) => SelectedTraceValueShape::Tuple { arity: 3 },
                            None => SelectedTraceValueShape::Atom(Atom::known("undefined")),
                        },
                        SelectedCallTraceInput::CallerModule
                        | SelectedCallTraceInput::CallerFunction
                        | SelectedCallTraceInput::CallerArity => {
                            let Some((module, function, arity)) = &holder.caller_mfa else {
                                return (request.reply_rejected(), charged);
                            };
                            match input {
                                SelectedCallTraceInput::CallerModule => {
                                    SelectedTraceValueShape::Atom(module.clone())
                                }
                                SelectedCallTraceInput::CallerFunction => {
                                    SelectedTraceValueShape::Atom(function.clone())
                                }
                                _ => SelectedTraceValueShape::Small(i64::from(*arity)),
                            }
                        }
                        SelectedCallTraceInput::ProcessDump => SelectedTraceValueShape::Binary {
                            bit_len: u64::try_from(holder.process_dump.len())
                                .unwrap_or(u64::MAX)
                                .saturating_mul(8),
                        },
                        SelectedCallTraceInput::ArgumentList(_)
                        | SelectedCallTraceInput::Argument => {
                            return (request.reply_rejected(), charged);
                        }
                    };
                    (request.reply_shape(shape), charged)
                }
                SelectedTraceSemanticOperation::ExactInputLiteral { input, literal } => {
                    let (input, charged) =
                        match Self::resolve_selected_call_input(workspace, input, arity) {
                            Ok(input) => input,
                            Err(failure) => {
                                allocation_retry =
                                    matches!(failure, SelectedCallTraceInputFailure::Storage);
                                return (request.reply_rejected(), 1);
                            }
                        };
                    let exact = match (input, workspace.program_node_shape(literal)) {
                        (
                            SelectedCallTraceInput::ArgumentList(index),
                            Some(SelectedTraceProgramNodeShape::Nil),
                        ) => index == arity,
                        _ => return (request.reply_rejected(), charged),
                    };
                    (request.reply_boolean(exact), charged)
                }
                SelectedTraceSemanticOperation::EvaluateBody { recipe } => {
                    let mut pending = Vec::new();
                    if pending.try_reserve(1).is_err() {
                        allocation_retry = true;
                        return (request.reply_rejected(), 1);
                    }
                    pending.push(recipe);
                    let mut charged = 0u32;
                    let mut exception_trace = false;
                    while let Some(recipe) = pending.pop() {
                        charged = charged.saturating_add(1);
                        let Some(recipe) = workspace.value_recipe(recipe) else {
                            return (request.reply_rejected(), charged);
                        };
                        match recipe.opcode {
                            SelectedTraceValueRecipeOpcode::PortableTrue
                                if recipe.operands.is_empty() => {}
                            SelectedTraceValueRecipeOpcode::Call(
                                SelectedTraceCallOpcode::ExceptionTrace,
                            ) if recipe.operands.is_empty() => {
                                exception_trace = true;
                            }
                            SelectedTraceValueRecipeOpcode::Sequence
                                if !recipe.operands.is_empty() =>
                            {
                                if pending.try_reserve(recipe.operands.len()).is_err() {
                                    allocation_retry = true;
                                    return (request.reply_rejected(), charged);
                                }
                                pending.extend(recipe.operands.iter().rev().copied());
                            }
                            _ => return (request.reply_rejected(), charged),
                        }
                    }
                    (
                        request.reply_body(SelectedTraceBodyOutcome {
                            emit: true,
                            result_slot: None,
                            return_trace: exception_trace,
                            exception_trace,
                            silent: None,
                            flag_actions: Vec::new().into_boxed_slice(),
                        }),
                        charged.max(1),
                    )
                }
                SelectedTraceSemanticOperation::ExactInputs { .. }
                | SelectedTraceSemanticOperation::MapLookup { .. }
                | SelectedTraceSemanticOperation::EvaluateGuard { .. } => {
                    (request.reply_rejected(), 1)
                }
            }
        })();
        (result.0, result.1, allocation_retry)
    }

    /// Capture caller metadata from the same original process stack.
    #[allow(clippy::type_complexity)]
    fn capture_selected_call_context(
        &self,
        tail_call: bool,
    ) -> Result<(Option<(Atom, Atom, u32)>, Vec<u8>), InterpError> {
        self.process
            .capture_selected_context(&self.cur_module.owner().dispatch_borrow(), tail_call)
    }

    /// Capture logical continuation metadata before the trace body executes.
    /// The depth comes from the immutable program's OTP compilation option.
    fn capture_selected_call_frames(
        &self,
        tail_call: bool,
        cap: usize,
    ) -> Result<
        (
            Option<ResidentStacktraceFrame>,
            Vec<ResidentStacktraceFrame>,
        ),
        InterpError,
    > {
        if self.process.has_retained_native_callers() {
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: false,
            });
        }
        let current = self.cur_module.owner().dispatch_borrow();
        let failure = || InterpError::SelectedTraceSemanticService {
            resume_ip: self.process.ip,
            allocation_retry: true,
        };
        let describe =
            |module: &ExecutionModuleDispatchBorrow, function_ip: usize, line_ip: usize| {
                if function_ip >= module.instructions.len() {
                    return None;
                }
                let function = module.function_at_ip(function_ip)?;
                let (file, line) = module
                    .location_at_ip(line_ip)
                    .map(|location| (Some(location.file), location.line))
                    .unwrap_or((None, 0));
                Some(ResidentStacktraceFrame {
                    module: module.atom(module.name).atom().clone(),
                    function: module.atom(function.name).atom().clone(),
                    arity: i64::from(function.arity),
                    file,
                    line,
                })
            };
        let mut frames = Vec::new();
        frames.try_reserve_exact(cap).map_err(|_| failure())?;
        let mut caller = None;
        let mut previous: Option<(ExecutionModuleDispatchBorrow, usize)> = None;
        if !tail_call {
            let cp = self.process.ip.saturating_add(1);
            caller = describe(&current, self.process.ip, cp);
            if cap != 0
                && let Some(frame) = describe(&current, self.process.ip, self.process.ip)
            {
                frames.push(frame);
            }
            previous = Some((current.shared_dispatch_borrow(), cp));
        }
        let mut active = None;
        let mut caller_pending = tail_call;
        for frame in self.process.call_stack.iter().rev() {
            if frame.return_ip == TAIL_TRACE_RETURN_SENTINEL
                || frame
                    .return_trace
                    .as_ref()
                    .is_some_and(|mark| mark.native_origin.is_some())
            {
                continue;
            }
            let (module, cp) = if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                // An ETS callback's sentinel represents its original caller
                // continuation. A root termination sentinel has no real CP.
                let parent = frame.resident_ets_fold.and_then(|sentinel| {
                    self.process
                        .parked_resident_ets_folds
                        .iter()
                        .rev()
                        .find(|holder| holder.generation == sentinel.generation)
                });
                if let Some(parent) = parent {
                    (&parent.owner, parent.resume_ip.saturating_add(1))
                } else {
                    caller_pending = false;
                    continue;
                }
            } else {
                let module = match &frame.return_module {
                    Some(owner) => {
                        active = Some(owner.dispatch_borrow());
                        active.as_ref().expect("a return owner was retained")
                    }
                    None => active.as_ref().unwrap_or(&current),
                };
                (module, frame.return_ip)
            };
            if caller_pending {
                caller = describe(module, cp, cp);
                caller_pending = false;
            }
            let duplicate = previous.as_ref().is_some_and(|(owner, previous_cp)| {
                *previous_cp == cp && owner.same_dispatch_owner(module)
            });
            if !duplicate
                && frames.len() < cap
                && let Some(frame) = describe(module, cp.saturating_sub(1), cp.saturating_sub(1))
            {
                frames.push(frame);
            }
            previous = Some((module.shared_dispatch_borrow(), cp));
            if !caller_pending && frames.len() == cap {
                break;
            }
        }
        Ok((caller, frames))
    }

    /// Finish every selected call route before the callee body becomes live.
    fn selected_call_trace_preflight(
        &mut self,
        callee_module: &ExecutionModuleDispatchBorrow,
        target_ip: usize,
        tail_call: bool,
    ) -> Result<Option<Box<ReturnTraceMark>>, InterpError> {
        self.selected_call_trace_preflight_surface(callee_module, target_ip, tail_call, false)
    }

    // Share the canonical inactive-trace admission with named external calls.
    // A retained evaluation or completed entry always uses the original path.
    fn selected_call_trace_is_idle(&self) -> bool {
        if self.process.selected_call_trace.is_some()
            || self
                .process
                .gates
                .selected_completed_call_trace_entry()
                .is_some()
        {
            return false;
        }
        let Some(vm) = self.proc_ctx.as_deref().and_then(|ctx| ctx.vm_registries) else {
            return false;
        };
        let generation = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm);
        if vm
            .selected_empty_call_patterns_generation
            .load(std::sync::atomic::Ordering::Relaxed)
            == generation
        {
            return true;
        }
        let has_process_call_flag =
            (self.process.trace_flags & dreamvm_trace::flags::TRACE_CALLS) != 0;
        let has_independent_patterns = vm
            .sessions_with_meta_patterns
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            || vm
                .sessions_with_call_count
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
            || vm
                .sessions_with_call_time
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
            || vm
                .sessions_with_call_memory
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0;
        if !has_process_call_flag && !has_independent_patterns {
            return true;
        }
        // Meta breakpoints need no tracee flags, so inspect the canonical rows.
        let sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sessions.sessions.values().all(|registry| {
            registry.patterns.is_empty()
                && registry.local_patterns.is_empty()
                && registry.meta_patterns.is_empty()
                && registry.call_count_patterns.is_empty()
                && registry.call_time_patterns.is_empty()
                && registry.call_memory_patterns.is_empty()
        }) {
            // Tracee flags alone emit no call events without a matching pattern.
            // Read the stamp under the same lock that qualifies table absence.
            vm.selected_empty_call_patterns_generation.store(
                dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm),
                std::sync::atomic::Ordering::Relaxed,
            );
            return true;
        }
        let has_routes = (vm
            .sessions_with_meta_patterns
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0)
            || (has_process_call_flag
                && sessions.sessions.values().any(|registry| {
                    registry
                        .selected_tracees
                        .get(&self.process.pid)
                        .is_some_and(|(flags, _, _)| flags & dreamvm_trace::flags::TRACE_CALLS != 0)
                }));
        !has_routes
            && vm
                .sessions_with_call_count
                .load(std::sync::atomic::Ordering::Relaxed)
                == 0
            && vm
                .sessions_with_call_time
                .load(std::sync::atomic::Ordering::Relaxed)
                == 0
            && vm
                .sessions_with_call_memory
                .load(std::sync::atomic::Ordering::Relaxed)
                == 0
    }

    fn selected_call_trace_preflight_surface(
        &mut self,
        callee_module: &ExecutionModuleDispatchBorrow,
        target_ip: usize,
        tail_call: bool,
        include_global: bool,
    ) -> Result<Option<Box<ReturnTraceMark>>, InterpError> {
        // The idle gate comes first: an untraced call is the ordinary case and
        // needs no function lookup. `target_ip` is an export entry the loader
        // resolved, so the lookup below cannot miss for it; the assertion keeps
        // the check the gate skips.
        if self.selected_call_trace_is_idle() {
            debug_assert!(
                callee_module.function_at_ip(target_ip).is_some(),
                "a resolved call target lies inside a function"
            );
            return Ok(None);
        }
        let function = callee_module
            .function_at_ip(target_ip)
            .ok_or(InterpError::InvalidLabel(Label(target_ip as u32)))?;
        let module = callee_module.atom(callee_module.name).atom().clone();
        let name = callee_module.atom(function.name).atom().clone();
        if let Some(entry) = self
            .process
            .gates
            .selected_completed_call_trace_entry_mut()
            .take()
            && entry.ip == self.process.ip
            && entry.owner.same_owner(self.cur_module.owner())
            && entry.module == module
            && entry.function == name
            && entry.arity == function.arity
            && entry.tail == tail_call
        {
            let mark = if let Some(depth) = entry.trace_frame_depth {
                let frame = self
                    .process
                    .call_stack
                    .get(depth)
                    .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
                if depth + 1 != self.process.call_stack.len()
                    || frame
                        .return_trace
                        .as_ref()
                        .and_then(|mark| mark.native_origin.as_ref())
                        .is_none_or(|origin| origin.generation != entry.generation)
                {
                    return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
                }
                let mut mark = self
                    .process
                    .pop_return_frame()
                    .expect("validated entry retains its native trace frame")
                    .return_trace;
                if let Some(mark) = mark.as_mut() {
                    mark.native_origin = None;
                }
                mark
            } else {
                None
            };
            return Ok(mark);
        }
        // A callback/new site retires only the rootless completed-admission
        // record. Parent native marks remain on their actual trace frame.
        self.selected_call_trace_preflight_mfa(
            (module, name, function.arity),
            true,
            include_global,
            tail_call,
            false,
        )
    }

    fn advance_selected_match_source(&mut self) -> Result<(), InterpError> {
        let holder = self
            .process
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if holder.exact_inputs.is_some() {
            let holder = self
                .process
                .selected_call_trace
                .as_mut()
                .expect("retained exact call request");
            let holder: &mut SelectedCallTraceEvaluationHolder = holder;
            let budget = usize::try_from(self.process.fcalls.max(1))
                .unwrap_or(1)
                .min(64);
            let progress = holder
                .exact_inputs
                .as_mut()
                .expect("retained exact call request")
                .resume(
                    holder.workspace.as_ref().expect("retained ETS evaluator"),
                    &mut holder.source_cache,
                    selected_call_trace::ExpressionContext {
                        tracee: &holder.tracee,
                        caller: &holder.caller_mfa,
                        dump: &holder.process_dump,
                        caller_line: &holder.caller_line,
                        stack_frames: &holder.stack_frames,
                    },
                    budget,
                );
            match progress {
                Ok(selected_call_trace::Progress::Rejected {
                    failure,
                    work_charged,
                }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    self.process.clear_selected_call_trace();
                    return Err(match failure {
                        selected_call_trace::Failure::Resource => {
                            SelectedCallTraceEmissionFailure::SourceResource
                        }
                        _ => SelectedCallTraceEmissionFailure::ProgramGeneration,
                    }
                    .into());
                }
                Ok(selected_call_trace::Progress::Pending {
                    work_charged,
                    allocation_retry,
                }) => {
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry,
                    });
                }
                Ok(selected_call_trace::Progress::Rootless {
                    work_charged,
                    request,
                }) => {
                    holder.exact_inputs = None;
                    let (reply, semantic_work, allocation_retry) =
                        Self::settle_rootless_selected_call_semantic(
                            holder.workspace.as_ref().expect("retained ETS evaluator"),
                            request,
                            holder,
                        );
                    if allocation_retry {
                        self.process.charge_reductions(
                            u32::try_from(work_charged)
                                .unwrap_or(u32::MAX)
                                .saturating_add(semantic_work),
                        );
                        return Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: true,
                        });
                    }
                    if holder
                        .workspace
                        .as_mut()
                        .expect("retained ETS evaluator")
                        .accept_reply(reply)
                        .is_err()
                    {
                        self.process.clear_selected_call_trace();
                        return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
                    }
                    self.process.charge_reductions(
                        u32::try_from(work_charged)
                            .unwrap_or(u32::MAX)
                            .saturating_add(semantic_work),
                    );
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry,
                    });
                }
                Ok(selected_call_trace::Progress::Ready {
                    work_charged,
                    reply,
                }) => {
                    holder.expression_result = holder
                        .exact_inputs
                        .as_mut()
                        .and_then(|source| source.take_body_result());
                    holder.exact_inputs = None;
                    if holder
                        .workspace
                        .as_mut()
                        .expect("retained ETS evaluator")
                        .accept_reply(reply)
                        .is_err()
                    {
                        self.process.clear_selected_call_trace();
                        return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
                    }
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
                Err(failure) => {
                    self.process.clear_selected_call_trace();
                    return Err(match failure {
                        selected_call_trace::Failure::Resource => {
                            SelectedCallTraceEmissionFailure::SourceResource
                        }
                        _ => SelectedCallTraceEmissionFailure::ProgramGeneration,
                    }
                    .into());
                }
            }
        }
        Ok(())
    }

    fn advance_selected_match_program(
        &mut self,
        supports_exception_trace: bool,
    ) -> Result<(bool, bool, bool), InterpError> {
        self.advance_selected_match_source()?;
        let work_budget = usize::try_from(self.process.fcalls.max(1))
            .unwrap_or(1)
            .min(64);
        let progress = self
            .process
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.workspace.as_mut())
            .expect("a program route retains its evaluator")
            .resume(work_budget);
        match progress {
            Ok(dreamvm_ets::SelectedTraceMatchEvaluationProgress::Pending { work_charged }) => {
                self.process
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                })
            }
            Ok(dreamvm_ets::SelectedTraceMatchEvaluationProgress::NeedCapacity {
                work_charged,
                required,
            }) => {
                self.process
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                let reserve = self
                    .process
                    .selected_call_trace
                    .as_mut()
                    .and_then(|holder| holder.workspace.as_mut())
                    .expect("a program route retains its evaluator")
                    .reserve_capacity(required);
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: reserve.is_err(),
                })
            }
            Ok(dreamvm_ets::SelectedTraceMatchEvaluationProgress::NeedSemantic {
                work_charged,
                request,
            }) => {
                if matches!(
                    request.operation(),
                    SelectedTraceSemanticOperation::ExactInputs { .. }
                        | SelectedTraceSemanticOperation::Describe { .. }
                        | SelectedTraceSemanticOperation::ExactInputLiteral { .. }
                        | SelectedTraceSemanticOperation::MapLookup { .. }
                        | SelectedTraceSemanticOperation::EvaluateGuard { .. }
                        | SelectedTraceSemanticOperation::EvaluateBody { .. }
                ) {
                    let holder = self
                        .process
                        .selected_call_trace
                        .as_mut()
                        .expect("retained exact call request");
                    let holder: &mut SelectedCallTraceEvaluationHolder = holder;
                    let Some(SelectedCallTraceSource::Ready(source)) =
                        holder.arguments_source.as_ref()
                    else {
                        return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
                    };
                    holder.exact_inputs = Some(
                        selected_call_trace::SourceRequest::new(request, source.clone())
                            .map_err(|_| SelectedCallTraceEmissionFailure::ProgramGeneration)?,
                    );
                    self.process
                        .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
                let (reply, semantic_work, allocation_retry) = {
                    let workspace = self
                        .process
                        .selected_call_trace
                        .as_ref()
                        .and_then(|holder| holder.workspace.as_ref())
                        .expect("a semantic request retains its evaluator");
                    Self::settle_rootless_selected_call_semantic(
                        workspace,
                        request,
                        self.process
                            .selected_call_trace
                            .as_ref()
                            .expect("a semantic request retains its holder"),
                    )
                };
                if allocation_retry {
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: true,
                    });
                }
                let accepted = self
                    .process
                    .selected_call_trace
                    .as_mut()
                    .and_then(|holder| holder.workspace.as_mut())
                    .expect("a semantic request retains its evaluator")
                    .accept_reply(reply);
                self.process.charge_reductions(
                    u32::try_from(work_charged)
                        .unwrap_or(u32::MAX)
                        .saturating_add(semantic_work),
                );
                if accepted.is_err() {
                    self.process.clear_selected_call_trace();
                    return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
                }
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                })
            }
            Ok(dreamvm_ets::SelectedTraceMatchEvaluationProgress::Ready {
                work_charged,
                outcome,
            }) => {
                self.process
                    .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                if outcome.result_slot.is_some_and(|slot| slot != 0)
                    || (outcome.result_slot.is_some()
                        && self
                            .process
                            .selected_call_trace
                            .as_ref()
                            .is_none_or(|holder| holder.expression_result.is_none()))
                    || outcome.silent.is_some()
                    || !outcome.flag_actions.is_empty()
                    || ((outcome.return_trace || outcome.exception_trace)
                        && !supports_exception_trace)
                {
                    self.process.clear_selected_call_trace();
                    return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
                }
                Ok((
                    outcome.emit,
                    outcome.return_trace || outcome.exception_trace,
                    outcome.exception_trace,
                ))
            }
            Err(failure) => {
                self.process
                    .charge_reductions(u32::try_from(failure.work_charged).unwrap_or(u32::MAX));
                self.process.clear_selected_call_trace();
                Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into())
            }
        }
    }

    /// Finish the selected call breakpoint for one exact MFA before its entry
    /// route mutates body-visible process state.
    ///
    /// Every opcode and native dispatch class funnels through this identity
    /// form. The retained holder keys replay to the caller's unchanged IP and
    /// MFA, so a scheduler retry cannot resume a different route or emit the
    /// same entry twice.
    fn selected_call_trace_preflight_mfa(
        &mut self,
        callee: (erly_symbols::Atom, erly_symbols::Atom, u32),
        supports_exception_trace: bool,
        include_global: bool,
        tail_call: bool,
        record_saved_entry: bool,
    ) -> Result<Option<Box<ReturnTraceMark>>, InterpError> {
        let (module, name, arity) = callee;
        if let Some(holder) = self.process.selected_call_trace.as_ref() {
            if !matches!(holder.purpose, SelectedCallTracePurpose::Entry)
                || holder.resume_ip != self.process.ip
                || holder.module != module
                || holder.function != name
                || holder.arity != arity
                || holder.tracee != self.process.pid
                || holder.supports_exception_trace != supports_exception_trace
                || holder.include_global != include_global
                || holder.tail_call != tail_call
            {
                self.process.clear_selected_call_trace();
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
        } else {
            let Some(ctx) = self.proc_ctx.as_deref() else {
                return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
            };
            let Some(vm) = ctx.vm_registries else {
                return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
            };
            if ctx.resident_ops.process_is_sensitive(&self.process.pid) == Some(true) {
                return Ok(None);
            }
            let routes: Vec<_> = dreamvm_bif_erlang::trace::snapshot_selected_call_routes(
                vm,
                &self.process.pid,
                module.as_str(),
                name.as_str(),
                arity,
            )
            .into_iter()
            .filter(|route| include_global || route.local)
            .collect();
            if routes.is_empty() {
                if !dreamvm_bif_erlang::trace::any_call_profile_active() {
                    if record_saved_entry {
                        self.record_saved_call_entry(&module, &name, arity);
                    }
                    return Ok(None);
                }
                self.process.try_reserve_return_frames(1).map_err(|_| {
                    InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: true,
                    }
                })?;
                let mut mark = Box::new(ReturnTraceMark {
                    routes: Vec::new(),
                    profile_returns: Vec::new(),
                    native_origin: None,
                    return_from: false,
                    return_to: false,
                });
                let incarnation = self
                    .process
                    .next_selected_call_trace_generation
                    .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
                mark.profile_returns = dreamvm_bif_erlang::trace::admit_selected_call_profiles(
                    vm,
                    &self.process.pid,
                    self.process.trace_flags,
                    module.as_str(),
                    name.as_str(),
                    arity,
                    (
                        incarnation,
                        self.proc_ctx
                            .as_deref()
                            .and_then(|ctx| ctx.term_context)
                            .expect("profile accounting retains its current process heap")
                            .committed_allocation_words(),
                    ),
                )
                .map_err(|_| InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                })?;
                self.process.next_selected_call_trace_generation = incarnation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                if record_saved_entry {
                    self.record_saved_call_entry(&module, &name, arity);
                }
                return Ok((!mark.profile_returns.is_empty()).then_some(mark));
            }
            // Every admission retains original Args once. A body or another
            // process can clear arity-only before an eventual event emits.
            let provider_generation = routes[0].generation;
            if routes
                .iter()
                .any(|route| route.generation != provider_generation)
            {
                return Err(SelectedCallTraceEmissionFailure::ProgramGeneration.into());
            }
            self.process.try_reserve_return_frames(1).map_err(|_| {
                InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                }
            })?;
            let mut terminal_routes = Vec::new();
            terminal_routes
                .try_reserve_exact(routes.len())
                .map_err(|_| InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                })?;
            let mut stack_depth = 0;
            let mut has_program = false;
            for route in &routes {
                if let dreamvm_trace::registry::SelectedCallTracePattern::Program(program) =
                    &route.pattern
                {
                    has_program = true;
                    let program = program
                        .downcast_arc::<SelectedTraceMatchProgram>()
                        .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
                    stack_depth = stack_depth.max(program.backtrace_depth());
                }
            }
            let (caller_line, stack_frames) = if has_program {
                self.capture_selected_call_frames(tail_call, stack_depth)?
            } else {
                (None, Vec::new())
            };
            let (caller_mfa, process_dump) = if has_program {
                self.capture_selected_call_context(tail_call)?
            } else {
                (None, Vec::new())
            };
            let generation = self
                .process
                .next_selected_call_trace_generation
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            let slot = match SelectedCallTraceEvaluationOwner::reserve(self.process.ip) {
                Ok(slot) => slot,
                Err(error) => {
                    // This snapshot can become the final program or State owner
                    // while admission is refused. Retire it after the lease.
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::CallTraceRoutes(routes),
                    );
                    return Err(error);
                }
            };
            self.process.next_selected_call_trace_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            let saved_entry = record_saved_entry.then(|| (module.clone(), name.clone()));
            self.process.selected_call_trace = Some(SelectedCallTraceEvaluationOwner::publish(
                slot,
                SelectedCallTraceEvaluationHolder {
                    purpose: SelectedCallTracePurpose::Entry,
                    generation,
                    resume_ip: self.process.ip,
                    provider_generation,
                    tracee: self.process.pid.clone(),
                    module,
                    function: name,
                    arity,
                    routes,
                    supports_exception_trace,
                    include_global,
                    tail_call,
                    caller_mfa,
                    process_dump,
                    caller_line,
                    stack_frames,
                    next_route: 0,
                    workspace: None,
                    pending_emission: None,
                    meta_callback: None,
                    meta_probe_accepted: false,
                    armed_return_trace: Some(Box::new(ReturnTraceMark {
                        routes: terminal_routes,
                        profile_returns: Vec::new(),
                        native_origin: None,
                        return_from: false,
                        return_to: false,
                    })),
                    arguments_source: Some(SelectedCallTraceSource::Building(
                        self.process.nil_word,
                    )),
                    exact_inputs: None,
                    source_cache: Default::default(),
                    expression_result: None,
                    primitive: None,
                },
            ));
            // The original trace holder now owns this attempt. Re-entry after
            // source settlement or emission must not append its MFA again.
            if let Some((module, name)) = saved_entry {
                self.record_saved_call_entry(&module, &name, arity);
            }
        }

        loop {
            self.advance_selected_match_source()?;
            let holder = self
                .process
                .selected_call_trace
                .as_ref()
                .expect("a selected call preflight retains its holder");
            if holder
                .arguments_source
                .as_ref()
                .is_some_and(|source| !matches!(source, SelectedCallTraceSource::Ready(_)))
            {
                return Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                });
            }
            if holder.pending_emission.is_some() {
                return Err(InterpError::SelectedCallTraceEmissionRequested {
                    request: SelectedCallTraceEmissionRequest::prepare(holder)?,
                });
            }
            if holder.next_route == holder.routes.len() {
                let vm = self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.vm_registries)
                    .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
                let profiles = dreamvm_bif_erlang::trace::admit_selected_call_profiles(
                    vm,
                    &self.process.pid,
                    self.process.trace_flags,
                    holder.module.as_str(),
                    holder.function.as_str(),
                    holder.arity,
                    (
                        holder.generation,
                        self.proc_ctx
                            .as_deref()
                            .and_then(|ctx| ctx.term_context)
                            .expect("profile accounting retains its current process heap")
                            .committed_allocation_words(),
                    ),
                )
                .map_err(|_| InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                })?;
                let mut holder = self
                    .process
                    .selected_call_trace
                    .take()
                    .expect("a completed selected call preflight retains its holder");
                if holder.routes.iter().any(|route| {
                    route.purpose == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Meta
                }) {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::CallTraceRoutes(std::mem::take(
                            &mut holder.routes,
                        )),
                    );
                }
                if let Some(owner) = holder.meta_callback.take() {
                    self.process.retain_resident_code_mutation_retirement(
                        ResidentCodeMutationRetirement::MetaCallback(owner),
                    );
                }
                if let Some(mark) = holder.armed_return_trace.as_mut() {
                    mark.profile_returns = profiles;
                }
                let mark = holder.armed_return_trace.take();
                let retirement =
                    SelectedCallTraceRetirement::prepare(holder, self.process.nil_word);
                self.process.retain_resident_code_mutation_retirement(
                    ResidentCodeMutationRetirement::CallTraceHolder(retirement),
                );
                return Ok(
                    mark.filter(|mark| !mark.routes.is_empty() || !mark.profile_returns.is_empty())
                );
            }

            let route = &holder.routes[holder.next_route];
            let route_purpose = route.purpose;
            let route_session_id = route.session_id;
            let route_flags = route.flags;
            let route_local = route.local;
            if route.purpose == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Meta
                && !holder.meta_probe_accepted
            {
                let destination = route.destination.clone();
                let recipe = dreamvm_process::ResidentCallTraceRecipe::new(
                    holder.tracee.clone(),
                    holder.module.clone(),
                    holder.function.clone(),
                    holder.arity,
                    dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(
                        route_flags,
                    )),
                );
                let holder = self
                    .process
                    .selected_call_trace
                    .as_mut()
                    .expect("meta probe retains the exact call holder");
                let holder: &mut SelectedCallTraceEvaluationHolder = holder;
                holder.pending_emission = Some(SelectedCallTracePendingEmission {
                    meta_probe: true,
                    flags: route_flags,
                    destination,
                    recipe,
                });
                continue;
            }
            let (emit, arm_return_trace, arm_exception_trace) = match &route.pattern {
                dreamvm_trace::registry::SelectedCallTracePattern::Enable => (true, false, false),
                dreamvm_trace::registry::SelectedCallTracePattern::Program(program) => {
                    if holder.workspace.is_none() {
                        let program = program
                            .downcast_arc::<SelectedTraceMatchProgram>()
                            .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
                        self.process
                            .selected_call_trace
                            .as_mut()
                            .expect("selected call holder remains installed")
                            .workspace = Some(SelectedTraceMatchEvaluationWorkspace::new(program));
                    }
                    self.advance_selected_match_program(supports_exception_trace)?
                }
            };

            // OTP re-reads this session's flags after the match body. A removed
            // reference has no flags; silent suppresses terminal marks as well
            // as the triggering call (erl_trace.c, erts_call_trace).
            let flags = match route_purpose {
                dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Meta => route_flags,
                dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Ordinary => self
                    .proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.vm_registries)
                    .and_then(|vm| {
                        dreamvm_bif_erlang::trace::selected_session_process_flags(
                            vm,
                            route_session_id,
                            &self.process.pid,
                        )
                    })
                    .unwrap_or(0),
            };
            let silent = flags & dreamvm_trace::flags::TRACE_SILENT != 0;
            let timestamp =
                dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(flags));
            let holder = self
                .process
                .selected_call_trace
                .as_mut()
                .expect("an evaluated call route retains its holder");
            let holder: &mut SelectedCallTraceEvaluationHolder = holder;
            let return_to = emit
                && !silent
                && supports_exception_trace
                && route_local
                && flags & dreamvm_trace::flags::TRACE_RETURN_TO != 0;
            if !silent && (arm_return_trace || return_to) {
                let destination = holder.routes[holder.next_route].destination.clone();
                let terminal = holder
                    .armed_return_trace
                    .as_mut()
                    .expect("entry admission reserves terminal route storage");
                debug_assert!(terminal.routes.len() < terminal.routes.capacity());
                terminal.routes.push(SelectedReturnTraceRoute {
                    purpose: route_purpose,
                    session_id: route_session_id,
                    mark: Some(
                        dreamvm_bif_erlang::trace::SelectedExceptionFromTraceMark::new(
                            holder.provider_generation,
                            route_session_id,
                            route_purpose,
                            destination,
                            (holder.module.clone(), holder.function.clone(), holder.arity),
                            flags,
                        ),
                    ),
                    exception: arm_exception_trace,
                    return_from: arm_return_trace,
                    return_to,
                });
                terminal.return_from |= arm_return_trace;
                terminal.return_to |= return_to;
            }
            if !emit || silent {
                holder.next_route += 1;
                holder.workspace = None;
                holder.source_cache = Default::default();
                holder.expression_result = None;
                holder.meta_probe_accepted = false;
                let retires_meta_callback = holder.meta_callback.is_some();
                self.process.withdraw_selected_meta_callback();
                if retires_meta_callback {
                    // Close this owner before a later route can accept another.
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
                continue;
            }
            let destination = holder.routes[holder.next_route].destination.clone();
            holder.pending_emission = Some(SelectedCallTracePendingEmission {
                meta_probe: false,
                flags,
                destination,
                recipe: dreamvm_process::ResidentCallTraceRecipe::new(
                    holder.tracee.clone(),
                    holder.module.clone(),
                    holder.function.clone(),
                    holder.arity,
                    timestamp,
                )
                .with_call_payload(
                    if flags & dreamvm_trace::flags::TRACE_ARITY_ONLY == 0 {
                        match holder.arguments_source.as_ref() {
                            Some(SelectedCallTraceSource::Ready(arguments)) => {
                                Some(arguments.clone())
                            }
                            _ => return Err(SelectedCallTraceEmissionFailure::Publication.into()),
                        }
                    } else {
                        None
                    },
                    holder.expression_result.take(),
                ),
            });
        }
    }

    /// Check whether a named call target is resolved and callable before
    /// snapshotting call-trace routes or arming return-trace sentinels.
    fn is_resolved_named_call_trace_target(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> bool {
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return false;
        };
        let Some(exports) = ctx.resident_ops.export_lookup() else {
            return false;
        };
        exports.is_exported(module, function, arity)
            || self
                .bif_table
                .lookup(module.as_str(), function.as_str(), arity)
                .is_some()
            || ctx
                .process_bif_table
                .lookup(module.as_str(), function.as_str(), arity)
                .is_some()
            || native_entry_intercept_kind(module.as_str(), function.as_str(), arity).is_some()
            || (module.as_str() == "ets"
                && dreamvm_bif_erlang::is_canonical_bif("ets", function.as_str(), arity))
    }

    /// Resolve a native or dynamically selected MFA without interning into an
    /// ambient table, then run the same selected call-entry preflight used by
    /// labelled BEAM functions.
    fn selected_named_call_trace_preflight(
        &mut self,
        module: &Atom,
        function: &Atom,
        arity: u32,
        tail_call: bool,
        record_saved_entry: bool,
    ) -> Result<(), InterpError> {
        if let Some(holder) = self.process.resident_ets.as_ref()
            && matches!(
                holder.operation,
                ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight
            )
            && module.as_str() == "ets"
            && arity == 3
            && function.as_str()
                == match holder.operation {
                    ResidentEtsOperation::FoldLeft => "foldl",
                    ResidentEtsOperation::FoldRight => "foldr",
                    _ => unreachable!("the retained fold operation was qualified"),
                }
        {
            // This holder is created only after entry preflight. A callback
            // temporarily changes owner/IP and clears the generic entry cache,
            // but restoring the original fold is not a new invocation.
            if holder.resume_ip != self.process.ip
                || holder.tail_call != tail_call
                || !holder
                    .owner
                    .same_dispatch_owner(&self.cur_module.owner().dispatch_borrow())
            {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
            return Ok(());
        }
        if self.selected_ets_predicate_entry_replay(
            module.as_str(),
            function.as_str(),
            arity,
            tail_call,
        )? {
            return Ok(());
        }
        if let Some(entry) = self
            .process
            .gates
            .selected_completed_call_trace_entry()
            .as_ref()
            && entry.ip == self.process.ip
            && entry.owner.same_owner(self.cur_module.owner())
            && &entry.module == module
            && &entry.function == function
            && entry.arity == arity
            && entry.tail == tail_call
        {
            if let Some(depth) = entry.trace_frame_depth
                && self
                    .process
                    .call_stack
                    .get(depth)
                    .and_then(|frame| frame.return_trace.as_ref())
                    .and_then(|mark| mark.native_origin.as_ref())
                    .is_none_or(|origin| origin.generation != entry.generation)
            {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest.into());
            }
            return Ok(());
        }
        let idle = self.selected_call_trace_is_idle()
            || (self.process.selected_call_trace.is_none()
                && !self.is_resolved_named_call_trace_target(module, function, arity));
        let mut mark = if idle {
            if !record_saved_entry {
                return Ok(());
            }
            self.record_saved_call_entry(module, function, arity);
            // History-enabled admission reuses the original exact completed
            // entry even without tracing. Every provider's retained retry is
            // the same invocation, without a return-trace frame or new owner.
            None
        } else {
            // Meta breakpoints are independent of ordinary call flags. Reserve
            // the continuation before any expression or history effect.
            self.process.try_reserve_return_frames(1).map_err(|_| {
                InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: true,
                }
            })?;
            self.selected_call_trace_preflight_mfa(
                (module.clone(), function.clone(), arity),
                true,
                true,
                tail_call,
                record_saved_entry,
            )?
        };
        let generation = self
            .process
            .next_selected_call_trace_generation
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        self.process.next_selected_call_trace_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        let owner = self.cur_module.owner().catch_owner();
        let ip = self.process.ip;
        let prior_depth = self.process.call_stack.len();
        if let Some(mark) = mark.as_mut() {
            self.process.gates.note_native_return_trace();
            mark.native_origin = Some(SelectedNativeTraceOrigin {
                generation,
                owner: self.cur_module.owner().catch_owner(),
                ip,
                tail: tail_call,
            });
        }
        if tail_call {
            self.push_tail_trace_return_frame(mark);
        } else if mark.is_some() {
            self.process.push_return_frame(ReturnFrame {
                return_ip: ip
                    .checked_add(1)
                    .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?,
                return_module: Some(self.cur_module.owner().shared_execution_handle()),
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_trace: mark,
                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        *self.process.gates.selected_completed_call_trace_entry_mut() =
            Some(SelectedCompletedCallTraceEntry {
                generation,
                owner,
                ip,
                module: module.clone(),
                function: function.clone(),
                arity,
                tail: tail_call,
                trace_frame_depth: (self.process.call_stack.len() != prior_depth)
                    .then_some(prior_depth),
            });
        Ok(())
    }

    fn has_pending_purge_scan(&self) -> bool {
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return false;
        };
        if let Some(running) = ctx.running_slot {
            return running.pending_purge_scan;
        }
        ctx.resident_ops.has_pending_purge_scan(&self.process.pid)
    }

    fn op_call(
        &mut self,
        arity: &u32,
        label: &Label,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let target_ip = resolve_label(&self.cur_module, *label)?;

        let return_trace_mark = self.selected_call_trace_preflight(module, target_ip, false)?;

        // O1: local-call trace + call_count/time/memory. Shared with the
        // tail-call form (`op_call_only`). Returns the `{return_trace}` mark
        // (if any) to hang on the frame we push below.

        // C16: a local `call` always targets a label IN `cur_module` (the
        // `resolve_label(&self.cur_module, ..)` above), so at push time the
        // return module IS `cur_module`. Recording it as `None` (intra-module,
        // the loader-known common case) avoids the per-call `Arc::clone` +
        // matching drop-on-return atomic RMW pair -- pure tax on the
        // overwhelmingly-common same-module recursion spine (`fib`, `sieve`:
        // one `call` per recursion, measured ~4% of fib28 under the flip-ON
        // default). On `Return`, a `None` frame leaves `cur_module` unchanged,
        // which is correct UNLESS the callee performed a cross-module *tail*
        // call (`call_ext_only`) that reassigned `cur_module` without pushing
        // its own frame (the OTP gen_server <-> gen mutual-tail-call pattern).
        // That single case is repaired at the cross-module-tail sites in
        // `op_call_ext_only` via `stamp_caller_return_module`, which stamps the
        // pre-tail-call module onto the top `None` frame so the eventual return
        // restores it. The stacktrace walk already treats `None` as
        // "inherit the module from the frame above" (see
        // the selected stacktrace plan), so a same-module run of `None` frames
        // reports the right module.
        self.process.push_return_frame(ReturnFrame {
            return_ip: self.process.ip + 1,
            return_module: None,
            caller_y_top: self.process.y_top,
            caller_stack_words: self.process.stack_words,
            return_trace: return_trace_mark,

            resident_ets_fold: None,
            retained_y_ceiling: 0,
            debugger_saved_x: None,
            native_caller: None,
        });
        self.process.ip = target_ip;
        if self.stop_at_admitted_local_entry(
            *arity,
            *label,
            target_ip,
            NativeLocalCallKind::Call,
        )? {
            return Ok(DispatchStep::Yield {
                resume_ip: target_ip,
            });
        }
        self.finish_local_call_entry(
            *arity,
            *label,
            target_ip,
            NativeLocalCallKind::Call,
            None,
            false,
        )
        .map(|step| match step {
            NativeTermCallOnlyStep::Dispatch(step) => step,
            _ => unreachable!("ordinary call does not request native-loop continuation"),
        })
    }

    // Public OTP code wrappers call their queries locally. Admit the exact
    // activated callee after normal trace/frame setup; the existing trap's
    // tail return resumes that frame without entering code_server's protocol.
    fn try_intercept_local_code_query(
        &mut self,
        arity: u32,
        label: Label,
        target_ip: usize,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if arity != 1 || self.cur_module.module_name().as_str() != "code" {
            return None;
        }
        let owner = self.cur_module.owner().dispatch_borrow();
        let function = owner.function_at_ip(target_ip)?;
        if function.entry != label
            || function.arity != arity
            || resolve_label(&self.cur_module, label).ok()? != target_ip
        {
            return None;
        }
        let name = owner.atom(function.name).atom().clone();
        if !matches!(
            name.as_str(),
            "which" | "get_object_code" | "where_is_file" | "priv_dir" | "get_debug_info"
        ) {
            return None;
        }
        self.try_intercept_code(
            "code",
            name.as_str(),
            arity,
            arity,
            DispatchSite::CallExtOnly,
        )
    }

    // The pinned breakpoint wrapper calls its runtime-only notify primitive
    // locally. Enter the exact activated callee before using the existing
    // consumer; its tail return then restores the ordinary local call frame.
    fn try_intercept_local_runtime_debugger(
        &mut self,
        arity: u32,
        label: Label,
        target_ip: usize,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if arity != 3 || self.cur_module.module_name().as_str() != "erts_internal" {
            return None;
        }
        let owner = self.cur_module.owner().dispatch_borrow();
        let function = owner.function_at_ip(target_ip)?;
        if function.entry != label
            || function.arity != arity
            || resolve_label(&self.cur_module, label).ok()? != target_ip
            || owner.atom(function.name).atom().as_str() != "notify_breakpoint_hit"
        {
            return None;
        }
        self.try_intercept_runtime_bif(
            "erts_internal",
            "notify_breakpoint_hit",
            arity,
            arity,
            DispatchSite::CallExtOnly,
        )
    }

    /// Local entry calls reach the same registered public provider as
    /// external calls. Private NIF providers remain confined to the loader's
    /// actual nif_start binding. Enter the callee before lending its arguments
    /// so exceptions and parked completions retain the exact callee identity.
    fn uses_socket_backend_wrapper(&self, module: &str, function: &str, arity: usize) -> bool {
        let Some(context) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
            return false;
        };
        let Some(arguments) = self.process.x_regs.get(..arity) else {
            return false;
        };
        let backend = DirectProcessBifTermBackend { arguments, context };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        selected_socket_backend_wrapper(module, function, arity, args)
    }

    fn local_public_bif(&self, arity: u32, label: Label, target_ip: usize) -> Option<BifRef> {
        if !self
            .bif_table
            .has_local_native_module(self.cur_module.module_name().as_str())
        {
            return None;
        }
        let module = self.cur_module.owner().dispatch_borrow();
        let function = module.function_at_ip(target_ip)?;
        if function.entry != label || function.arity != arity {
            return None;
        }
        // Most local entries have no public native provider. Resolve before
        // projecting socket arguments or scanning the instruction prefix.
        let bif = dreamvm_term::BifResolver::resolve_bif(
            self.bif_table,
            module.atom(module.name).atom(),
            module.atom(function.name).atom(),
            arity,
        )?;
        if self.uses_socket_backend_wrapper(
            module.module().module_name().as_str(),
            module.atom(function.name).atom().as_str(),
            arity as usize,
        ) {
            return None;
        }
        // Canonical UDP sends use the loaded wrapper for tuple destinations,
        // ancillary qualification and the original caller-tagged Home command.
        // A local send/3 -> send/4 call must preserve the same exclusion as an
        // external call. Resource operands still use their native provider.
        if module.module().module_name().as_str() == "gen_udp"
            && module.atom(function.name).atom().as_str() == "send"
            && matches!(arity, 2..=5)
            && self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .is_some_and(|terms| {
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_port().map(|port| port.is_some()).map_err(|_| ())
                    })
                    .unwrap_or(false)
                })
        {
            return None;
        }
        // A loaded native entry issues its retained call at the actual NIF
        // instruction. Issuing at the preceding entry label would let replay
        // advance to that instruction with a different retained request IP.
        let first = module
            .instructions
            .get(target_ip..)?
            .iter()
            .find(|instruction| {
                !matches!(
                    instruction,
                    Instruction::Label { .. }
                        | Instruction::Line { .. }
                        | Instruction::DebugLine { .. }
                )
            })?;
        if matches!(first, Instruction::NifStartBifIntercept { .. }) {
            return None;
        }
        Some(bif)
    }

    /// Repair the active call frame's return module before a cross-module
    /// *tail* call reassigns `self.cur_module`.
    ///
    /// A local `call` (`op_call`) pushes `return_module: None` because its
    /// callee lives in the same module -- the cheap common case. But if that
    /// callee ends in a cross-module tail call (`call_ext_only`), the tail
    /// dispatch reassigns `cur_module` WITHOUT pushing its own frame, so the
    /// frame that will eventually be returned through must carry the module to
    /// restore. A tail-trace sentinel is transparent because its return handler
    /// immediately re-returns through the frame below. An apply-fun sentinel is
    /// an owner boundary: its handler restores the higher-order caller through
    /// `ho_caller_modules` (or the selected ETS sentinel's preinstalled owner),
    /// so a tail call inside the callback must not rewrite a frame below it.
    /// This stamps the first real frame before that boundary iff it is still
    /// `None`; an already-`Some` frame is left intact.
    #[inline]
    fn enter_tail_module(&mut self, target: ExecutionModuleOwner) {
        let caller = self.cur_module.replace(target);
        let Some(frame) = self
            .process
            .call_stack
            .iter_mut()
            .rev()
            .find(|frame| frame.return_ip != TAIL_TRACE_RETURN_SENTINEL)
        else {
            return;
        };
        if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
            return;
        }
        if frame.return_module.is_none() {
            frame.return_module = Some(caller);
        }
    }

    /// call_only {arity, label} -- tail call; no return frame pushed.
    /// Opcode helper for [`Instruction::CallOnly`].
    ///
    /// Also handles `call_last` (the IR collapses both into `CallOnly`). A
    /// local `[local]` trace pattern (`dbg:tpl`) fires on the tail call exactly
    /// as on the non-tail `call` -- OTP's local breakpoint is per-MFA, not
    /// per-call-shape -- so the same `local_call_trace` seam runs here. When the
    /// match spec requests `{return_trace}`, the tail call has no return frame
    /// to hang the mark on, so insert a synthetic [`TAIL_TRACE_RETURN_SENTINEL`]
    /// trace frame (OTP grows the stack with a `return_trace` continuation at
    /// this seam, `erl_trace.c:1062`); `op_return` fires `return_from` and then
    /// re-returns through the real caller, keeping the tail call's semantics.
    fn op_call_only(
        &mut self,
        arity: &u32,
        label: &Label,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        match self.op_call_only_with_native_entry(arity, label, module, None)? {
            NativeTermCallOnlyStep::Dispatch(step) => Ok(step),
            NativeTermCallOnlyStep::SameEntry { .. } | NativeTermCallOnlyStep::Declined => {
                unreachable!("ordinary call_only never requests native-loop continuation")
            }
        }
    }

    /// Run the original call_only gates, allowing only an exact same-entry
    /// term continuation to bypass fresh native-entry nomination.
    fn op_call_only_with_native_entry(
        &mut self,
        arity: &u32,
        label: &Label,
        module: &ExecutionModuleDispatchBorrow,
        native_entry: Option<usize>,
    ) -> Result<NativeTermCallOnlyStep, InterpError> {
        let target_ip = resolve_label(&self.cur_module, *label)?;

        if let Some(entry_ip) = native_entry
            && (entry_ip != target_ip
                || !self.native_term_call_only_entry_is_current(*arity, target_ip))
        {
            return Ok(NativeTermCallOnlyStep::Declined);
        }

        let mark = self.selected_call_trace_preflight(module, target_ip, true)?;
        let has_trace_mark = mark.is_some();

        self.push_tail_trace_return_frame(mark);
        self.process.ip = target_ip;
        if native_entry.is_none()
            && self.stop_at_admitted_local_entry(
                *arity,
                *label,
                target_ip,
                NativeLocalCallKind::Only,
            )?
        {
            return Ok(NativeTermCallOnlyStep::Dispatch(DispatchStep::Yield {
                resume_ip: target_ip,
            }));
        }
        self.finish_local_call_entry(
            *arity,
            *label,
            target_ip,
            NativeLocalCallKind::Only,
            native_entry,
            has_trace_mark,
        )
    }

    fn stop_at_admitted_local_entry(
        &mut self,
        arity: u32,
        label: Label,
        target_ip: usize,
        kind: NativeLocalCallKind,
    ) -> Result<bool, InterpError> {
        if !self.preemptible
            || !P::ALLOW_PREEMPTION
            || !P::YieldStrategy::should_yield(self.process.fcalls)
        {
            return Ok(false);
        }
        // The exact target generation, trace admission, frame and argument bank
        // are already committed. Resume only the remaining original entry hooks.
        *self.process.gates.admitted_beam_call_entry_mut() = Some(AdmittedBeamCallEntry {
            owner: Arc::clone(&self.cur_module.owner().record),
            ip: target_ip,
            arity,
            hooks: AdmittedBeamEntryHooks::Local { label, kind },
        });
        self.drain_admitted_stop_signals()?;
        Ok(true)
    }

    fn finish_resolved_beam_entry(
        &mut self,
        argument_arity: u32,
        entry_ip: usize,
        native: Option<NativeLocalCallKind>,
    ) -> Result<DispatchStep, InterpError> {
        // The receipt still qualifies the original native action's pending
        // controls until this actual target commit consumes it.
        let stop_before_hooks = self.call_prebody_stop_due();
        // Committing the target consumes this invocation's source receipt even
        // when a recursive tail call keeps the same generation and coordinate.
        *self.process.gates.paid_call_source_mut() = None;
        if stop_before_hooks {
            let arity = self
                .cur_module
                .function_at_ip(entry_ip)
                .expect("an admitted BEAM entry retains its func_info")
                .arity;
            let hooks = native.map_or(AdmittedBeamEntryHooks::None, |kind| {
                AdmittedBeamEntryHooks::Native {
                    argument_arity,
                    kind,
                }
            });
            *self.process.gates.admitted_beam_call_entry_mut() = Some(AdmittedBeamCallEntry {
                owner: Arc::clone(&self.cur_module.owner().record),
                ip: entry_ip,
                arity,
                hooks,
            });
            self.drain_admitted_stop_signals()?;
            return Ok(DispatchStep::Yield {
                resume_ip: entry_ip,
            });
        }
        match native {
            Some(kind) => self.selected_native_local_call_entry(argument_arity, entry_ip, kind),
            None => Ok(DispatchStep::Continue),
        }
    }

    fn retire_paid_call_source_after_transition(&mut self) {
        if let Some(source) = &self.process.gates.paid_call_source() {
            let owner = self
                .cur_module
                .0
                .as_ref()
                .or(self.process.dispatch_module.as_ref())
                .expect("call admission retains its actual active or saved owner");
            if !source.matches(owner, self.process.ip) {
                *self.process.gates.paid_call_source_mut() = None;
            }
        }
    }

    fn paid_call_prebody_yield(&self, step: &Result<DispatchStep, InterpError>) -> bool {
        matches!(step, Err(InterpError::Yielded { resume_ip }) if self.process.gates.paid_call_source().as_ref().is_some_and(|source| source.matches(self.cur_module.owner(), *resume_ip)))
    }

    fn drain_admitted_stop_signals(&mut self) -> Result<(), InterpError> {
        if !self.process.has_active_resident_receive_candidate()
            && let Some(context) = self.proc_ctx.as_deref_mut()
        {
            drain_signals(context)?;
        }
        Ok(())
    }

    fn finish_local_call_entry(
        &mut self,
        arity: u32,
        label: Label,
        target_ip: usize,
        kind: NativeLocalCallKind,
        native_entry: Option<usize>,
        has_trace_mark: bool,
    ) -> Result<NativeTermCallOnlyStep, InterpError> {
        let local_bif = self.local_public_bif(arity, label, target_ip);
        if self.process.has_retained_native_callers()
            && (local_bif.is_some()
                || Self::module_may_intercept(self.cur_module.module_name().as_str()))
        {
            // The local target and its return frame already commit. Retain
            // the existing entry receipt so publication retries only these
            // hooks, without replaying the call or skipping its native body.
            *self.process.gates.admitted_beam_call_entry_mut() = Some(AdmittedBeamCallEntry {
                owner: Arc::clone(&self.cur_module.owner().record),
                ip: target_ip,
                arity,
                hooks: AdmittedBeamEntryHooks::Local { label, kind },
            });
            return Err(InterpError::SelectedTraceSemanticService {
                resume_ip: target_ip,
                allocation_retry: false,
            });
        }
        if arity == 1
            && let Some(result) = self.try_intercept_local_code_query(arity, label, target_ip)
        {
            return result.map(NativeTermCallOnlyStep::Dispatch);
        }
        if arity == 3
            && let Some(result) = self.try_intercept_local_runtime_debugger(arity, label, target_ip)
        {
            return result.map(NativeTermCallOnlyStep::Dispatch);
        }
        if let Some(bif) = local_bif {
            match self.op_nif_start_bif_intercept(bif, arity) {
                Err(InterpError::ProcessBifNotHandled) => {}
                result => return result.map(NativeTermCallOnlyStep::Dispatch),
            }
        }
        if kind == NativeLocalCallKind::Only {
            // Ordinary callee entry consumes only its argument prefix. Trace and
            // native-entry retries above retain the original register bank until
            // they complete; their independently inventoried sources stay intact.
            // The complete GC inventory may scan every physical X slot, so replace
            // dead caller words instead of teaching it an advisory live hint.
            for slot in self.process.x_regs.iter_mut().skip(arity as usize) {
                *slot = self.process.nil_word;
            }
            if native_entry == Some(target_ip) {
                return if has_trace_mark {
                    Ok(NativeTermCallOnlyStep::Dispatch(DispatchStep::Continue))
                } else {
                    Ok(NativeTermCallOnlyStep::SameEntry { target_ip })
                };
            }
        }
        self.selected_native_local_call_entry(arity, target_ip, kind)
            .map(NativeTermCallOnlyStep::Dispatch)
    }

    /// Write one resident `value` to X[0] and finish a single-result intercept. Non-tail
    /// advances IP and returns `Continue`; tail pops the call stack via
    /// `tail_return_step`. Shared by the simple-shape intercepts that boil
    /// down to "BIF returned one current process word, charge nothing, advance".
    fn finish_intercept_value(
        &mut self,
        value: ProcessWord,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        self.process.x_regs[0] = value;
        if is_tail {
            self.tail_return_step()
        } else {
            self.process.ip += 1;
            Ok(DispatchStep::Continue)
        }
    }

    /// GAP-12 cold arm: terminate the calling process at an `erlang:halt` site.
    ///
    /// Split out and `#[cold]`-marked so the rare halt path does not bloat the
    /// codegen of the inlined runtime-BIF intercept on the hot dispatch loop.
    #[cold]
    #[inline(never)]
    fn terminate_caller_at_halt_site(&mut self) -> Result<DispatchStep, InterpError> {
        // Consume the one-shot so a later runtime BIF in the (now-dying) slot
        // cannot re-trigger; the slot ends here regardless.
        if let Some(ctx) = self.proc_ctx.as_mut() {
            ctx.halt_caller = false;
        }
        // `DispatchStep::HaltCaller` finalizes the slot WITHOUT signal propagation.
        // X[0] is irrelevant (the process produces no value).
        Ok(DispatchStep::HaltCaller)
    }

    /// Try the `code:*` intercept (D1b). Returns `None` when the module isn't
    /// `code` or `dispatch_code_bif` doesn't recognise the function (falls
    /// through to autoload + undef). `is_tail` selects between non-tail
    /// (ip += 1) and tail (`tail_return_step`).
    fn try_intercept_code(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let is_tail = site.is_tail();
        if module_name == "code" && func_name == "get_debug_info" && arity == 1 {
            return Some(self.try_intercept_selected_code_get_debug_info(site, dest_arity));
        }
        if module_name == "code" && func_name == "atomic_load" && arity == 1 {
            let ctx = self.proc_ctx.as_deref()?;
            let service = ctx.code_service.clone()?;
            let caller = ctx.resident_ops.current_pid()?.clone();
            let code_index = ctx.atom_table.intern("code").ok()?;
            let code = ctx.module_table.as_ref()?.get(&code_index).cloned();
            let Some(code) = code else {
                let function = ctx.atom_table.intern("atomic_load").ok()?;
                return Some(self.signal_autoload(
                    "atomic-load-frame",
                    code_index,
                    function,
                    1,
                    true,
                    is_tail,
                ));
            };
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let installed = self
                .process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.target == ResidentBifTarget::CodeAtomicLoad);
            let inputs = if installed {
                None
            } else {
                Some(selected_atomic_load::AtomicLoadInputs {
                    parts: Vec::new(),
                    invalid: None,
                })
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_code_atomic_load(
                        resident_site,
                        is_tail,
                        self.cur_module.owner().dispatch_borrow(),
                        selected_atomic_load::AtomicLoadContext {
                            service,
                            caller,
                            code,
                        },
                        inputs,
                    )
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        // `erts_code_purger:purge/1` + `:soft_purge/1` are the registered-process
        // entry points OTP code (`code_server::do_purge/1`, called inline by every
        // `code:load_binary`/`load_file` that must free an old generation before
        // installing a new one) reaches by sending `{purge, Mod, self(), Ref}` to
        // the `erts_code_purger` system process and blocking on the reply
        // (`erts_code_purger.erl:112-118`). DREAM runs no such registered process,
        // so that send dead-letters and the caller hangs -- which silently broke
        // the SECOND in-place reload of any module (the old generation never got
        // purged, so `finish_loading` kept returning the stale current). Route
        // these to the SAME live-frame orchestrator as `code:purge/1`; the only
        // difference is the return shape (`{WasOld, DidKill}` vs `boolean()`).
        let purge_intercept = match (module_name, func_name, arity) {
            ("code", "purge", 1) => Some((true, dreamvm_process::PurgeReturnShape::Boolean)),
            ("code", "soft_purge", 1) => Some((false, dreamvm_process::PurgeReturnShape::Boolean)),
            ("erts_code_purger", "purge", 1) => {
                Some((true, dreamvm_process::PurgeReturnShape::HardPurgeTuple))
            }
            ("erts_code_purger", "soft_purge", 1) => {
                Some((false, dreamvm_process::PurgeReturnShape::Boolean))
            }
            _ => None,
        };
        // `soft_purge/1` and `purge/1` cannot answer synchronously whether
        // any process holds a live frame in the OLD instance of the module --
        // every candidate's frames live in its own layer-7 `ProcessImpl`,
        // reachable only at that process's next slot. The orchestrator fans out
        // a per-process `check_process_code` scan, traps, collects, and acts. It
        // intercepts BEFORE the synchronous `dispatch_code_bif` (whose
        // `spawn_intent`-proxy purge is the audit FALSE NEGATIVE this replaces).
        if let Some((is_hard, return_shape)) = purge_intercept
            && let Some(res) = self.try_purge_orchestrate(is_hard, return_shape, site)
        {
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(res);
        }

        if module_name == "code" && func_name == "is_sticky" && arity == 1 {
            // OTP code.erl guards the argument with is_atom/1. An invalid
            // argument stays in code.beam so its function_clause frame is
            // preserved. The Rust code server remains the sole sticky store.
            let ctx = self.proc_ctx.as_deref()?;
            let terms = ctx.term_context?;
            let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            })
            .ok()?;
            let sticky = module_is_sticky(ctx, &module);
            let answer = ctx
                .atom_table
                .existing(if sticky { "true" } else { "false" })
                .expect("the VM atom table retains boolean atoms");
            let answer = terms
                .atom_word(&answer)
                .expect("the process term context retains admitted boolean atoms");
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(self.finish_intercept_value(answer, is_tail));
        }

        if module_name == "code" && func_name == "priv_dir" && arity == 1 {
            let class = match self.selected_operand_class(&Operand::Register(Register::X(0))) {
                Ok(class) => class,
                Err(error) => return Some(Err(error)),
            };
            if !matches!(
                class,
                LexicalTermClass::Atom | LexicalTermClass::Nil | LexicalTermClass::ListCell
            ) {
                return None;
            }
            let ctx = self.proc_ctx.as_deref()?;
            let terms = ctx.term_context?;
            let path = ctx.code_path.as_ref()?;
            let owner = self.cur_module.owner().dispatch_borrow();
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            if self.process.selected_compatibility_build_replay_ready(
                resident_site,
                is_tail,
                &owner.0,
            ) {
                return Some(
                    self.process
                        .replay_selected_compatibility_build(resident_site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            let application = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                match value.as_atom().map_err(|_| ())? {
                    Some(atom) => Ok(atom.as_str().to_owned()),
                    None => decode_selected_charlist_ref(value),
                }
            });
            let directory = application
                .ok()
                .and_then(|application| path.read().ok()?.priv_dir(&application));
            let answer = match directory {
                Some(directory) => ResidentCompatibilityBuildAnswer::Charlist(
                    directory.to_string_lossy().into_owned(),
                ),
                None => ResidentCompatibilityBuildAnswer::Tuple2Atoms(
                    Atom::known("error"),
                    Atom::known("bad_name"),
                ),
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_compatibility_build(resident_site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        if module_name == "code"
            && arity == 0
            && matches!(
                func_name,
                "get_path" | "compiler_dir" | "objfile_extension" | "root_dir" | "lib_dir"
            )
        {
            // OTP code.erl serves these path queries from code_server. The
            // selected code path is the same owner used by path mutations.
            let ctx = self.proc_ctx.as_deref()?;
            let _server = ctx.code_server.as_ref()?;
            let code_path = ctx.code_path.as_ref()?.clone();
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            if self.process.selected_compatibility_build_replay_ready(
                resident_site,
                is_tail,
                &owner.0,
            ) {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                return Some(
                    self.process
                        .replay_selected_compatibility_build(resident_site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            let answer = match func_name {
                "root_dir" | "lib_dir" => {
                    let path = code_path.read().ok()?;
                    let root = resolve_dream_root(Some(&path), ctx.init_args.as_deref());
                    let directory = if func_name == "lib_dir" {
                        std::path::PathBuf::from(root)
                            .join("lib")
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        root
                    };
                    ResidentCompatibilityBuildAnswer::Charlist(directory)
                }
                "get_path" => {
                    let path = code_path.read().ok()?;
                    let dirs = path
                        .get_path()
                        .iter()
                        .map(|dir| dir.to_string_lossy().into_owned())
                        .collect::<Vec<_>>();
                    ResidentCompatibilityBuildAnswer::StringList(Arc::<[String]>::from(dirs))
                }
                "compiler_dir" => {
                    let path = code_path.read().ok()?;
                    let compiler_dir = path.get_path().iter().find_map(|ebin| {
                        if ebin.file_name().and_then(|name| name.to_str()) != Some("ebin") {
                            return None;
                        }
                        let lib_dir = ebin.parent()?;
                        let name = lib_dir.file_name()?.to_str()?;
                        (name == "compiler" || name.starts_with("compiler-"))
                            .then(|| lib_dir.to_string_lossy().into_owned())
                    });
                    ResidentCompatibilityBuildAnswer::Charlist(compiler_dir.unwrap_or_default())
                }
                "objfile_extension" => {
                    ResidentCompatibilityBuildAnswer::Charlist(".beam".to_owned())
                }
                _ => unreachable!("the selected code path query is classified above"),
            };
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            return Some(
                self.process
                    .prepare_selected_compatibility_build(resident_site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }
        // Raw `erlang:delete_module/1` shares the serialized delete operation;
        // every other operation here belongs to `code:*`.

        let selected_ensure_loaded_operation =
            if module_name == "code" && func_name == "ensure_loaded" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                })
                .ok()?;
                Some(
                    if self.cur_module.module_name().as_str() == "dreamvm_boot_driver"
                        && self
                            .cur_module
                            .function_at_ip(self.process.ip)
                            .is_some_and(|function| {
                                function.arity == 1
                                    && self.cur_module.atom(function.name).atom().as_str()
                                        == "load_modules"
                            })
                    {
                        CodeServiceOperation::BootEnsureLoaded {
                            module,
                            origin: code_service::BootLoadOrigin::new(
                                self.cur_module.owner().dispatch_borrow(),
                            ),
                        }
                    } else {
                        CodeServiceOperation::EnsureLoaded(module)
                    },
                )
            } else {
                None
            };

        let selected_ensure_loaded = selected_ensure_loaded_operation.is_some();

        let selected_ensure_modules_loaded_operation =
            if module_name == "code" && func_name == "ensure_modules_loaded" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let modules = decode_selected_atom_list(terms, self.process.x_regs[0]).ok()?;
                Some(CodeServiceOperation::EnsureModulesLoaded(modules))
            } else {
                None
            };

        let selected_ensure_modules_loaded = selected_ensure_modules_loaded_operation.is_some();

        let selected_load_file_operation =
            if module_name == "code" && func_name == "load_file" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                })
                .ok()?;
                Some(CodeServiceOperation::LoadFile(module))
            } else {
                None
            };

        let selected_load_file = selected_load_file_operation.is_some();

        let selected_load_abs_operation =
            if module_name == "code" && func_name == "load_abs" && matches!(arity, 1 | 2) {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                // Keep invalid authored shapes in code.beam. In particular, a
                // binary is not a load_abs filename even though filename accepts it.
                let atom = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())
                })
                .ok()?;
                let mut path = match atom {
                    Some(atom) => {
                        let mut path = String::new();
                        path.try_reserve_exact(atom.as_str().len()).ok()?;
                        path.push_str(atom.as_str());
                        path
                    }
                    None => decode_selected_charlist(terms, self.process.x_regs[0]).ok()?,
                };
                let module = if arity == 2 {
                    with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                        value.as_atom().map_err(|_| ())?.ok_or(())
                    })
                    .ok()?
                } else {
                    // OTP filename:basename/1 drops exactly one trailing separator,
                    // then selects the final component. It does not remove an extension.
                    #[cfg(windows)]
                    let basename_path = {
                        let mut normalized = String::new();
                        normalized.try_reserve_exact(path.len()).ok()?;
                        normalized.extend(
                            path.chars()
                                .map(|character| if character == '\\' { '/' } else { character }),
                        );
                        normalized
                    };
                    #[cfg(not(windows))]
                    let basename_path = path.as_str();
                    #[cfg(windows)]
                    let basename_path = if basename_path.as_bytes().get(1) == Some(&b':')
                        && basename_path.as_bytes()[0].is_ascii_alphabetic()
                    {
                        &basename_path[2..]
                    } else {
                        basename_path.as_str()
                    };
                    let basename_path = basename_path.strip_suffix('/').unwrap_or(basename_path);
                    let basename = basename_path.rsplit('/').next().unwrap_or_default();
                    Atom::from_utf8(basename.as_bytes()).ok()?
                };
                path.try_reserve_exact(5).ok()?;
                path.push_str(".beam");
                self.process.charge_resident_yielding_reductions(
                    u32::try_from(path.len().div_ceil(32)).unwrap_or(u32::MAX),
                );
                Some(CodeServiceOperation::LoadAbs {
                    module,
                    path: path.into(),
                })
            } else {
                None
            };

        let selected_load_abs = selected_load_abs_operation.is_some();

        let selected_load_binary_operation = if module_name == "code"
            && func_name == "load_binary"
            && arity == 3
        {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            })
            .ok()?;
            let filename_atom =
                with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                    value.as_atom().map_err(|_| ())
                })
                .ok()?;
            let filename = match filename_atom {
                Some(atom) => dreamvm_code_server::LoadedFilename::Atom(atom.as_str().to_owned()),
                None => dreamvm_code_server::LoadedFilename::IntegerList(
                    with_selected_resident_term(
                        terms,
                        self.process.x_regs[1],
                        decode_selected_integer_list_ref,
                    )
                    .ok()?,
                ),
            };
            let binary = with_selected_resident_term(terms, self.process.x_regs[2], |value| {
                value.as_binary_bytes().map_err(|_| ())?.ok_or(())
            })
            .ok()?;
            Some(CodeServiceOperation::LoadBinary {
                module,
                filename,
                binary,
            })
        } else {
            None
        };

        let selected_load_binary = selected_load_binary_operation.is_some();

        let selected_stick_dir_operation = if module_name == "code"
            && matches!(func_name, "stick_dir" | "unstick_dir")
            && arity == 1
        {
            // OTP code.erl admits lists. Leave malformed paths in code.beam
            // for its exact error path; the code service owns the sticky store
            // and the directory result for a decoded charlist.
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let path = decode_selected_charlist(terms, self.process.x_regs[0]).ok()?;
            Some(CodeServiceOperation::StickDir {
                path: std::path::PathBuf::from(path),
                stick: func_name == "stick_dir",
            })
        } else {
            None
        };

        let selected_stick_dir = selected_stick_dir_operation.is_some();

        let selected_stick_module_operation = if module_name == "code"
            && matches!(func_name, "stick_mod" | "unstick_mod")
            && arity == 1
        {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                value.as_atom().map_err(|_| ())?.ok_or(())
            })
            .ok()?;
            Some(CodeServiceOperation::StickModule {
                module,
                stick: func_name == "stick_mod",
            })
        } else {
            None
        };

        let selected_stick_module = selected_stick_module_operation.is_some();

        let selected_path_mutation_operation = if module_name == "code"
            && ((matches!(
                func_name,
                "add_path" | "add_patha" | "add_pathz" | "add_paths" | "add_pathsa" | "add_pathsz"
            ) && matches!(arity, 1 | 2))
                || (func_name == "replace_path" && matches!(arity, 2 | 3)))
        {
            let terms = self.proc_ctx.as_deref()?.term_context?;
            let replace = func_name == "replace_path";
            // filename:join([Dir]) collapses repeated separators and /./,
            // but retains leading ./, .., and a final dot component.
            let normalize_directory = |path: String| -> Option<std::path::PathBuf> {
                let mut normalized = String::new();
                normalized.try_reserve_exact(path.len()).ok()?;
                for character in path.chars() {
                    #[cfg(windows)]
                    let character = if character == '\\' { '/' } else { character };
                    if character == '/' {
                        if normalized.ends_with("/.") {
                            normalized.pop();
                            continue;
                        }
                        if normalized.ends_with('/') {
                            #[cfg(windows)]
                            if normalized == "/" {
                                normalized.push('/');
                            }
                            continue;
                        }
                    }
                    normalized.push(character);
                }
                #[cfg(windows)]
                if normalized.as_bytes().get(1) == Some(&b':')
                    && normalized.as_bytes()[0].is_ascii_uppercase()
                {
                    normalized
                        .get_mut(..1)
                        .expect("an ASCII drive letter is one byte")
                        .make_ascii_lowercase();
                }
                let preserve_separator = normalized == "/"
                    || (cfg!(windows)
                        && (normalized == "//"
                            || normalized.len() == 3
                                && normalized.as_bytes().get(1) == Some(&b':')));
                if !preserve_separator && normalized.ends_with('/') {
                    normalized.pop();
                }
                Some(normalized.into())
            };
            if (replace && arity == 3) || (!replace && arity == 2) {
                let cache_index = if replace { 2 } else { 1 };
                let cache =
                    with_selected_resident_term(terms, self.process.x_regs[cache_index], |value| {
                        value.as_atom().map_err(|_| ())?.ok_or(())
                    })
                    .ok()?;
                if !matches!(cache.as_str(), "cache" | "nocache") {
                    return None;
                }
            }
            let prepend = matches!(func_name, "add_patha" | "add_pathsa");
            let operation = if replace {
                let application =
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| match value
                        .as_atom()
                        .map_err(|_| ())?
                    {
                        Some(atom) => Ok(atom.as_str().to_owned()),
                        None => decode_selected_charlist_ref(value),
                    })
                    .ok()?;
                let path =
                    with_selected_resident_term(terms, self.process.x_regs[1], |value| match value
                        .as_atom()
                        .map_err(|_| ())?
                    {
                        Some(atom) => Ok(atom.as_str().to_owned()),
                        None => decode_selected_charlist_ref(value),
                    })
                    .ok()?;
                CodeServiceOperation::ReplacePath {
                    application,
                    // code_server:check_pars normalizes both atom and list dirs.
                    path: normalize_directory(path)?,
                }
            } else if matches!(func_name, "add_paths" | "add_pathsa" | "add_pathsz") {
                // Invalid directory elements are handled by code.beam's
                // normalize_paths; improper outer lists retain its exact frame.
                let paths =
                    decode_selected_code_paths(terms, self.process.x_regs[0], normalize_directory)
                        .ok()??;
                CodeServiceOperation::AddPaths { paths, prepend }
            } else {
                // Single-directory public guards accept lists, not atoms or binaries.
                let path = decode_selected_charlist(terms, self.process.x_regs[0]).ok()?;
                CodeServiceOperation::AddPath {
                    path: normalize_directory(path)?,
                    prepend,
                }
            };
            let work = match &operation {
                CodeServiceOperation::AddPath { path, .. } => path.as_os_str().len(),
                CodeServiceOperation::AddPaths { paths, .. } => {
                    paths.iter().fold(paths.len(), |work, path| {
                        work.saturating_add(path.as_os_str().len())
                    })
                }
                CodeServiceOperation::ReplacePath { application, path } => {
                    application.len().saturating_add(path.as_os_str().len())
                }
                _ => unreachable!("the selected path mutation has an exact typed operation"),
            };
            self.process.charge_resident_yielding_reductions(
                u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
            );
            Some(operation)
        } else {
            None
        };

        let selected_path_mutation = selected_path_mutation_operation.is_some();

        let selected_del_path_operation =
            if module_name == "code" && func_name == "del_path" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let atom = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())
                })
                .ok()?;
                let target = match atom {
                    Some(atom) => atom.as_str().to_owned(),
                    None => decode_selected_charlist(terms, self.process.x_regs[0]).ok()?,
                };
                Some(CodeServiceOperation::DelPath(target))
            } else {
                None
            };

        let selected_del_path = selected_del_path_operation.is_some();

        let selected_set_path_decision =
            if module_name == "code" && func_name == "set_path" && matches!(arity, 1 | 2) {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                if arity == 2 {
                    let cache =
                        with_selected_resident_term(terms, self.process.x_regs[1], |value| {
                            value.as_atom().map_err(|_| ())?.ok_or(())
                        })
                        .ok()?;
                    if !matches!(cache.as_str(), "cache" | "nocache") {
                        return None;
                    }
                }
                // OTP normalize_paths/3 walks the entire proper list. Invalid
                // directory elements return a value without contacting the
                Some(
                    decode_selected_code_paths(terms, self.process.x_regs[0], |path| {
                        Some(std::path::PathBuf::from(path))
                    })
                    .ok()?,
                )
            } else {
                None
            };

        if selected_set_path_decision
            .as_ref()
            .is_some_and(Option::is_none)
        {
            let resident_site = if is_tail {
                ResidentStatelessBifSite::CallExtOnly
            } else {
                ResidentStatelessBifSite::CallExt
            };
            let owner = self.cur_module.owner().dispatch_borrow();
            trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
            if self.process.selected_compatibility_build_replay_ready(
                resident_site,
                is_tail,
                &owner.0,
            ) {
                return Some(
                    self.process
                        .replay_selected_compatibility_build(resident_site, is_tail, owner)
                        .and_then(|()| self.finish_resident_stateless_bif_replay()),
                );
            }
            let answer = ResidentCompatibilityBuildAnswer::Tuple2Atoms(
                erly_symbols::Atom::known("error"),
                erly_symbols::Atom::known("bad_directory"),
            );
            return Some(
                self.process
                    .prepare_selected_compatibility_build(resident_site, is_tail, owner, answer)
                    .and_then(|()| self.finish_resident_stateless_bif_replay()),
            );
        }

        let selected_set_path_operation = selected_set_path_decision
            .flatten()
            .map(CodeServiceOperation::SetPath);

        let selected_set_path = selected_set_path_operation.is_some();

        let selected_modified_modules_operation =
            (module_name == "code" && func_name == "modified_modules" && arity == 0)
                .then_some(CodeServiceOperation::ModifiedModules);

        let selected_modified_modules = selected_modified_modules_operation.is_some();

        let selected_delete_operation =
            if module_name == "code" && func_name == "delete" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                })
                .ok()?;
                Some(CodeServiceOperation::Delete { module, raw: false })
            } else {
                None
            };

        let selected_delete = selected_delete_operation.is_some();

        let selected_query_operation = match (module_name, func_name, arity) {
            ("code", "all_available", 0) => Some(CodeServiceOperation::AllAvailable),
            ("code", "get_object_code", 1) => {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                })
                .ok()?;
                Some(CodeServiceOperation::GetObjectCode(module))
            }
            ("code" | "code_server", "is_loaded", 1) => {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())
                })
                .ok()?;
                if let Some(module) = module {
                    Some(CodeServiceOperation::IsLoaded(module))
                } else if module_name == "code_server" {
                    // OTP's private moddb contains module atom keys only, but
                    // its unguarded lookup accepts every valid Erlang key.
                    let site = if is_tail {
                        ResidentStatelessBifSite::CallExtOnly
                    } else {
                        ResidentStatelessBifSite::CallExt
                    };
                    let owner = self.cur_module.owner().dispatch_borrow();
                    return Some(
                        self.process
                            .prepare_selected_compatibility_build(
                                site,
                                is_tail,
                                owner,
                                ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known(
                                    "false",
                                )),
                            )
                            .and_then(|()| self.finish_resident_stateless_bif_replay()),
                    );
                } else {
                    None
                }
            }
            _ => None,
        };

        let selected_which_operation =
            if module_name == "code" && func_name == "which" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module = with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_atom().map_err(|_| ())?.ok_or(())
                })
                .ok()?;
                Some(CodeServiceOperation::Which(module))
            } else {
                None
            };

        let selected_which = selected_which_operation.is_some();

        let selected_where_is_file_operation =
            if module_name == "code" && func_name == "where_is_file" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let filename = decode_selected_charlist(terms, self.process.x_regs[0]).ok()?;
                Some(CodeServiceOperation::WhereIsFile(filename))
            } else {
                None
            };

        let selected_where_is_file = selected_where_is_file_operation.is_some();

        let selected_module_status_operation =
            if module_name == "code" && func_name == "module_status" && arity == 0 {
                Some(CodeServiceOperation::ModuleStatus(ModuleStatusRequest::All))
            } else if module_name == "code" && func_name == "module_status" && arity == 1 {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let request =
                    match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_atom().map_err(|_| ())?.ok_or(())
                    }) {
                        Ok(module) => ModuleStatusRequest::One(module),
                        Err(()) => ModuleStatusRequest::Many(
                            decode_selected_atom_list(terms, self.process.x_regs[0]).ok()?,
                        ),
                    };
                Some(CodeServiceOperation::ModuleStatus(request))
            } else {
                None
            };

        let selected_module_status = selected_module_status_operation.is_some();
        let operation = if selected_ensure_loaded {
            selected_ensure_loaded_operation
        } else if selected_ensure_modules_loaded {
            selected_ensure_modules_loaded_operation
        } else if selected_load_file {
            selected_load_file_operation
        } else if selected_load_abs {
            selected_load_abs_operation
        } else if selected_load_binary {
            selected_load_binary_operation
        } else if selected_stick_dir {
            selected_stick_dir_operation
        } else if selected_stick_module {
            selected_stick_module_operation
        } else if selected_path_mutation {
            selected_path_mutation_operation
        } else if selected_del_path {
            selected_del_path_operation
        } else if selected_set_path {
            selected_set_path_operation
        } else if selected_modified_modules {
            selected_modified_modules_operation
        } else if selected_delete {
            selected_delete_operation
        } else if selected_query_operation.is_some() {
            selected_query_operation
        } else if selected_which {
            selected_which_operation
        } else if selected_where_is_file {
            selected_where_is_file_operation
        } else if selected_module_status {
            selected_module_status_operation
        } else if module_name == "code" {
            {
                // Every selected resident code-service operation has an
                // explicit typed admission above. Leave the remaining
                // `code.beam` wrappers in control for operations without a
                // typed resident admission.
                return None;
            }
        } else if module_name == "erlang" && func_name == "delete_module" && arity == 1 {
            {
                let terms = self.proc_ctx.as_deref()?.term_context?;
                let module =
                    match with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_atom().map_err(|_| ())?.ok_or(())
                    }) {
                        Ok(module) => module,
                        Err(()) => {
                            return Some(Err(self
                                .process
                                .request_bif_badarg_materialization("erlang", "delete_module", 1)
                                .unwrap_or_else(
                                    InterpError::ResidentExceptionMaterializationFailed,
                                )));
                        }
                    };
                Some(CodeServiceOperation::Delete { module, raw: true })
            }
        } else {
            return None;
        };

        if let Some(operation) = operation {
            let submission = self.proc_ctx.as_ref().and_then(|ctx| {
                let caller = ctx.resident_ops.current_pid()?.clone();

                Some((ctx.code_service.as_ref()?.clone(), caller))
            });
            if let Some((service, caller)) = submission {
                trace_call_ext_intercept(is_tail, module_name, func_name, dest_arity);
                let future = match operation {
                    CodeServiceOperation::LoadBinary {
                        module,
                        filename,
                        binary,
                    } => {
                        assert!(
                            self.process.pending_load_binary_purge.is_none(),
                            "one process owns at most one load-binary operation"
                        );
                        let (control, future) =
                            service.submit_load_binary(caller, module, filename, binary);
                        self.process.pending_load_binary_purge =
                            Some(PendingLoadBinaryPurge::Initial(control));
                        future
                    }
                    operation => service.submit(caller, operation),
                };
                return Some(self.bif_trap_step(future, is_tail));
            }
        }

        if selected_ensure_loaded {
            // Keep an unavailable selected load in interpreted `code.beam`;
            // the synchronous raw-term query is not a selected fallback.
            return None;
        }

        if selected_ensure_modules_loaded {
            // Keep an unavailable selected load in interpreted `code.beam`;
            // the synchronous raw-term operation is not a selected fallback.
            return None;
        }

        if selected_load_file || selected_load_abs {
            // Keep an unavailable selected load in interpreted `code.beam`;
            // the synchronous raw-term operation is not a selected fallback.
            return None;
        }

        if selected_load_binary {
            // The private purge handshake requires the scheduler code
            // service; no owning-term compatibility dispatcher may answer it.
            return None;
        }

        if selected_stick_dir {
            // Keep an unavailable selected sticky mutation in interpreted
            // code.beam; the raw-term compatibility dispatcher is withdrawn.
            return None;
        }

        if selected_stick_module {
            // Keep an unavailable selected mutation in interpreted code.beam;
            // the synchronous raw-term operation is not a selected fallback.
            return None;
        }

        if selected_path_mutation
            || selected_del_path
            || selected_set_path
            || selected_modified_modules
        {
            // Path mutations and module-status work belong to the code
            // service; the raw-term compatibility dispatcher is withdrawn.
            return None;
        }

        if selected_delete {
            // Keep an unavailable selected mutation in interpreted code.beam;
            // the synchronous raw-term operation is not a selected fallback.
            return None;
        }

        if selected_which {
            // A selected process without a live code-service admission must
            // continue through loaded `code.beam`; it must never recover the
            // synchronous raw-term query below.
            return None;
        }

        if selected_where_is_file {
            // Keep an unavailable selected query in interpreted code.beam;
            // the synchronous raw-term query is not a selected fallback.
            return None;
        }

        if selected_module_status {
            // Keep an unavailable selected query in interpreted code.beam;
            // the synchronous raw-term query is not a selected fallback.
            return None;
        }
        if module_name != "code" {
            return None;
        }

        {
            // Selected calls either submitted one of the typed operations
            // above or continue in loaded code. The compatibility dispatcher
            // owns Terms and cannot serve as a resident fallback.
            None
        }
    }

    /// Select only the entry debit of an already named canonical BIF.
    /// This pure peek admits no callable generation, load, callback or effect.
    /// Actual dispatch retains all of its ordinary validation and errors.
    fn selected_instruction_cost(
        &self,
        instruction: &Instruction,
        owner: &ExecutionModuleDispatchBorrow,
        ip: usize,
    ) -> u32 {
        let ordinary = P::CostModel::cost(instruction);
        if ordinary == 0 {
            return ordinary;
        }
        if matches!(instruction, Instruction::Send) {
            return if self.process.save_calls_depth.is_some() {
                0
            } else {
                ordinary
            };
        }
        if !matches!(
            instruction,
            Instruction::CallExt { .. }
                | Instruction::CallExtOnly { .. }
                | Instruction::Apply { .. }
                | Instruction::ApplyLast { .. }
                | Instruction::CallFun { .. }
                | Instruction::CallFunLast { .. }
                | Instruction::CallFun2 { .. }
                | Instruction::CallFun2Last { .. }
        ) {
            return ordinary;
        }
        // OTP lowers these original exports to apply instructions. Keep a
        // custom provider's descriptor authoritative, and inspect the target
        // only when the existing native-entry intercept owns this call.
        let apply_export = match instruction {
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
                native_entry_intercept_kind(
                    owner.atom(dest.module).atom().as_str(),
                    owner.atom(dest.function).atom().as_str(),
                    dest.arity,
                )
                .filter(|kind| {
                    matches!(
                        kind,
                        NativeEntryInterceptKind::Apply2 | NativeEntryInterceptKind::Apply3
                    )
                })
                .filter(|_| {
                    self.bif_table
                        .resolve_bif(
                            owner.atom(dest.module).atom(),
                            owner.atom(dest.function).atom(),
                            dest.arity,
                        )
                        .is_none()
                })
            }
            _ => None,
        };
        let direct = apply_export.is_none()
            && matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            );
        let target = self
            .process
            .gates
            .resident_stateless_bif()
            .as_ref()
            .and_then(|holder| {
                if holder.resume_ip != ip || !holder.owner.same_dispatch_owner(owner) {
                    return None;
                }
                match holder.target {
                    ResidentBifTarget::Stateless(bif)
                    | ResidentBifTarget::ProcessDictionary { bif, .. } => {
                        self.bif_table.saved_call_dispatch(bif)
                    }
                    _ => None,
                }
            })
            .or_else(|| match instruction {
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                    if apply_export.is_some() =>
                {
                    self.apply_export_entry_dispatch(apply_export?)
                }
                Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest
                    .bif_ref()
                    .and_then(|bif| self.bif_table.saved_call_dispatch(bif))
                    .or_else(|| {
                        original_mfa_entry_dispatch(
                            self.bif_table,
                            owner.atom(dest.module).atom(),
                            owner.atom(dest.function).atom(),
                            dest.arity,
                        )
                    }),
                Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => {
                    let (module, function) =
                        self.project_selected_apply_target(*arity as usize).ok()??;
                    original_mfa_entry_dispatch(
                        self.bif_table,
                        module.atom(),
                        function.atom(),
                        *arity,
                    )
                }
                Instruction::CallFun { arity } | Instruction::CallFunLast { arity, .. } => {
                    let word = *self.process.x_regs.get(*arity as usize)?;
                    self.external_fun_entry_dispatch(word, *arity)
                }
                Instruction::CallFun2 { arity, fun_reg }
                | Instruction::CallFun2Last { arity, fun_reg, .. } => {
                    let word = match fun_reg {
                        Register::X(index) => *self.process.x_regs.get(usize::from(*index))?,
                        Register::Y(index) => {
                            let offset = self.process.y_top.checked_sub(usize::from(*index) + 1)?;
                            *self.process.y_stack.get(offset)?
                        }
                    };
                    self.external_fun_entry_dispatch(word, *arity)
                }
                _ => None,
            });
        select_original_entry_debit(
            ordinary,
            direct,
            self.process.save_calls_depth.is_some(),
            target,
        )
    }

    fn apply_export_entry_dispatch(
        &self,
        kind: NativeEntryInterceptKind,
    ) -> Option<dreamvm_bif_erlang::SavedCallDispatch> {
        let terms = self.proc_ctx.as_ref()?.term_context?;
        let (argument_index, limit) = match kind {
            NativeEntryInterceptKind::Apply2 => (1, X_REG_COUNT.saturating_sub(1)),
            NativeEntryInterceptKind::Apply3 => (2, X_REG_COUNT),
            NativeEntryInterceptKind::Send => return None,
        };
        let arguments = *self.process.x_regs.get(argument_index)?;
        let SelectedApplyListShape::Proper(arity) =
            classify_selected_apply_list(terms, arguments, limit).ok()?
        else {
            return None;
        };
        let arity = u32::try_from(arity).ok()?;
        match kind {
            NativeEntryInterceptKind::Apply2 => {
                self.external_fun_entry_dispatch(*self.process.x_regs.first()?, arity)
            }
            NativeEntryInterceptKind::Apply3 => {
                let (module, function) = self.project_selected_apply_target(0).ok()??;
                original_mfa_entry_dispatch(self.bif_table, module.atom(), function.atom(), arity)
            }
            NativeEntryInterceptKind::Send => None,
        }
    }

    fn external_fun_entry_dispatch(
        &self,
        word: ProcessWord,
        arity: u32,
    ) -> Option<dreamvm_bif_erlang::SavedCallDispatch> {
        let terms = self.proc_ctx.as_ref()?.term_context?;
        with_selected_resident_term(terms, word, |term| {
            let metadata = term.fun_metadata().map_err(|_| ())?;
            Ok(metadata.and_then(|metadata| {
                if metadata.kind() != dreamvm_term::FunKind::External || metadata.arity() != arity {
                    return None;
                }
                original_mfa_entry_dispatch(
                    self.bif_table,
                    metadata.module().atom(),
                    metadata.function().atom(),
                    arity,
                )
            }))
        })
        .ok()
        .flatten()
    }

    fn project_selected_apply_target(
        &self,
        arity: usize,
    ) -> Result<Option<(AtomIndex, AtomIndex)>, InterpError> {
        let module_word = self
            .process
            .x_regs
            .get(arity)
            .copied()
            .unwrap_or(self.process.nil_word);
        let function_word = self
            .process
            .x_regs
            .get(arity.saturating_add(1))
            .copied()
            .unwrap_or(self.process.nil_word);
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let module = with_selected_resident_term(terms, module_word, |value| {
            let Some(index) = value.atom_registry_index() else {
                return Ok(None);
            };
            dreamvm_term::atom_registry::resolve(index)
                .map(|entry| Some(entry.atom_index().clone()))
                .ok_or(())
        })
        .map_err(|_| InterpError::MalformedLexicalOperand)?;
        let function = with_selected_resident_term(terms, function_word, |value| {
            let Some(index) = value.atom_registry_index() else {
                return Ok(None);
            };
            dreamvm_term::atom_registry::resolve(index)
                .map(|entry| Some(entry.atom_index().clone()))
                .ok_or(())
        })
        .map_err(|_| InterpError::MalformedLexicalOperand)?;
        Ok(match (module, function) {
            // These names can become original arguments to a loaded error
            // handler. Preserve their real resident registry coordinates;
            // name-only lookup wrappers with a dummy index cannot be repacked.
            (Some(module), Some(function)) => Some((module, function)),
            _ => None,
        })
    }

    fn project_selected_apply_arguments(
        &mut self,
        arguments: ExecutionWord,
        arity: usize,
    ) -> Result<(), InterpError> {
        if let Some(last) = arity.checked_sub(1)
            && !self.process.ensure_x(last)
        {
            return Err(InterpError::RegisterOutOfBounds {
                reg: Register::X(u16::try_from(last).unwrap_or(u16::MAX)),
            });
        }
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let mut cursor = arguments;
        for ordinal in 0..arity {
            let mut head = self.process.nil_word;
            let shape = terms
                .project_list_cell_into(&mut cursor, &mut head)
                .map_err(|_| InterpError::MalformedLexicalOperand)?;
            if shape != dreamvm_term::RegionSetResidentListCell::Cons {
                return Err(InterpError::MalformedLexicalOperand);
            }
            self.process.x_regs[ordinal] = head;
        }
        let terminal_is_nil = with_selected_resident_term(terms, cursor, |term| Ok(term.is_nil()))
            .map_err(|_| InterpError::MalformedLexicalOperand)?;
        if !terminal_is_nil {
            return Err(InterpError::MalformedLexicalOperand);
        }
        Ok(())
    }

    // Resolve the preloaded trap target before changing X0 so autoload retries
    // retain the original public arguments. kernel_refc owns enable references.
    fn try_intercept_selected_scheduler_wall_time(
        &mut self,
        site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let context = self.proc_ctx.as_deref()?;
        let terms = context.term_context?;
        let key = *self.process.x_regs.first()?;
        if !with_selected_resident_term(terms, key, |value| {
            value.atom_name_is("scheduler_wall_time").map_err(|_| ())
        })
        .ok()?
        {
            return None;
        }
        let value = *self.process.x_regs.get(1)?;
        let boolean = with_selected_resident_term(terms, value, |value| {
            value
                .as_atom()
                .map(|atom| atom.is_some_and(|atom| matches!(atom.as_str(), "true" | "false")))
                .map_err(|_| ())
        })
        .ok()?;
        if !boolean {
            return Some(Err(self
                .process
                .request_bif_badarg_materialization("erlang", "system_flag", 2)
                .unwrap_or_else(
                    InterpError::ResidentExceptionMaterializationFailed,
                )));
        }
        let module = AtomIndex::pack(Atom::known("erts_internal"), 0, 0);
        let function = AtomIndex::pack(Atom::known("system_flag_scheduler_wall_time"), 0, 0);
        let resolution = resolve_dynamic_mfa_target(
            self.cur_module.owner(),
            context
                .module_table
                .as_ref()
                .or(self.process.module_table.as_ref()),
            context.code_server.as_deref(),
            &module,
            &function,
            1,
        );
        let (owner, entry_ip) = match resolution {
            DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => (owner, entry_ip),
            DirectMfaTargetResolution::Absent
                if context.code_server.is_some()
                    && !self.process.autoload_already_failed(&module) =>
            {
                self.save_dispatch_module();
                return Some(Err(InterpError::ModuleNotLoaded {
                    module,
                    resume_ip: self.process.ip,
                }));
            }
            _ => {
                return Some(Err(InterpError::ProcessBifPrepublicationFailed {
                    failure: ResidentStatelessBifFailure::Dispatch,
                }));
            }
        };
        if !site.is_tail() && self.process.try_reserve_return_frames(1).is_err() {
            return Some(Err(InterpError::SelectedTraceSemanticService {
                resume_ip: self.process.ip,
                allocation_retry: true,
            }));
        }
        // Keep the public call's already admitted trace frame underneath the
        // helper frame. The helper does not emit a second public entry event.
        self.process.x_regs[0] = value;
        if site.is_tail() {
            self.enter_tail_module(owner);
        } else {
            let caller = self.cur_module.replace(owner);
            self.process.push_return_frame(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module: Some(caller),
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_trace: None,
                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        self.process.ip = entry_ip;
        Some(Ok(DispatchStep::Continue))
    }

    fn dispatch_selected_apply_mfa(
        &mut self,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
        site: DispatchSite,
        label: &'static str,
    ) -> Result<DispatchStep, InterpError> {
        match self.dispatch_resolved_mfa(module.atom(), function.atom(), arity, site, None, None) {
            MfaDispatchOutcome::Handled(step) => return step,
            MfaDispatchOutcome::FallThrough => {}
        }

        self.dispatch_selected_apply_mfa_fallback(module, function, arity, site, label)
    }

    fn dispatch_selected_apply_mfa_fallback(
        &mut self,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
        site: DispatchSite,
        label: &'static str,
    ) -> Result<DispatchStep, InterpError> {
        let module_name = module.atom().as_str();
        let function_name = function.atom().as_str();
        let (code_server, module_table) = match self.proc_ctx.as_ref() {
            Some(context) => (
                context.code_server.as_deref(),
                context
                    .module_table
                    .as_ref()
                    .or(self.process.module_table.as_ref()),
            ),
            None => (None, self.process.module_table.as_ref()),
        };
        let can_autoload = code_server.is_some();
        let resolution = resolve_dynamic_mfa_target(
            self.cur_module.owner(),
            module_table,
            code_server,
            &module,
            &function,
            arity,
        );
        let (target_owner, entry_ip) = match resolution {
            DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => (owner, entry_ip),
            DirectMfaTargetResolution::CurrentMissingExport { owner } => {
                let dispatched_to_handler = match self.try_dispatch_error_handler(
                    &module,
                    &function,
                    arity,
                    site.is_tail(),
                )? {
                    UndefinedFunctionHandlerDisposition::StockDefault => self
                        .try_dispatch_module_undefined_handler_with_entry(
                            &module,
                            &function,
                            arity,
                            UndefinedFunctionEntryMode::Opcode {
                                is_tail: site.is_tail(),
                            },
                            Some(owner),
                        )?,
                    UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                    UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                };
                if dispatched_to_handler {
                    return Ok(DispatchStep::Continue);
                }
                trace_dispatch(
                    label,
                    module_name,
                    function_name,
                    arity,
                    DispatchOutcome::Undef,
                );
                return Err(self
                    .process
                    .request_synthetic_undef_materialization(
                        module.atom().clone(),
                        function.atom().clone(),
                        arity as usize,
                        site.is_tail(),
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
            DirectMfaTargetResolution::Absent => {
                return self.signal_autoload(
                    label,
                    module,
                    function,
                    arity,
                    can_autoload,
                    site.is_tail(),
                );
            }
        };
        trace_dispatch(
            label,
            module_name,
            function_name,
            arity,
            DispatchOutcome::UserModule,
        );
        if site.is_tail() {
            self.enter_tail_module(target_owner);
        } else {
            let return_module = Some(self.cur_module.replace(target_owner));
            self.process.push_return_frame(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module,
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_trace: None,

                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        self.process.ip = entry_ip;
        self.finish_resolved_beam_entry(arity, entry_ip, None)
    }

    /// Root one outer dynamic-apply input frame before target dispatch may
    /// replace X registers. The fallible host allocation precedes every
    /// source-detaching BIF request, so retaining the frame after such a
    /// request cannot fail.
    fn push_selected_dynamic_apply_outer(
        &mut self,
        roots: [ProcessWord; 3],
        arity: usize,
    ) -> Result<(), InterpError> {
        debug_assert!(arity == 2 || arity == 3);
        self.process
            .pending_dynamic_apply_outer
            .try_reserve(1)
            .map_err(|_| {
                self.process
                    .request_system_limit_materialization()
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)
            })?;
        self.process
            .pending_dynamic_apply_outer
            .push(SelectedDynamicApplyOuter {
                resume_ip: self.process.ip,
                owner: ExecutionModuleCatchOwner(Arc::clone(&self.cur_module.owner().record)),
                roots,
                arity,
            });
        Ok(())
    }

    fn finish_selected_dynamic_apply_outer(&mut self, step: &Result<DispatchStep, InterpError>) {
        if self.process.pending_dynamic_apply_outer.is_empty() {
            // A target may install its exception terminal before returning to
            // this dispatch site; that terminal already retired every frame.
            self.process.pending_dynamic_apply_ready_result = None;
            return;
        }
        // ETS result preparation can yield at the original apply while its
        // retired sources still await the postlease tail. Keep the same outer
        // inputs until that tail runs, just as for its source requests.
        let ets_retirement_yield = self.process.pending_ets_clear_retirement.is_some()
            && matches!(step, Ok(DispatchStep::Yield { resume_ip }) if *resume_ip == self.process.ip);
        let process_prebody = self
            .process
            .parked_direct_process_bif_trap
            .as_ref()
            .is_some_and(|holder| {
                matches!(
                    holder.stage,
                    ParkedResidentProcessBifTrapStage::BeforeBody
                        | ParkedResidentProcessBifTrapStage::Declined
                )
            });
        if selected_dynamic_apply_retains_outer(step)
            || ets_retirement_yield
            || process_prebody
            || self.paid_call_prebody_yield(step)
        {
            self.process.pending_dynamic_apply_ready_result = None;
            self.process.pending_dynamic_apply_replay = true;
        } else if self.process.pending_dynamic_apply_replay {
            // A nested source request was converted into a terminal by this
            // outer dispatch. The scheduler will not replay it.
            self.process.pending_dynamic_apply_outer.clear();
            self.process.pending_dynamic_apply_replay = false;
            self.process.pending_dynamic_apply_ready_result = None;
        } else {
            self.process
                .pending_dynamic_apply_outer
                .pop()
                .expect("dynamic apply returns with its outer input frame");
            if self.process.pending_dynamic_apply_outer.is_empty() {
                self.process.pending_dynamic_apply_ready_result = None;
            }
        }
    }

    /// Dispatch the centrally admitted `erlang:apply/3` intercept.
    ///
    /// [`native_entry_intercept_kind`] selects this body from the same ordered
    /// descriptors exposed to native-entry catalog construction. The result is
    /// `Some(Ok(step))` when handled or `Some(Err(_))` on badarg, undef, or BIF
    /// failure.
    ///
    /// Shared by `op_call_ext` (`is_tail=false`) and `op_call_ext_only`
    /// (`is_tail=true`). The two paths differ in:
    /// - The trace label (`CallExtApply3` vs `CallExtOnlyApply3`).
    /// - BIF success: non-tail does `ip += 1` and falls through to
    ///   `DispatchStep::Continue`; tail pops the call stack via
    ///   `tail_return_step` (with explicit `APPLY_FUN_RETURN_SENTINEL` +
    ///   trap handling so a trap from a top-level tail BIF is rejected
    ///   rather than corrupting the dispatch state).
    /// - UserCall: non-tail pushes a return frame before swapping
    ///   `cur_module`/`ip`; tail swaps directly.
    /// - ProcessBif success: non-tail `ip += 1`; tail `tail_return_step`.
    ///
    /// OTP: `erlang:apply/3` is not a regular BIF -- the emulator special-
    /// cases it in `beam_emu.c` `call_ext*` to expand the arg list into
    /// registers and jump directly to the target. DREAM mirrors this via
    /// `module_table` cross-module dispatch.
    fn try_intercept_apply3(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        debug_assert_eq!(
            native_entry_intercept_kind(module_name, func_name, arity),
            Some(NativeEntryInterceptKind::Apply3),
        );

        let apply_m = *self.process.x_regs.first()?;
        let apply_f = *self.process.x_regs.get(1)?;
        let apply_a = *self.process.x_regs.get(2)?;
        let terms = self.proc_ctx.as_ref()?.term_context?;
        let module = with_selected_resident_term(terms, apply_m, |value| {
            let index = value.atom_registry_index().ok_or(())?;
            dreamvm_term::atom_registry::resolve(index)
                .map(|entry| entry.name())
                .ok_or(())
        })
        .ok();
        let function = with_selected_resident_term(terms, apply_f, |value| {
            let index = value.atom_registry_index().ok_or(())?;
            dreamvm_term::atom_registry::resolve(index)
                .map(|entry| entry.name())
                .ok_or(())
        })
        .ok();
        let (module, function) = match (module, function) {
            (Some(module), Some(function)) => {
                let atoms = self.proc_ctx.as_ref()?.atom_table;
                let module = atoms.intern(module).ok()?;
                let function = atoms.intern(function).ok()?;
                (module, function)
            }
            _ => {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "apply", 3)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
        };
        let argument_count = match classify_selected_apply_list(terms, apply_a, X_REG_COUNT) {
            Ok(SelectedApplyListShape::Proper(arity)) => arity,
            Ok(SelectedApplyListShape::Badarg) => {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "apply", 3)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            Ok(SelectedApplyListShape::SystemLimit) => {
                return Some(Err(self
                    .process
                    .request_system_limit_materialization()
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            Err(error) => return Some(Err(error)),
        };
        let argument_count = match u32::try_from(argument_count) {
            Ok(argument_count) => argument_count,
            Err(_) => {
                return Some(Err(self
                    .process
                    .request_system_limit_materialization()
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
        };
        if let Err(error) = self.push_selected_dynamic_apply_outer([apply_m, apply_f, apply_a], 3) {
            return Some(Err(error));
        }
        if let Err(error) = self.project_selected_apply_arguments(apply_a, argument_count as usize)
        {
            self.process.pending_dynamic_apply_outer.pop();
            return Some(Err(error));
        }
        let site = DispatchSite::Apply3 { is_tail };
        let label = if is_tail {
            "CallExtOnlyApply3"
        } else {
            "CallExtApply3"
        };
        let step = self.dispatch_selected_apply_mfa(module, function, argument_count, site, label);
        self.finish_selected_dynamic_apply_outer(&step);
        let activation_pending = matches!(&step, Err(InterpError::ModuleActivationPending { .. }));
        let callable_pending = matches!(&step, Err(InterpError::CallablePurgePending { .. }));
        let retry_same_instruction = selected_dynamic_mfa_requires_register_restore(&step)
            || self.paid_call_prebody_yield(&step);
        if activation_pending {
            self.process.rebase_module_activation_retry_on_registers();
        }
        if callable_pending {
            self.process
                .rebase_direct_callable_admission_retry_x0(apply_m);
        }
        if retry_same_instruction {
            self.process.x_regs[0] = apply_m;
            self.process.x_regs[1] = apply_f;
            self.process.x_regs[2] = apply_a;
        }
        Some(step)
    }

    /// Dispatch the centrally admitted `erlang:apply/2` intercept.
    ///
    /// [`native_entry_intercept_kind`] selects this body from the same ordered
    /// descriptors exposed to native-entry catalog construction. The result is
    /// `Some(Ok(step))` when dispatched or `Some(Err(_))` on validation or
    /// autoload failure.
    ///
    /// Shared by op_call_ext (non-tail) and op_call_ext_only (tail). The two
    /// paths differ only in whether a return frame is pushed (non-tail) or the
    /// target returns directly through the caller's continuation (tail).
    /// External funs project their MFA into the same selected direct-MFA
    /// disposition as `apply/3`; local closures retain CallFun resolution and
    /// `undefined_lambda/3`. Source-free and process-owned scheduler services
    /// restore the original `Fun` and `Args` before same-IP replay. A callable
    /// purge first rebases its armed direct X0 sidecar to that outer fun. A
    /// resident exception request is already the committed call terminal and
    /// proceeds to unwind without replay. Source-detaching requests retain the
    /// expanded target registers until their scheduler holder accepts them,
    /// while process-owned `PendingApply` frames retain the outer inputs.
    fn try_intercept_apply2(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        self.dispatch_apply2(module_name, func_name, arity, is_tail)
    }

    fn dispatch_apply2(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        debug_assert_eq!(
            native_entry_intercept_kind(module_name, func_name, arity),
            Some(NativeEntryInterceptKind::Apply2),
        );
        let apply_fun = *self.process.x_regs.first()?;
        let apply_arguments = *self.process.x_regs.get(1)?;
        let terms = self.proc_ctx.as_ref()?.term_context?;
        let metadata = match with_selected_resident_term(terms, apply_fun, |fun| {
            fun.fun_metadata().map_err(|_| ())
        }) {
            Ok(metadata) => metadata.map(SelectedFunDispatchMetadata::from),
            Err(()) => return Some(Err(InterpError::MalformedLexicalOperand)),
        };
        let Some(metadata) = metadata else {
            return Some(Err(self
                .process
                .request_call_fun_exception_materialization(
                    0,
                    Some(Register::X(0)),
                    ResidentCallFunExceptionKind::BadFun,
                )
                .unwrap_or_else(
                    InterpError::ResidentExceptionMaterializationFailed,
                )));
        };
        let argument_count = match classify_selected_apply_list(
            terms,
            apply_arguments,
            X_REG_COUNT.saturating_sub(1),
        ) {
            Ok(SelectedApplyListShape::Proper(arity)) => arity,
            Ok(SelectedApplyListShape::Badarg) => {
                return Some(Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "apply", 2)
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            Ok(SelectedApplyListShape::SystemLimit) => {
                return Some(Err(self
                    .process
                    .request_system_limit_materialization()
                    .unwrap_or_else(
                        InterpError::ResidentExceptionMaterializationFailed,
                    )));
            }
            Err(error) => return Some(Err(error)),
        };
        let fun_ordinal = argument_count;
        if !self.process.ensure_x(fun_ordinal) {
            return Some(Err(InterpError::RegisterOutOfBounds {
                reg: Register::X(u16::try_from(fun_ordinal).unwrap_or(u16::MAX)),
            }));
        }
        if let Err(error) = self.push_selected_dynamic_apply_outer(
            [apply_fun, apply_arguments, self.process.nil_word],
            2,
        ) {
            return Some(Err(error));
        }
        if let Err(error) = self.project_selected_apply_arguments(apply_arguments, argument_count) {
            self.process.pending_dynamic_apply_outer.pop();
            return Some(Err(error));
        }
        self.process.x_regs[fun_ordinal] = apply_fun;
        let fun_register = Register::X(
            u16::try_from(fun_ordinal).expect("selected apply/2 reserves a bounded X coordinate"),
        );
        if usize::try_from(metadata.arity).ok() != Some(argument_count) {
            self.process.pending_dynamic_apply_outer.pop();
            return Some(Err(self
                .process
                .request_call_fun_exception_materialization(
                    argument_count,
                    Some(fun_register),
                    ResidentCallFunExceptionKind::BadArity,
                )
                .unwrap_or_else(
                    InterpError::ResidentExceptionMaterializationFailed,
                )));
        }
        let argument_count = u32::try_from(argument_count)
            .expect("selected apply/2 argument count fits the bounded X register bank");
        let site = DispatchSite::Apply2 { is_tail };
        let label = if is_tail {
            "CallExtOnlyApply2"
        } else {
            "CallExtApply2"
        };
        let step = if metadata.kind == dreamvm_term::FunKind::External {
            self.dispatch_selected_apply_mfa(
                metadata.module,
                metadata.function,
                argument_count,
                site,
                label,
            )
        } else {
            self.dispatch_selected_call_fun_with_metadata(
                (fun_register, apply_fun),
                argument_count,
                label,
                site,
                None,
                metadata,
            )
        };
        self.finish_selected_dynamic_apply_outer(&step);
        let activation_pending = matches!(&step, Err(InterpError::ModuleActivationPending { .. }));
        let callable_pending = matches!(&step, Err(InterpError::CallablePurgePending { .. }));
        let retry_same_instruction = selected_dynamic_mfa_requires_register_restore(&step)
            || self.paid_call_prebody_yield(&step);
        if activation_pending {
            self.process.rebase_module_activation_retry_on_registers();
        }
        if callable_pending {
            self.process
                .rebase_direct_callable_admission_retry_x0(apply_fun);
        }
        if retry_same_instruction {
            self.process.x_regs[0] = apply_fun;
            self.process.x_regs[1] = apply_arguments;
        }
        Some(step)
    }

    /// Try the `erlang:hibernate/{0,3}` intercepts. Returns `None` when the
    /// MFA is not a hibernate call; `Some(_)` consumes the call (the caller
    /// returns the inner `Result` directly).
    ///
    /// `op_call_ext` and `op_call_ext_only` both intercept hibernate with
    /// identical semantics: hibernate's stack-discard makes the tail vs
    /// non-tail variants behaviourally indistinguishable. Hoisting the
    /// intercept into one helper keeps the two opcode bodies in sync. See
    /// the inline comments in [`Self::op_call_ext`] for the OTP-28 semantics.
    fn try_intercept_hibernate(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || func_name != "hibernate" {
            return None;
        }

        match dest_arity {
            0 => {
                // OTP 28+ `erlang:hibernate/0` (`i_hibernate`, `emu/ops.tab:896`)
                // runs the SAME `erts_hibernate` as `hibernate/3` -- the heap is
                // full-swept and shrunk -- and only then parks, resuming at the
                // next instruction with `ok` in x0 and the call stack intact.
                // Parking without the shrink (the old `DispatchStep::Wait`) made
                // every `gen_server` hibernate (OTP 29's `gen_server:loop_hibernate`
                // calls `erlang:hibernate/0`) reclaim exactly nothing, and parked
                // unconditionally -- wedging a process whose mailbox was already
                // non-empty. The typed hibernate continuation carries both
                // duties to the scheduler, which owns the heap.
                let resume_ip = self.process.ip + 1;

                let continuation = {
                    let context = self.proc_ctx.as_deref().expect(
                        "hibernate/0 migration dispatch requires the exact current process context",
                    );
                    let terms = context.term_context.expect(
                        "hibernate/0 migration dispatch requires the exact current term context",
                    );
                    let ok = context
                        .atom_table
                        .existing("ok")
                        .expect("the VM atom table must retain the hibernate result atom");
                    do_hibernate0(self.process, terms, &ok, resume_ip)
                };

                self.save_dispatch_module();
                Some(Err(InterpError::Hibernate { continuation }))
            }
            3 => {
                // Bound in its own statement so the shared borrows the
                // resolution takes on `self` end before the arms below mutate
                // the process.
                let setup = resolve_hibernate3(&self.process.x_regs, &self.proc_ctx);
                Some(match setup {
                    HibernateSetup::Ready {
                        entry_ip,
                        module: target_mod,
                        args,
                    } => {
                        if args.len() > self.process.x_regs.len()
                            && self
                                .process
                                .x_regs
                                .try_reserve_exact(args.len() - self.process.x_regs.len())
                                .is_err()
                        {
                            return Some(Err(self
                                .process
                                .request_bif_atom_materialization(
                                    "system_limit",
                                    15,
                                    "erlang",
                                    "hibernate",
                                    3,
                                )
                                .unwrap_or_else(
                                    InterpError::ResidentExceptionMaterializationFailed,
                                )));
                        }
                        let continuation = do_hibernate3(
                            self.process,
                            &mut self.cur_module,
                            entry_ip,
                            target_mod,
                            &args,
                        );
                        // Return the terminal InterpError directly rather than
                        // riding a `Vec<Term>` on `DispatchStep` (which would
                        // give the enum drop glue on every opcode). do_hibernate3
                        // already set cur_module + dispatch_module + process.ip
                        // to the resume MFA, so routing through the generic
                        // scheduler-error arm (whose dispatch_module save is then
                        // a correct no-op) is equivalent to the old
                        // finalize_step path.
                        Err(InterpError::Hibernate { continuation })
                    }

                    HibernateSetup::Badarg => Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "hibernate", 3)
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),

                    HibernateSetup::SystemLimit => Err(self
                        .process
                        .request_bif_atom_materialization(
                            "system_limit",
                            15,
                            "erlang",
                            "hibernate",
                            3,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),

                    HibernateSetup::Undef => Err(self
                        .process
                        .request_hibernate3_undef_materialization()
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed)),

                    HibernateSetup::MalformedSource => Err(InterpError::MalformedLexicalOperand),
                })
            }
            _ => None,
        }
    }

    fn debugger_entry_pending(&self) -> bool {
        self.process.debugger_entry_pending()
    }

    /// Resolve an MFA through the one shared dispatch chain: the ordered
    /// intercept families (`hibernate`, pdict,
    /// `process_info`, `apply/{2,3}`, `check_process_code`, `code` / `init` /
    /// `net_kernel` / `erl_prim_loader` / `file` / password-NIF / os_mon /
    /// `application_controller` / `standard_error`, runtime-BIF, port, send,
    /// `inet:controlling_process`, `persistent_term`), then the static BIF
    /// table, the process-BIF table, the lists/maps higher-order tables,
    /// and the ETS BIF + HO tables.
    ///
    /// This is the single choke-point shared by the direct `CallExt` /
    /// `CallExtOnly` opcodes AND every dynamic apply site (`Apply`,
    /// `ApplyLast`, the external-fun `call_fun` arm, and the
    /// `erlang:apply/{2,3}` intercepts). Before this consolidation the dynamic
    /// sites hand-rolled a *shorter* chain over the term-only `*_for_apply`
    /// shadows, so the trapping families (hibernate, port, cross-process
    /// `process_info`, ...) and the higher-order tables were unreachable via
    /// apply -- `apply(erlang, hibernate, [M,F,A])` and `apply(code,
    /// soft_purge, [Mod])` fell through to a doomed autoload / `undef`, a
    /// silent BEAM-compat divergence. Funnelling all sites through one method
    /// closes the class.
    ///
    /// Returns [`MfaDispatchOutcome::Handled`] when an intercept fired or the
    /// MFA resolved to a BIF / process-BIF / HO-table / runtime-BIF / ETS BIF;
    /// [`MfaDispatchOutcome::FallThrough`] when it is none of those, so the
    /// caller runs its own (per-site) user-module / autoload tail.
    ///
    /// The `try_intercept_*` helpers read their args from `self.process.x_regs`
    /// and take `is_tail`, so the dynamic sites splat the expanded apply args
    /// into the register bank (`install_dynamic_apply_args`) before calling in;
    /// the register layout is identical to a direct `CallExt` of the same MFA.
    ///
    /// `static_bif_hint` is the cached static-table resolution from the
    /// [`dreamvm_ir::ExtFunc::bif_ref`] operand field (populated at IR-lowering
    /// time). When present it replaces the per-call `BifTable::lookup` at the
    /// static-BIF point below. When `None`, the allocation-free nested lookup
    /// stops after the first absent module, function, or arity component unless
    /// `process_bif_hint` proves the direct call site is a process BIF. Dynamic
    /// sites (apply / call_fun) have no `ExtFunc` and pass `None`.
    ///
    /// `process_bif_hint` is the cached process-BIF table index from
    /// [`dreamvm_ir::ExtFunc::process_bif_index`]. It is consumed only after
    /// all intercepts that precede process-BIF dispatch have had a chance to
    /// fire.
    /// Whether any arm of [`Self::run_intercept_chain`] can claim a call into
    /// `module_name`.
    ///
    /// Each arm of that chain begins by rejecting every module but its own, so
    /// this is the union of those modules. A call into any other module -- every
    /// ordinary OTP library module and all user code -- skips the chain.
    ///
    /// `module_may_intercept_covers_the_chains_modules` checks the shared
    /// module list and ordinary modules that must skip the chain.
    fn module_may_intercept(module_name: &str) -> bool {
        matches!(
            module_name,
            // erlang / erts_internal / dreamvm: hibernate, pdict,
            // process_info, apply/2,3, check_process_code,
            // runtime BIFs, ports, send, monitor, demonitor.
            "erlang"
                | "erts_internal"
                | "dreamvm"
                | "dreamvm_on_load_coordinator"
                | "dreamvm_user_io"
                // code loading and purging.
                | "code"
                | "code_server"
                | "erts_code_purger"
                // boot, distribution, and loader entry points.
                | "init"
                | "net_kernel"
                | "gen_server"
                | "erl_prim_loader"
                | "inet_gethost_native"
                // file access, including the embedded-OTP virtual root.
                | "file"
                | "prim_file"
                // OS monitoring (`OS_MON_MODULES`).
                | "os_mon"
                // password NIF wrappers (`PASSWORD_NIF_MODULES`).
                | "Elixir.Bcrypt.Base"
                | "Elixir.Argon2.Base"
                | "Elixir.Pbkdf2.Base"
                // application, release, and node lifecycle.
                | "application_controller"
                | "release_handler"
                | "heart"
                | "standard_error"
                // sockets whose owner handover flushes the caller's mailbox.
                | "gen_tcp"
                | "gen_udp"
                | "inet_tcp"
                | "inet6_tcp"
                | "local_tcp"
                | "inet_udp"
                | "gen_sctp"
                // remaining single-module arms.
                | "persistent_term"
                | "unicode"
                | "error_logger"
                | "records"
        )
    }

    /// The ordered intercept chain: the arms `dispatch_resolved_mfa` runs
    /// before the BIF tables, in the order their doc comments require.
    ///
    /// Every arm keys on a specific module, which is why the funnel skips this
    /// whole chain for a module no arm can claim -- see
    /// [`Self::module_may_intercept`]. Returns `None` when no arm claimed the
    /// call, in which case the funnel continues to the static BIF table.
    ///
    /// Selected call preflight completes matching and tracer publication
    /// before this chain can invoke an intercept body.
    fn run_intercept_chain(
        &mut self,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        site: DispatchSite,
    ) -> Option<MfaDispatchOutcome> {
        use MfaDispatchOutcome::Handled;
        let is_tail = site.is_tail();

        // This shared funnel has already qualified wrapper readiness and the
        // original MFA's selected trace preflight.
        if let Some(result) =
            self.try_intercept_direct_classic_birth(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(result));
        }
        if let Some(result) = self.try_intercept_init_stop(module_name, func_name, arity, site) {
            return Some(Handled(result));
        }
        // --- Ordered intercept chain (shared with the direct CallExt path) ---
        // erlang:hibernate/{0,3}: /0 parks + resumes, /3 discards the stack and
        // re-enters via apply(M,F,A). Shared between tail/non-tail (the stack
        // discard makes them behaviourally identical).
        if let Some(res) = self.try_intercept_hibernate(module_name, func_name, arity) {
            return Some(Handled(res));
        }
        // Pdict intercept: erlang:{get,put,erase,get_keys}. The BIF table holds
        // misroute stubs for these (is_builtin/3 + IR-lowering bookkeeping), so
        // the intercept must fire before the BIF lookup below.
        if module_name == "erlang" && Self::is_pdict_intercept(func_name, arity) {
            return Some(Handled(
                self.dispatch_selected_pdict_intercept(func_name, arity, is_tail),
            ));
        }
        if let Some(intercept) = native_entry_intercept_kind(module_name, func_name, arity)
            && intercept != NativeEntryInterceptKind::Send
        {
            // Static apply exports are instructions. OTP also flattens a
            // nested MFA apply/3 in beam_common.c::apply/fixed_apply. Other
            // dynamic exports enter the real erlang wrapper, whose function
            // ingress, code generation and error frames remain authoritative.
            let instruction = site.is_direct()
                || (intercept == NativeEntryInterceptKind::Apply3
                    && matches!(
                        site,
                        DispatchSite::Apply | DispatchSite::ApplyLast | DispatchSite::Apply3 { .. }
                    ));
            if !instruction {
                return Some(MfaDispatchOutcome::FallThrough);
            }
            let result = match intercept {
                NativeEntryInterceptKind::Apply2 => {
                    self.try_intercept_apply2(module_name, func_name, arity, is_tail)
                }
                NativeEntryInterceptKind::Apply3 => {
                    self.try_intercept_apply3(module_name, func_name, arity, is_tail)
                }
                NativeEntryInterceptKind::Send => {
                    unreachable!("send retains its ordered intercept position")
                }
            };
            return Some(Handled(result.expect(
                "the native-entry intercept authority selects a claiming body",
            )));
        }

        if let Some(res) = self.try_intercept_code(module_name, func_name, dest_arity, arity, site)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_init(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_net_kernel_child(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_net_kernel(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_erl_prim_loader(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_inet_gethost_native(
            module_name,
            func_name,
            dest_arity,
            arity,
            is_tail,
        ) {
            return Some(Handled(res));
        }
        // Embedded-OTP read paths (`file`/`prim_file` read_file/open over the
        // virtual root) must be checked before the on-disk `file` intercept and
        // the `prim_file` BIF, which would `open` a nonexistent OS path.
        if let Some(res) =
            self.try_intercept_embedded_file(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_file(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }

        if let Some(res) =
            self.try_intercept_os_mon(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_application_controller(
            module_name,
            func_name,
            dest_arity,
            arity,
            is_tail,
        ) {
            return Some(Handled(res));
        }
        // Must run before `release_handler.beam`'s `do_install_release` ever
        // gets a chance to reach `heart:set_cmd/1` -- see the doc comment.
        if let Some(res) =
            self.try_intercept_release_handler_install(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_heart(module_name, func_name, arity, is_tail) {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_standard_error(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_runtime_bif(module_name, func_name, dest_arity, arity, site)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_port(module_name, func_name, dest_arity, arity, is_tail, site)
        {
            return Some(Handled(res));
        }
        if native_entry_intercept_kind(module_name, func_name, arity)
            == Some(NativeEntryInterceptKind::Send)
            && let Some(res) =
                self.try_intercept_send(module_name, func_name, dest_arity, arity, is_tail, site)
        {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_monitor_port(module_name, func_name, arity, is_tail) {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_port_signal(module_name, func_name, arity, is_tail) {
            return Some(Handled(res));
        }
        if let Some(res) = self.try_intercept_demonitor_port(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_inet_controlling_process(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(res));
        }
        if let Some(res) =
            self.try_intercept_persistent_term(module_name, func_name, dest_arity, arity, is_tail)
        {
            return Some(Handled(res));
        }
        // unicode:characters_to_{binary,list}/2 with a UTF-16 / UTF-32 encoding:
        // redirect to the pure-Erlang `*_int/2` (the C BIF's `BIF_TRAP2` target).
        // Must fire BEFORE the static BIF table so the native `/2` BIF (which
        // handles only utf8/latin1) does not shadow the conversion.
        if let Some(res) =
            self.try_intercept_unicode_encoding_trap(module_name, func_name, arity, is_tail)
        {
            return Some(Handled(res));
        }

        None
    }

    fn dispatch_resolved_mfa(
        &mut self,
        module: &Atom,
        function: &Atom,
        arity: u32,
        site: DispatchSite,
        static_bif_hint: Option<BifRef>,
        process_bif_hint: Option<u32>,
    ) -> MfaDispatchOutcome {
        self.dispatch_resolved_mfa_after_preflight(
            module,
            function,
            arity,
            site,
            MfaDispatchHints {
                static_bif: static_bif_hint,
                process_bif: process_bif_hint,
            },
            None,
            None,
        )
    }

    fn record_saved_call_entry(&mut self, module: &Atom, function: &Atom, arity: u32) {
        if self.process.save_calls_depth.is_some()
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
        {
            ctx.resident_ops.record_saved_call(
                &self.process.pid,
                dreamvm_process::SavedCallEvent::Mfa(module.clone(), function.clone(), arity),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_resolved_mfa_after_preflight(
        &mut self,
        module: &Atom,
        function: &Atom,
        arity: u32,
        site: DispatchSite,
        hints: MfaDispatchHints,
        original_lender: Option<&ExecutionModuleDispatchBorrow>,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
    ) -> MfaDispatchOutcome {
        let module_name = module.as_str();
        let func_name = function.as_str();
        // Callback holders can retain scalar canonical frame depths outside
        // Process. Publish before the original funnel creates those receipts.
        // Warm ordinary user calls remain qualified by the existing cache.
        if self.process.has_retained_native_callers()
            && (Self::module_may_intercept(module_name)
                || !self
                    .cur_module
                    .owner()
                    .activated_module()
                    .is_plain_user_site(self.process.ip)
                || self
                    .cur_module
                    .owner()
                    .activated_module()
                    .cached_remote_target(self.process.ip, self.process.code_load_epoch().load())
                    .is_none())
        {
            return MfaDispatchOutcome::Handled(Err(
                self.request_retained_external_materialization(true)
            ));
        }
        let is_apply_instruction = site.is_direct()
            && matches!(
                native_entry_intercept_kind(module_name, func_name, arity),
                Some(NativeEntryInterceptKind::Apply2 | NativeEntryInterceptKind::Apply3)
            );
        if self.call_prebody_stop_due()
            && self.process.gates.paid_call_source().is_some()
            && !is_apply_instruction
            && Self::module_may_intercept(module_name)
            // File claimants retain their original prebody holders, or stop
            // after actual embedded ownership. A module match cannot prevent
            // an unclaimed export from reaching its real BEAM admission.
            && module_name != "file"
        {
            return MfaDispatchOutcome::Handled(Err(InterpError::Yielded {
                resume_ip: self.process.ip,
            }));
        }
        if self.process.gates.saved_call_refresh_pending()
            && self
                .bif_table
                .resolve_bif(module, function, arity)
                .and_then(|bif| self.bif_table.saved_call_dispatch(bif))
                == Some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary)
        {
            self.process.release_saved_call_refresh();
            return MfaDispatchOutcome::Handled(Err(InterpError::Yielded {
                resume_ip: self.process.ip,
            }));
        }
        let is_yield_instruction = self.process.save_calls_depth.is_some()
            && site.is_direct()
            && self
                .bif_table
                .resolve_bif(module, function, arity)
                .and_then(|bif| self.bif_table.saved_call_dispatch(bif))
                == Some(dreamvm_bif_erlang::SavedCallDispatch::YieldInstruction);
        let record_saved_entry = self.process.save_calls_depth.is_some()
            && !is_apply_instruction
            && !is_yield_instruction;
        let MfaDispatchHints {
            static_bif: static_bif_hint,
            process_bif: process_bif_hint,
        } = hints;
        // P6: this is THE MFA-resolution funnel (CallExt / CallExtOnly / apply /
        // call_fun). Hold a `CaughtDispatch` guard across the whole body so every
        // `#[bif]` dispatch it reaches -- the static / process / ETS / HO tables
        // below AND the intercept helpers (file / code / os_mon / password / ...)
        // that dispatch a BIF internally, plus any inline higher-order closure a
        // legacy HO BIF runs inside its own `catch_unwind` -- is covered by one
        // guard. A panic in any of those is about to be caught + isolated, so the
        // daemon panic hook must stay quiet (`docs/stewardship/resilience.md` P6).
        // The funnel resolves + dispatches calls (it never runs uncaught user
        // bytecode inline: HO BIFs return an `ApplyFunCall` continuation the outer
        // loop runs OUTSIDE this guard), so scoping the guard to the whole body
        // does not mask a genuine interp-core crash. The GcBif / Bif opcode
        // handlers have their own selected dispatch paths.
        let _caught = dreamvm_resources::CaughtDispatch::new();
        let is_tail = site.is_tail();
        let dest_arity = arity;
        let arg_count = arity as usize;
        let trace_label = site.trace_label();
        use MfaDispatchOutcome::{FallThrough, Handled};

        // A native implementation is not permission to skip the module's load
        // transaction. OTP NIF modules become callable only after their BEAM
        // wrapper has loaded and its on_load hook has committed the NIF. DREAM
        // registers those native functions in the BIF table ahead of time, so
        // without this gate the first call could jump straight to Rust and
        // silently skip on_load (including any application side effects).
        //
        // Genuine emulator BIFs are different: their exports exist without a
        // wrapper load. Preloaded modules have the same property. Native-only
        // DREAM modules with no BEAM file also retain their existing behavior;
        // there is no load transaction to run.
        if let Some((target_module, target_function, autoload_possible)) = self
            .native_target_needs_autoload(
                module_name,
                func_name,
                arity,
                static_bif_hint,
                process_bif_hint,
            )
        {
            // Autoload transfers the unresolved attempt to its existing code
            // owner instead of entering the named trace preflight below.
            if record_saved_entry {
                self.record_saved_call_entry(module, function, arity);
            }
            return Handled(self.signal_autoload(
                trace_label,
                target_module,
                target_function,
                arity,
                autoload_possible,
                is_tail,
            ));
        }

        // Selected call tracing has one same-IP preflight for every MFA route
        // below: intercepts, native tables, higher-order tables, ETS, and the
        // user-module fallback. Export lookup and native BIF/intercept admission
        // reject unresolved targets before a trace holder or event can be published.
        // Re-entry after a scheduler-owned recipe settlement consumes the retained
        // holder here and reaches the selected body exactly once.

        // OTP ops.tab lowers direct erlang:apply/2,3 calls to apply
        // instructions. They trace the actual target, not an outer apply
        // entry competing with that target's same-IP trace continuation.
        // Dynamic invocation of an apply export keeps its ordinary entry.
        if !is_apply_instruction
            && let Err(error) = self.selected_named_call_trace_preflight(
                module,
                function,
                dest_arity,
                is_tail,
                record_saved_entry,
            )
        {
            return Handled(Err(error));
        }

        // Canonical classic handles are actual Port values. Their loaded OTP
        // close wrappers own the zero-time receives, UDP pre-close skip and
        // post-close EXIT drain. Resource handles keep their native provider.
        // Preserve this funnel's autoload and same-IP trace gates above.
        if arity == 1
            && func_name == "close"
            && matches!(
                module_name,
                "gen_tcp" | "gen_udp" | "inet_tcp" | "inet_udp" | "inet"
            )
            && self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .is_some_and(|terms| {
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_port().map(|port| port.is_some()).map_err(|_| ())
                    })
                    .unwrap_or(false)
                })
        {
            return FallThrough;
        }

        // Canonical inet monitors are ordinary Port monitors. The loaded
        // wrapper also records their type in inet_db for cancellation; native
        // Resource callers keep the exact existing resource monitor provider.
        if module_name == "inet" && arity == 1 {
            if func_name == "monitor"
                && self
                    .proc_ctx
                    .as_ref()
                    .and_then(|ctx| ctx.term_context)
                    .is_some_and(|terms| {
                        with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                            value.as_port().map(|port| port.is_some()).map_err(|_| ())
                        })
                        .unwrap_or(false)
                    })
            {
                return FallThrough;
            }
            if func_name == "cancel_monitor" {
                let canonical_reference = self
                    .proc_ctx
                    .as_ref()
                    .and_then(|ctx| ctx.term_context)
                    .is_some_and(|terms| {
                        with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                            if value.class().map_err(|_| ())?
                                != dreamvm_term::LexicalTermClass::Reference
                            {
                                return Ok(false);
                            }
                            let reference =
                                value.with_ordinary_ref(Clone::clone).map_err(|_| ())?;
                            let resource_monitor = reference.is_some_and(|reference| {
                                dreamvm_bif_inet::snapshot_current_monitor_registry().is_some_and(
                                    |registry| registry.contains_resource_monitor(&reference),
                                )
                            });
                            Ok(!resource_monitor)
                        })
                        .unwrap_or(false)
                    });
                if canonical_reference {
                    return FallThrough;
                }
            }
        }

        if self.uses_socket_backend_wrapper(module_name, func_name, arity as usize) {
            return FallThrough;
        }

        // The loaded classic UDP wrapper owns the exact ancillary encoder and
        // caller-tagged port_command protocol. Native Resource sends retain
        // their selected provider; canonical Ports use the sole table owner.
        if module_name == "gen_udp"
            && func_name == "send"
            && matches!(arity, 2..=5)
            && self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .is_some_and(|terms| {
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_port().map(|port| port.is_some()).map_err(|_| ())
                    })
                    .unwrap_or(false)
                })
        {
            return FallThrough;
        }

        // Canonical Port send, accept, receive and owner handover retain the
        // loaded wrappers and original raw request/token bank:
        // inet_db selects the backend, prim_inet emits the original driver
        // command, and inet owns receive flushing plus port_connect/unlink.
        // Native Resource sockets keep their selected provider unchanged.
        if self.is_canonical_inet_wrapper_call(module_name, func_name, arity) {
            return FallThrough;
        }

        // Canonical option and statistic calls use the pinned driver codec
        // and original Port Home FIFO. Resource providers retain their native
        // selected path. This follows the same readiness and trace gates.
        if matches!(
            (module_name, func_name, arity),
            ("inet", "setopts" | "getopts", 2)
                | ("prim_inet", "getopts", 2)
                | ("inet", "getstat", 1 | 2)
                | ("inet", "gethostname", 1)
        ) && self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.term_context)
            .is_some_and(|terms| {
                with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_port().map(|port| port.is_some()).map_err(|_| ())
                })
                .unwrap_or(false)
            })
        {
            return FallThrough;
        }

        // Canonical shutdown uses the loaded backend wrapper and its raw
        // original Home control callback. Native Resource sockets retain their
        // selected provider after this same readiness and trace boundary.
        if arity == 2
            && func_name == "shutdown"
            && matches!(module_name, "gen_tcp" | "inet_tcp")
            && self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .is_some_and(|terms| {
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.as_port().map(|port| port.is_some()).map_err(|_| ())
                    })
                    .unwrap_or(false)
                })
        {
            return FallThrough;
        }

        // Some call_ext targets are statically-known plain BIFs with no
        // interpreter intercept ahead of them. `erlang:++/2` is the hot one:
        // OTP emits ordinary list append as `call_ext erlang:++/2`, and the
        // generic intercept chain otherwise allocates args in
        // `try_intercept_runtime_bif` before discovering it has nothing to do.
        // Keep this deliberately narrow; pdict, runtime-state, code/file, and
        // Unicode trap shims must still run before their static registrations.
        if let Some(bif_ref) = static_bif_hint
            && Self::static_bif_preempts_intercepts_now(module_name, func_name, dest_arity)
        {
            return Handled(self.dispatch_static_bif_call(
                bif_ref,
                module_name,
                func_name,
                dest_arity,
                arity,
                arg_count,
                trace_label,
                site,
                is_tail,
                original_lender,
                prepared_scope,
            ));
        }

        // --- Debugger breakpoint reroute (int/debugger interpret path) ---
        // When a module is marked interpreted via
        // `erts_debug:breakpoint({Mod,'_','_'}, true)`, every call into it is
        // rerouted to `error_handler:breakpoint(Mod, Func, Args)` -> the
        // pure-Erlang meta-interpreter (`dbg_ieval`), exactly as the C BEAM
        // does. The check is gated on a single relaxed atomic load
        // (`any_breakpoint_active`), so it is near-free when no debug session
        // is active (the overwhelmingly common case). See OTP
        // `lib/kernel/src/erts_debug.erl:50` + `error_handler.erl:133`.
        if dreamvm_bif_erlang::breakpoint::any_breakpoint_active()
            && let Some(res) = self.try_reroute_breakpoint(module, func_name, arity, site)
        {
            return res;
        }
        // `erts_debug:breakpoint/2` itself -- populate the reroute registry.
        // Needs the module table to enumerate matching functions, so it is an
        // intercept (not a plain `#[bif]`). Returns the count of matched
        // functions (`int:i/1` asserts `> 0` at int.erl:891).
        if let Some(res) =
            self.try_intercept_erts_debug_breakpoint(module_name, func_name, arity, is_tail)
        {
            return Handled(res);
        }

        // --- erl_debugger breakpoint/4 hit: native notify + suspend ---
        // OTP's `erts_internal:breakpoint/4` is pure Erlang that notifies the
        // debugger then blocks in `receive ResumeRef`. DREAM cannot run that
        // body (erts_internal.beam is not executable + no native closures), so
        // when a debugger is attached the hit is driven here: deliver the
        // `{debugger_event, Session, {breakpoint, Pid, MFA, Line, Resume}}`
        // event and PARK the caller until the debugger fires `Resume()`. Gated
        // on a single relaxed atomic load so the no-debugger case is free. Only
        // the non-tail call forms park; a tail-position call falls through to
        // the ok-returning `#[bif]` (OTP inserts breakpoints at line starts,
        // never in tail position). See `dreamvm_bif_erlang::debugger`.

        // --- erl_debugger:breakpoint/3 error taxonomy ---
        // Supply OTP's `{error, {badkey, Module}}` / `{error, {badkey, Line}}` /
        // `{error, {unsupported, Line}}` verdicts before the installing `#[bif]`
        // runs (the BIF cannot see the code table). Falls through for an armable
        // line / malformed args.
        if let Some(res) =
            self.try_intercept_erl_debugger_breakpoint(module_name, func_name, arity, is_tail)
        {
            return Handled(res);
        }
        // --- erl_debugger:breakpoints/1,3 enumeration ---
        // Read-only walk of the loaded module's line-breakpoint sites; needs the
        // code table, so it is an intercept rather than a `#[bif]`.
        if let Some(res) =
            self.try_intercept_erl_debugger_breakpoints(module_name, func_name, arity, is_tail)
        {
            return Handled(res);
        }

        // The whole ordered chain below keys on a module name, so a call into
        // a module no arm can claim skips all of it rather than paying every
        // arm's compare. That is the common case: every ordinary library and
        // user module reaches its BIF or its bytecode through this funnel.
        let intercepts_admitted = Self::module_may_intercept(module_name);
        if intercepts_admitted {
            // Selected call trace preflight already ran before this intercept
            // chain and captured the entry snapshot and return trace mark.
            let outcome = self.run_intercept_chain(module_name, func_name, dest_arity, arity, site);
            if let Some(outcome) = outcome {
                return outcome;
            }
        }

        // --- Static BIF table ---
        // maps:iterator/2 with a fun Order is the higher-order form: skip the
        // regular BIF (atom Order only). The default runtime serves it through
        // the legacy maps HO table. Selected production falls through to the
        // loaded OTP maps.beam body, whose ordinary CallFun opcodes own callback
        // suspension without importing a Term into a second runtime authority.
        //
        // `static_bif_hint` (from `ExtFunc::bif_ref`, populated at lower time)
        // is the cached resolution: `Some` => dispatch directly by index. A
        // direct process-BIF call site has `process_bif_hint`, so skip the
        // static-table miss probe and fall through to the process-BIF table below.
        // Dynamic sites (apply) have no hints and keep the real lookup.
        // A direct site that missed both tables on an earlier call misses them
        // again: the tables do not change while a VM runs.
        let plain_user_site = site.is_direct()
            && self
                .cur_module
                .owner()
                .activated_module()
                .is_plain_user_site(self.process.ip);
        let static_bif_ref = static_bif_hint.or_else(|| {
            if process_bif_hint.is_some() || plain_user_site {
                None
            } else {
                self.bif_table.lookup(module_name, func_name, dest_arity)
            }
        });
        if let Some(bif_ref) = static_bif_ref
            && !self.is_maps_iterator_fun_order(module_name, func_name, arity)
            && !self.unicode_bif_defers_to_bytecode(module_name, func_name, arity)
        {
            return Handled(self.dispatch_static_bif_call(
                bif_ref,
                module_name,
                func_name,
                dest_arity,
                arity,
                arg_count,
                trace_label,
                site,
                is_tail,
                original_lender,
                prepared_scope,
            ));
        }

        // --- Process-BIF / HO tables / ETS (require proc_ctx) ---
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let process_bif_idx = process_bif_hint.map(|idx| idx as usize).or_else(|| {
                if plain_user_site {
                    None
                } else {
                    ctx.process_bif_table.lookup(module_name, func_name, arity)
                }
            });
            if let Some(idx) = process_bif_idx {
                if ctx.process_bif_table.rustler_call(idx).is_some()
                    && current_loaded_resource_call_route(
                        ctx.process_bif_table,
                        idx,
                        module_name,
                        ctx,
                    )
                    .is_none()
                {
                    // An external call uses current code even when retained
                    // old code in the same module initiated it. An unactivated
                    // current generation keeps its original BEAM fallback.
                    return FallThrough;
                }
                {
                    let selected = ctx
                        .process_bif_table
                        .selected_index(idx)
                        .expect("selected process table contains only lexical registrations");
                    trace_dispatch(
                        trace_label,
                        module_name,
                        func_name,
                        arity,
                        DispatchOutcome::ProcessBif,
                    );
                    let selected_site = if is_tail {
                        ResidentStatelessBifSite::CallExtOnly
                    } else {
                        ResidentStatelessBifSite::CallExt
                    };
                    let fallback = self.call_prebody_stop_due().then(|| ProcessBifMfaFallback {
                        module: AtomIndex::pack(module.clone(), 0, 0),
                        function: AtomIndex::pack(function.clone(), 0, 0),
                        arity,
                        site,
                    });
                    let result = self.dispatch_direct_process_bif_x_prefix(
                        selected,
                        selected_site,
                        Register::X(0),
                        Label::NO_FAIL,
                        is_tail,
                        self.cur_module.owner().dispatch_borrow(),
                        arg_count,
                        fallback,
                    );
                    if matches!(result, Err(InterpError::ProcessBifNotHandled)) {
                        return FallThrough;
                    }
                    return Handled(result);
                }
            }
            if module_name == "ets" {
                if let Some(result) =
                    self.try_intercept_selected_ets_point("ets", func_name, arity, is_tail)
                {
                    return Handled(result);
                }

                return FallThrough;
            }
            if site.is_direct()
                && !plain_user_site
                && static_bif_ref.is_none()
                && process_bif_hint.is_none()
                && process_bif_idx.is_none()
            {
                self.cur_module
                    .owner()
                    .activated_module()
                    .mark_plain_user_site(self.process.ip);
            }
        }

        // --- Static BIF table also consulted in the no-ctx unit path ---
        // When there is no proc_ctx (the recursive apply_fun dispatch loop or
        // standalone unit tests) the static BIF table was already consulted
        // above; the process-BIF / HO / ETS arms need a ctx. Everything that
        // remains is user-module / autoload, which differs per site.
        FallThrough
    }

    /// Return the interned target when a native-backed MFA must first load its
    /// BEAM wrapper. See [`Self::dispatch_resolved_mfa`].
    fn native_target_needs_autoload(
        &self,
        module_name: &str,
        function_name: &str,
        arity: u32,
        static_bif_hint: Option<BifRef>,
        process_bif_hint: Option<u32>,
    ) -> Option<(AtomIndex, AtomIndex, bool)> {
        // Direct call sites carry their exact static- or process-BIF table
        // resolution in the lowered ExtFunc. Dynamic apply sites have no hint
        // and repeat the same static-before-process lookup order used by the
        // eventual dispatch below. Process-BIF slots cannot use BifTable's
        // indexed wrapper bit, so validate their exact native owner against the
        // immutable NIF-interception registry instead.
        let process_table = self.proc_ctx.as_ref().map(|ctx| ctx.process_bif_table);
        let requires_wrapper = if let Some(idx) = process_bif_hint {
            process_table.is_some_and(|table| {
                process_bif_target_requires_wrapper(table, idx as usize, module_name)
            })
        } else if let Some(bif) =
            static_bif_hint.or_else(|| self.bif_table.lookup(module_name, function_name, arity))
        {
            self.bif_table.requires_wrapper(bif)
        } else {
            process_table
                .and_then(|table| {
                    table
                        .lookup(module_name, function_name, arity)
                        .map(|idx| (table, idx))
                })
                .is_some_and(|(table, idx)| {
                    process_bif_target_requires_wrapper(table, idx, module_name)
                })
        };
        // Direct inet_tcp aliases have no static native slot. Canonical Port
        // wrappers likewise require their genuine loaded body; an absent
        // module cannot fall back to a native Resource implementation.
        let requires_wrapper = requires_wrapper
            || Self::is_direct_classic_birth_target(module_name, function_name, arity)
            || self.is_canonical_inet_wrapper_call(module_name, function_name, arity);
        if !requires_wrapper {
            return None;
        }

        let ctx = self.proc_ctx.as_ref()?;
        let modules = ctx.module_table.as_ref()?;
        let module = ctx
            .atom_table
            .intern(module_name)
            .expect("an MFA module atom is already interned");

        // The staged on_load process may call back into its own module even
        // though that module is intentionally absent from the public table.
        if self.cur_module.atom(self.cur_module.name) == &module {
            return None;
        }

        // Loaded bytecode is callable even before its native library loads.
        // Callback admission checks binding separately; a present wrapper must
        // retain its own fallback instead of being autoloaded repeatedly.
        let module_present = if let Some(server) = ctx.code_server.as_ref() {
            let server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            server.is_preloaded(module.atom()) || server.current_module(module.atom()).is_some()
        } else {
            modules.contains_key(&module)
        };
        if module_present {
            return None;
        }

        let function = ctx
            .atom_table
            .intern(function_name)
            .expect("an MFA function atom is already interned");
        Some((module, function, ctx.code_server.is_some()))
    }

    fn static_bif_preempts_intercepts(module_name: &str, func_name: &str, arity: u32) -> bool {
        matches!((module_name, func_name, arity), ("erlang", "++", 2))
    }

    fn static_bif_preempts_intercepts_now(module_name: &str, func_name: &str, arity: u32) -> bool {
        Self::static_bif_preempts_intercepts(module_name, func_name, arity)
            && !dreamvm_bif_erlang::breakpoint::any_breakpoint_active()
            && !dreamvm_bif_erlang::debugger::attached()
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_direct_process_bif_x_prefix(
        &mut self,
        bif: dreamvm_process::ProcessBifIndex,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        argument_count: usize,
        fallback: Option<ProcessBifMfaFallback>,
    ) -> Result<DispatchStep, InterpError> {
        // OTP demonitor traps to this preloaded receive body. Resolve it before
        // reserving the call holder, so an autoload retry cannot repeat an effect.
        let demonitor = self.proc_ctx.as_ref().is_some_and(|ctx| {
            ctx.process_bif_table
                .entry_view(bif.slot())
                .is_some_and(|entry| {
                    entry.module == "erlang"
                        && entry.function == "demonitor"
                        && entry.arity == 2
                        && entry.visibility == dreamvm_bif_traits::BifVisibility::Public
                })
        });
        let needs_flush = demonitor
            && (|| {
                use dreamvm_bif_traits::{RegionSetListVisit, TermRefListItem};
                let ctx = self.proc_ctx.as_deref_mut()?;
                let context = ctx.term_context?;
                let arguments = self.process.x_regs.get(..2)?;
                let backend = DirectProcessBifTermBackend { arguments, context };
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
                // Match the selected BIF's reference qualification before
                // requiring its optional flush trap module.
                let process =
                    dreamvm_process::ProcessBifContext::from_resident_ops(&mut ctx.resident_ops);
                let valid_reference = args
                    .with_term_ref(0, |value| match value.class().ok()? {
                        dreamvm_term::LexicalTermClass::Reference => {
                            let reference = value.with_ordinary_ref(Clone::clone).ok()?;
                            Some(reference.as_ref().is_none_or(|reference| {
                                process.accepts_demonitor_reference(reference)
                            }))
                        }
                        dreamvm_term::LexicalTermClass::Resource => Some(true),
                        _ => Some(false),
                    })
                    .ok()?
                    .unwrap_or(false);
                if !valid_reference {
                    return Some(false);
                }
                let mut flush = false;
                let mut invalid = false;
                let visit = args
                    .with_term_ref(1, |value| {
                        value.visit_list(usize::MAX, |item| match item {
                            TermRefListItem::ImproperTail(_) => {
                                invalid = true;
                                false
                            }
                            TermRefListItem::Element(value) => match value.as_atom() {
                                Ok(Some(atom)) if atom.as_str() == "flush" => {
                                    flush = true;
                                    true
                                }
                                Ok(Some(atom)) if atom.as_str() == "info" => true,
                                _ => {
                                    invalid = true;
                                    false
                                }
                            },
                        })
                    })
                    .ok()?
                    .ok()?;
                Some(flush && !invalid && matches!(visit, RegionSetListVisit::Proper { .. }))
            })()
            .unwrap_or(false);
        if needs_flush {
            let module = dreamvm_term::atom_registry::intern("erts_internal");
            let function = dreamvm_term::atom_registry::intern("flush_monitor_messages");
            let target = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.module_table.as_ref())
                .or(self.process.module_table.as_ref())
                .and_then(|modules| modules.get(&module));
            let ready = target.is_some_and(|target| {
                target
                    .module()
                    .resolve_exported_function(function.atom(), 3)
                    .is_some()
            });
            if !ready {
                let can_autoload = target.is_none()
                    && self
                        .proc_ctx
                        .as_ref()
                        .is_some_and(|ctx| ctx.code_server.is_some());
                if can_autoload && !self.process.autoload_already_failed(&module) {
                    self.save_dispatch_module();
                    return Err(InterpError::ModuleNotLoaded {
                        module,
                        resume_ip: self.process.ip,
                    });
                }
                return Err(InterpError::ProcessBifPrepublicationFailed {
                    failure: ResidentStatelessBifFailure::Dispatch,
                });
            }
        }
        let remote_flag = self.proc_ctx.as_ref().is_some_and(|ctx| {
            ctx.process_bif_table
                .entry_view(bif.slot())
                .is_some_and(|entry| {
                    entry.module == "erts_internal"
                        && entry.function == "process_flag"
                        && entry.arity == 3
                })
        });
        if remote_flag {
            let operands =
                (0..argument_count).map(|index| Operand::Register(Register::X(index as u16)));
            match self.process.prepare_resident_stateless_operand_iter(
                ResidentBifTarget::InlineProcessBif(bif),
                site,
                destination,
                fail,
                tail,
                owner,
                operands,
                None,
            ) {
                Err(InterpError::StatelessBifDispatchRequested { request })
                    if request.literal_slots.is_empty() => {}
                result => result?,
            }
            let call =
                self.process
                    .materialized_inline_process_bif_call(bif, site, argument_count)?;
            return self.dispatch_direct_process_bif_retaining_call(
                &mut Some(call),
                true,
                fallback,
            );
        }
        let call = self
            .process
            .prepare_direct_process_bif_call(
                bif,
                site,
                destination,
                fail,
                tail,
                owner,
                argument_count,
            )
            .map_err(|failure| InterpError::ProcessBifPrepublicationFailed { failure })?;
        self.dispatch_direct_process_bif_retaining_call(&mut Some(call), true, fallback)
    }

    fn original_call_has_pending_controls(&self) -> bool {
        self.preemptible
            && P::ALLOW_PREEMPTION
            && (self.process.gates.paid_call_source().is_some()
                || self
                    .process
                    .pending_native_external_call_matches(self.cur_module.owner(), self.process.ip))
            && self
                .proc_ctx
                .as_ref()
                .is_some_and(|context| context.resident_ops.exact_current_has_pending_signal())
    }

    fn call_prebody_stop_due(&self) -> bool {
        (self.preemptible
            && P::ALLOW_PREEMPTION
            && P::YieldStrategy::should_yield(self.process.fcalls))
            || self.original_call_has_pending_controls()
    }

    fn resume_process_bif_prebody(&mut self) -> Result<DispatchStep, InterpError> {
        let holder = self
            .process
            .parked_direct_process_bif_trap
            .take()
            .expect("original prebody process call");
        self.process.validate_direct_process_bif_invocation(
            &holder.call,
            &self.cur_module.owner().dispatch_borrow(),
        )?;
        let ParkedResidentProcessBifTrap {
            call,
            stage,
            fallback,
        } = holder;
        let mut retained = Some(call);
        let step = if stage == ParkedResidentProcessBifTrapStage::BeforeBody {
            self.dispatch_direct_process_bif_retaining_call(&mut retained, false, None)
        } else {
            assert_eq!(stage, ParkedResidentProcessBifTrapStage::Declined);
            Err(InterpError::ProcessBifNotHandled)
        };
        if !matches!(step, Err(InterpError::ProcessBifNotHandled)) {
            return step;
        }
        let Some(fallback) = fallback else {
            if retained
                .as_ref()
                .is_some_and(|call| call.site == ResidentStatelessBifSite::NifStartBifIntercept)
            {
                let call = retained.expect("decline retains its original process call");
                for slot in self.process.x_regs.iter_mut().skip(call.argument_count) {
                    *slot = self.process.nil_word;
                }
                if matches!(
                    self.cur_module.instructions.get(self.process.ip),
                    Some(Instruction::NifStartBifIntercept { .. })
                ) {
                    self.process.ip += 1;
                }
                self.retire_paid_call_source_after_transition();
                return Ok(DispatchStep::Continue);
            }
            return step;
        };
        let call = retained.expect("decline retains its original process call");
        let result = self.resume_process_bif_mfa_fallback(&fallback);
        self.retire_paid_call_source_after_transition();
        let still_at_source = self.process.ip == call.resume_ip
            && self.process.dispatch_module.as_ref().map_or_else(
                || call.owner.same_owner(self.cur_module.owner()),
                |owner| call.owner.same_owner(owner),
            );
        if still_at_source {
            // Autoload or another source-preserving service may park this
            // original decline tail. Never invoke the provider a second time.
            assert!(self.process.parked_direct_process_bif_trap.is_none());
            self.process.parked_direct_process_bif_trap = Some(ParkedResidentProcessBifTrap {
                call,
                stage: ParkedResidentProcessBifTrapStage::Declined,
                fallback: Some(fallback),
            });
        }
        result
    }

    fn resume_process_bif_mfa_fallback(
        &mut self,
        fallback: &ProcessBifMfaFallback,
    ) -> Result<DispatchStep, InterpError> {
        if fallback.site.is_direct() {
            let owner = self.cur_module.owner().dispatch_borrow();
            let instruction = owner
                .instructions
                .get(self.process.ip)
                .expect("validated direct process call source");
            let dest = match instruction {
                Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest,
                _ => unreachable!("direct optional provider retains its external source"),
            };
            assert_eq!(owner.atom(dest.module), &fallback.module);
            assert_eq!(owner.atom(dest.function), &fallback.function);
            assert_eq!(dest.arity, fallback.arity);
            if fallback.site.is_tail() {
                self.op_call_ext_only_user_module_fallback(
                    dest,
                    &fallback.module,
                    &fallback.function,
                )
            } else {
                self.op_call_ext_user_module_fallback(dest, &fallback.module, &fallback.function)
            }
        } else {
            self.dispatch_selected_apply_mfa_fallback(
                fallback.module.clone(),
                fallback.function.clone(),
                fallback.arity,
                fallback.site,
                fallback.site.trace_label(),
            )
        }
    }

    fn dispatch_direct_process_bif(
        &mut self,
        call: ResidentProcessBifCall,
    ) -> Result<DispatchStep, InterpError> {
        self.dispatch_direct_process_bif_retaining_call(&mut Some(call), false, None)
    }

    /// Invoke the original selected call without consuming a declined owner.
    /// Completed invocations move that same call into ordinary settlement;
    /// NotHandled leaves it available to its original MFA fallback consumer.
    fn dispatch_direct_process_bif_retaining_call(
        &mut self,
        retained: &mut Option<ResidentProcessBifCall>,
        allow_prebody_stop: bool,
        fallback: Option<ProcessBifMfaFallback>,
    ) -> Result<DispatchStep, InterpError> {
        let call = retained.as_ref().expect("original prepared process call");
        let current_owner = self.cur_module.owner().dispatch_borrow();
        if let Some(selected) = self
            .process
            .replay_resident_rustler_call(call, &current_owner)?
        {
            return Err(self.process.publish_process_bif_completion(
                ResidentProcessBifCompletion {
                    call: retained
                        .take()
                        .expect("the completed process call retains its owner"),
                    invocation: ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(
                            erly_symbols::Atom::known("ok"),
                        ),
                        retained_pins: Vec::new(),
                    },
                    effect: Some(dreamvm_process::SelectedProcessBifEffect::RustlerCall(
                        selected,
                    )),
                },
            ));
        }
        if let Some((invocation, effect)) = self
            .process
            .take_remote_flag_completion(call, &current_owner)?
        {
            return Err(self.process.publish_process_bif_completion(
                ResidentProcessBifCompletion {
                    call: retained
                        .take()
                        .expect("the completed process call retains its owner"),
                    invocation,
                    effect: Some(effect),
                },
            ));
        }
        // Ready terminals above already own their invocation. Only the
        // original not-yet-invoked call can become a prebody continuation.
        if allow_prebody_stop && self.call_prebody_stop_due() {
            self.process
                .validate_direct_process_bif_invocation(call, &current_owner)?;
            assert!(self.process.parked_direct_process_bif_trap.is_none());
            *self.process.gates.paid_call_source_mut() = None;
            self.process.parked_direct_process_bif_trap = Some(ParkedResidentProcessBifTrap {
                call: retained.take().expect("validated original prebody call"),
                stage: ParkedResidentProcessBifTrapStage::BeforeBody,
                fallback,
            });
            self.drain_admitted_stop_signals()?;
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        let caller = self.process.pid.clone();
        let invocation = (|| {
            let ctx = self
                .proc_ctx
                .as_deref_mut()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let term_context = ctx
                .term_context
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let table = ctx.process_bif_table;
            let loader_file_source = if ["get_file", "list_dir"].into_iter().any(|function| {
                table
                    .lookup("erl_prim_loader", function, 1)
                    .and_then(|index| table.selected_index(index))
                    == Some(call.bif())
            }) || table
                .lookup("prim_file", "open", 2)
                .and_then(|index| table.selected_index(index))
                == Some(call.bif())
            {
                let source = ctx.code_path.as_ref().map(|handle| {
                    handle
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                });
                Some(match source {
                    Some(source) => {
                        let paths = Arc::from(source.get_path().to_vec());
                        let source = Arc::new(source);
                        let reader = Arc::clone(&source);
                        dreamvm_process::SelectedLoaderFileSource::new(
                            paths,
                            move |path| reader.read_loader_virtual_file(path),
                            move |path| source.loader_virtual_list_dir(path),
                        )
                    }
                    None => dreamvm_process::SelectedLoaderFileSource::host_only(),
                })
            } else {
                None
            };
            let code_server = ctx.code_server.as_deref();
            let module_table = ctx.module_table.as_deref();
            let atom_table = ctx.atom_table;
            let lookup_loaded_module =
                |name: &erly_symbols::Atom| -> Option<Arc<ActivatedExecutionModule>> {
                    if let Some(table) = module_table
                        && let Ok(index) = atom_table.intern(name.as_str())
                        && let Some(module) = table.get(&index)
                    {
                        return Some(Arc::clone(module));
                    }
                    code_server.and_then(|server| {
                        server
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .acquire_current_for_dispatch(name)
                    })
                };
            let local_fun_name_lookup = |metadata: &RegionSetFunMetadata| {
                selected_local_fun_info_name(metadata, code_server)
            };
            let coverage_module_mode = |module: &erly_symbols::Atom| {
                let loaded = lookup_loaded_module(module)
                    .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?;
                Ok(loaded.coverage_mode())
            };
            let coverage_module_get =
                |module: &erly_symbols::Atom, level: dreamvm_term::CoverageLevel| {
                    let loaded = lookup_loaded_module(module)
                        .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?;
                    loaded.get_coverage(level)
                };
            let coverage_module_reset = |module: &erly_symbols::Atom| {
                let loaded = lookup_loaded_module(module)
                    .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?;
                loaded.reset_coverage()
            };
            let code_visibility = |query| {
                dispatch::runtime_code_loading::selected_code_visibility(code_server, query)
            };
            let ets_registry = ctx.resident_ets_registry.as_deref();
            let ets_vm = ctx.resident_ops.identity_domain().clone();
            let ets_system_info = |query| {
                use dreamvm_process::process_bif::SelectedEtsSystemInfoQuery as Query;
                let registry =
                    ets_registry.ok_or(dreamvm_bif_traits::ExceptionSpec::SystemLimit)?;
                if !registry.identity_domain().same_vm(&ets_vm) {
                    return Err(dreamvm_bif_traits::ExceptionSpec::RustPanic);
                }
                Ok(match query {
                    Query::Count => registry.table_count() as u64,
                    Query::Limit => u64::from(registry.max_tables()),
                })
            };
            let vm_registries = ctx.vm_registries;
            let text_ref_scheduler_count = vm_registries.and_then(|vm| {
                u16::try_from(
                    vm.total_schedulers
                        .load(std::sync::atomic::Ordering::Relaxed),
                )
                .ok()
            });
            let trace_info_port_liveness = |port: &dreamvm_term::Port| {
                vm_registries.and_then(|vm| vm.system_profile_port_is_alive(port))
            };
            let mut process =
                dreamvm_process::ProcessBifContext::from_resident_ops(&mut ctx.resident_ops)
                    .with_local_fun_name_lookup(&local_fun_name_lookup)
                    .with_coverage_module_mode(&coverage_module_mode)
                    .with_coverage_module_get(&coverage_module_get)
                    .with_coverage_module_reset(&coverage_module_reset)
                    .with_code_visibility(&code_visibility)
                    .with_ets_system_info(&ets_system_info)
                    .with_text_ref_scheduler_count(text_ref_scheduler_count)
                    .with_trace_info_state(vm_registries.map(|vm| &vm.trace))
                    .with_trace_info_port_liveness(&trace_info_port_liveness);
            if let Some(source) = loader_file_source {
                process = process.with_loader_file_source(source);
            }
            self.process.invoke_direct_process_bif(
                call,
                &self.cur_module.owner().dispatch_borrow(),
                term_context,
                table,
                &caller,
                &mut process,
            )
        })();
        match invocation {
            Ok((ResidentStatelessBifInvocation::NotHandled, effect)) => {
                debug_assert!(effect.is_none());
                Err(InterpError::ProcessBifNotHandled)
            }
            Ok((invocation, effect)) => {
                if let Some(dreamvm_process::SelectedProcessBifEffect::ProcessFlagRequest {
                    target,
                    requester,
                    reference,
                    save_calls,
                }) = effect
                {
                    let request = self.process.retain_remote_flag_inputs(
                        call,
                        invocation,
                        selected_process_flag::RemoteFlagRequest {
                            target,
                            requester,
                            reference,
                            save_calls,
                        },
                    )?;
                    return Err(InterpError::StatelessBifDispatchRequested { request });
                }

                if let Some(dreamvm_process::SelectedProcessBifEffect::RustlerCall(selected)) =
                    &effect
                {
                    if !matches!(&invocation, ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                        retained_pins,
                    } if atom.as_str() == "ok" && retained_pins.is_empty())
                    {
                        return Err(ResidentStatelessBifFailure::Dispatch.into());
                    }
                    let ctx = self
                        .proc_ctx
                        .as_deref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    let entry = ctx
                        .process_bif_table
                        .entry_view(call.bif.slot())
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    if entry.arity != selected.arity
                        || entry.cost_metadata.schedule != selected.schedule
                    {
                        return Err(ResidentStatelessBifFailure::Dispatch.into());
                    }
                    let route = if call.site == ResidentStatelessBifSite::NifStartBifIntercept {
                        exact_loaded_resource_call_route(
                            ctx.process_bif_table,
                            call.bif.slot(),
                            self.cur_module.owner().activated_module(),
                            ctx,
                        )
                    } else {
                        current_loaded_resource_call_route(
                            ctx.process_bif_table,
                            call.bif.slot(),
                            entry.module,
                            ctx,
                        )
                    }
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    self.process.prepare_resident_rustler_call(
                        call,
                        &current_owner,
                        *selected,
                        route.into_capability(),
                    )?;
                }
                let mut invocation = Some(invocation);
                if let Some(effect) = effect.as_ref()
                    && let Some(step) =
                        self.try_fitting_process_bif_relationship(retained, &mut invocation, effect)
                {
                    return Ok(step);
                }
                Err(self
                    .process
                    .publish_process_bif_completion(ResidentProcessBifCompletion {
                        call: retained
                            .take()
                            .expect("the completed process call retains its owner"),
                        invocation: invocation
                            .expect("a fitting miss retains its original invocation"),
                        effect,
                    }))
            }
            Err(failure) => Err(InterpError::ProcessBifPrepublicationFailed { failure }),
        }
    }

    fn try_fitting_process_bif_relationship(
        &mut self,
        retained: &mut Option<ResidentProcessBifCall>,
        invocation: &mut Option<ResidentStatelessBifInvocation>,
        effect: &dreamvm_process::SelectedProcessBifEffect,
    ) -> Option<DispatchStep> {
        if !matches!(
            effect,
            dreamvm_process::SelectedProcessBifEffect::Monitor { .. }
                | dreamvm_process::SelectedProcessBifEffect::Demonitor { flush: false, .. }
        ) {
            return None;
        }
        let call = retained.as_ref()?;
        let is_non_tail_call_ext = call.site() == ResidentStatelessBifSite::CallExt;
        let owner = self.cur_module.owner().dispatch_borrow();
        if self
            .process
            .prepare_fitting_direct_process_bif_return(call, &owner)
            .is_err()
        {
            return None;
        }
        let eligible = match invocation.as_ref()? {
            ResidentStatelessBifInvocation::Synchronous {
                terminal,
                retained_pins,
            } if retained_pins.is_empty() => match terminal {
                ResidentStatelessBifStagedTerminal::ReturnAtom(_) => true,
                ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments, pins, ..
                } => arguments.iter().next().is_none() && pins.is_empty(),
                _ => false,
            },
            _ => false,
        };
        if !eligible {
            return None;
        }
        let ctx = self.proc_ctx.as_deref_mut()?;
        let atoms = ctx.atom_table;
        let process = &mut *self.process;
        let mut install = |scope: &mut dreamvm_gc::ProcessTermScope<'_>,
                           lease: &SchedulerTermLease| {
            let original = invocation
                .take()
                .expect("one original synchronous invocation");
            let ResidentStatelessBifInvocation::Synchronous {
                terminal,
                retained_pins,
            } = original
            else {
                unreachable!("the fitting envelope retains a synchronous invocation");
            };
            let restore = |invocation: &mut Option<_>, terminal, retained_pins| {
                *invocation = Some(ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    retained_pins,
                });
                false
            };
            match terminal {
                ResidentStatelessBifStagedTerminal::ReturnAtom(atom) => {
                    let word = atoms
                        .intern(atom.as_str())
                        .ok()
                        .and_then(|index| scope.atom(&index).ok());
                    let Some(word) = word else {
                        return restore(
                            invocation,
                            ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                            retained_pins,
                        );
                    };
                    let call = retained
                        .take()
                        .expect("the prevalidated call publishes once");
                    process
                        .publish_validated_direct_process_bif_word(&call, word)
                        .expect("the original fitting destination is prevalidated");
                    process
                        .advance_validated_direct_process_bif_call(&call)
                        .expect("the original non-tail continuation is prevalidated");
                    true
                }
                ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments,
                    pins,
                    plan,
                } => {
                    match scope.try_term_tail_build(
                        lease,
                        plan,
                        Vec::new(),
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    ) {
                        Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built)) => {
                            let call = retained
                                .take()
                                .expect("the prevalidated call publishes once");
                            process.finish_validated_direct_process_bif_return_build(call, built)
                                .expect("the original fitting destination and continuation are prevalidated");
                            true
                        }
                        Ok(dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(
                            pending,
                        ))
                        | Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Refused {
                            pending,
                            ..
                        }) => restore(
                            invocation,
                            ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending),
                            retained_pins,
                        ),
                        Err(dreamvm_gc::ProcessRegionTermTailBuildFailure::Unprepared {
                            plan,
                            ..
                        }) => restore(
                            invocation,
                            ResidentStatelessBifStagedTerminal::ReturnBuild {
                                arguments,
                                pins,
                                plan,
                            },
                            retained_pins,
                        ),
                    }
                }
                _ => unreachable!("only rootless fitting terminals enter the installer"),
            }
        };
        let outcome = ctx
            .resident_ops
            .try_fitting_process_bif_relationship(effect, &mut install);
        if outcome != dreamvm_process::FittingOwnerLocalEffectResult::Miss {
            // The original call is complete, as at ProcessBifSettlementReady.
            // Reentry must neither reuse its opcode payment nor invoke it again.
            *self.process.gates.paid_call_source_mut() = None;
        }
        match outcome {
            dreamvm_process::FittingOwnerLocalEffectResult::Miss => None,
            dreamvm_process::FittingOwnerLocalEffectResult::Published => {
                if is_non_tail_call_ext && self.check_post_bif_gc_yield() {
                    Some(DispatchStep::Yield {
                        resume_ip: self.process.ip,
                    })
                } else {
                    Some(DispatchStep::Continue)
                }
            }
            dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop => {
                Some(DispatchStep::Yield {
                    resume_ip: self.process.ip,
                })
            }
        }
    }

    fn try_inline_stateless_bif_request(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        allow_inline: bool,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
    ) -> Result<InlineStatelessBifSettlement, InterpError> {
        if allow_inline
            && let Some(ctx) = self.proc_ctx.as_deref_mut()
            && ctx.lexical_semantics.as_ref().is_none_or(|semantic| {
                semantic.workspace.is_clear() && !semantic.workspace.has_instruction_barrier()
            })
            && let Some(context) = ctx.term_context
        {
            let invocation = self
                .process
                .invoke_resident_stateless_bif_in_context(
                    request,
                    context,
                    self.bif_table,
                    ctx.atom_table,
                    prepared_scope,
                )
                .map_err(InterpError::StatelessBifDispatchFailed)?;
            #[cfg(test)]
            if request.inline_admission.is_some() && invocation.is_some() {
                self.test_inline_stateless_bif_invocations =
                    self.test_inline_stateless_bif_invocations.saturating_add(1);
            }
            if let Some((target, invocation, prepared_fixed_atom)) = invocation {
                if self
                    .process
                    .try_finish_inline_stateless_bif_rootless_return(
                        request,
                        &invocation,
                        prepared_fixed_atom.as_ref(),
                        context,
                    )
                {
                    #[cfg(test)]
                    {
                        self.test_inline_stateless_bif_direct_completions = self
                            .test_inline_stateless_bif_direct_completions
                            .saturating_add(1);
                    }
                    return Ok(InlineStatelessBifSettlement::Direct);
                }
                self.process
                    .publish_resident_stateless_bif_inline_admission(request)
                    .map_err(InterpError::StatelessBifDispatchFailed)?;
                match invocation {
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnArgument(index),
                        retained_pins,
                    } if retained_pins.is_empty() => {
                        self.process
                            .finish_resident_stateless_bif_return_argument(target, index)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnSmall(value),
                        retained_pins,
                    } if retained_pins.is_empty() => {
                        let word = context.small_word(value).map_err(|_| {
                            InterpError::StatelessBifDispatchFailed(
                                ResidentStatelessBifFailure::TerminalInstall,
                            )
                        })?;
                        self.process
                            .finish_resident_stateless_bif_return_immediate(target, word)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                        retained_pins,
                    } if retained_pins.is_empty()
                        && prepared_fixed_atom
                            .as_ref()
                            .is_some_and(|(prepared, _)| prepared == &atom) =>
                    {
                        let (_, word) = prepared_fixed_atom
                            .expect("a selected fixed return retains its prepared word");
                        self.process
                            .finish_resident_stateless_bif_return_immediate(target, word)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnNil,
                        retained_pins,
                    } if retained_pins.is_empty() => {
                        self.process
                            .finish_resident_stateless_bif_return_immediate(
                                target,
                                self.process.nil_word,
                            )
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::GuardFailed,
                        retained_pins,
                    } if retained_pins.is_empty() => {
                        self.process
                            .finish_resident_stateless_bif_guard_failure(target)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Trap(future) => {
                        self.process
                            .finish_resident_stateless_bif_trap(target, future)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    ResidentStatelessBifInvocation::Yielding(start) => {
                        self.process
                            .finish_resident_stateless_bif_yielding(target, start)
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(InlineStatelessBifSettlement::Replay);
                    }
                    invocation @ ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnBuild { .. },
                        ..
                    } if prepared_fixed_atom.is_some() => {
                        // A fixed-result classifier names only the effect's
                        // success word. Keep a different result in the
                        // canonical scheduler settlement.
                        return Ok(InlineStatelessBifSettlement::Pending(invocation));
                    }
                    invocation => {
                        let atoms = ctx.atom_table;
                        let outcome = ctx
                            .resident_ops
                            .with_term_domain_lease(|lease| {
                                self.process.settle_inline_stateless_build(
                                    target, invocation, context, lease, atoms,
                                )
                            })
                            .map_err(InterpError::StatelessBifDispatchFailed)?;
                        return Ok(match outcome {
                            None => InlineStatelessBifSettlement::Replay,
                            Some(invocation) => InlineStatelessBifSettlement::Pending(invocation),
                        });
                    }
                }
            }
        }
        Ok(InlineStatelessBifSettlement::Declined)
    }

    fn check_post_bif_gc_yield(&mut self) -> bool {
        if let Some(ctx) = self.proc_ctx.as_deref_mut()
            && let Some(term_ctx) = ctx.term_context
        {
            let observation = term_ctx.observation();
            ctx.resident_ops.is_gc_desired(
                &self.process.pid,
                &observation,
                self.process.stack_words,
            )
        } else {
            false
        }
    }

    fn finish_resident_stateless_bif_replay(&mut self) -> Result<DispatchStep, InterpError> {
        self.finish_resident_stateless_bif_replay_with_lender(None)
    }

    fn finish_resident_stateless_bif_replay_with_lender(
        &mut self,
        original_lender: Option<&ExecutionModuleDispatchBorrow>,
    ) -> Result<DispatchStep, InterpError> {
        if let Some(holder) = self.process.gates.resident_stateless_bif().as_ref()
            && holder.target == ResidentBifTarget::RuntimeDebuggerNotify
            && holder.runtime_debugger_notify.is_some()
            && matches!(holder.terminal, Some(ResidentStatelessBifTerminal::Return))
        {
            return Err(InterpError::RuntimeDebuggerSendRequested {
                request: RuntimeDebuggerSendRequest {
                    generation: holder.generation,
                    resume_ip: holder.resume_ip,
                    _thread_bound: core::marker::PhantomData,
                },
            });
        }
        // The ready result and destination are admitted before registry effects.
        // Keep the sole registry loan through its allocation-free mutation; a
        // capacity refusal leaves the original ready holder completely intact.
        let mut line_breakpoint = if let Some(holder) =
            self.process.gates.resident_stateless_bif().as_ref()
            && matches!(holder.terminal, Some(ResidentStatelessBifTerminal::Return))
            && let Some(ErlDebuggerBreakpointVerdict::Accepted { install, .. }) =
                holder.erl_debugger_breakpoint.as_ref()
        {
            let vm = self
                .proc_ctx
                .as_deref()
                .and_then(|context| context.vm_registries)
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            match dreamvm_bif_erlang::debugger::prepare_line_breakpoint(vm, *install) {
                Ok(prepared) => Some(prepared),
                Err(_) => {
                    return Err(InterpError::Yielded {
                        resume_ip: self.process.ip,
                    });
                }
            }
        } else {
            None
        };
        let holder = self
            .process
            .gates
            .resident_stateless_bif_mut()
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let mut owner = Some(holder);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let holder = &mut **owner.as_mut().expect("retained replay owner");
            let terminal = holder
                .terminal
                .take()
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            match terminal {
                ResidentStatelessBifTerminal::Return => {
                    if holder.target == ResidentBifTarget::BinaryMatch {
                        let answer = holder
                            .binary_match
                            .take()
                            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                        let outputs = holder
                            .arguments
                            .get(answer.input_count..)
                            .filter(|outputs| outputs.len() == answer.destinations.len())
                            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                        for (destination, value) in answer
                            .destinations
                            .iter()
                            .copied()
                            .zip(outputs.iter().copied())
                        {
                            self.process.write_process_word(destination, value)?;
                        }
                        self.process.ip += 1;
                        return Ok(DispatchStep::Continue);
                    }
                    if holder.target == ResidentBifTarget::CompatibilityBuild {
                        holder
                            .compatibility_build
                            .as_mut()
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?
                            .commit_effect();
                    }
                    if let Some(verdict) = holder.erl_debugger_breakpoint.as_ref() {
                        match verdict {
                            ErlDebuggerBreakpointVerdict::Accepted {
                                module,
                                line,
                                install,
                            } => {
                                line_breakpoint
                                    .take()
                                    .expect(
                                        "an accepted breakpoint retains its admitted registry loan",
                                    )
                                    .commit(module.clone(), *line, *install);
                            }
                            _ => verdict.commit(),
                        }
                    }
                    self.process
                        .write_process_word(holder.destination, holder.result)?;
                    match holder.site {
                        ResidentStatelessBifSite::CallExt => {
                            debug_assert!(!holder.tail);
                            self.process.ip += 1;
                            if self.check_post_bif_gc_yield() {
                                return Ok(DispatchStep::Yield {
                                    resume_ip: self.process.ip,
                                });
                            }
                            Ok(DispatchStep::Continue)
                        }
                        ResidentStatelessBifSite::CallExtOnly
                        | ResidentStatelessBifSite::NifStartBifIntercept => {
                            debug_assert!(holder.tail);
                            let step = self.tail_return_step()?;
                            if matches!(step, DispatchStep::Continue)
                                && self.check_post_bif_gc_yield()
                            {
                                return Ok(DispatchStep::Yield {
                                    resume_ip: self.process.ip,
                                });
                            }
                            Ok(step)
                        }
                        ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => {
                            debug_assert!(!holder.tail);
                            self.process.ip += 1;
                            Ok(DispatchStep::Continue)
                        }
                    }
                }
                ResidentStatelessBifTerminal::GuardFailed => {
                    if holder.fail == Label::NO_FAIL {
                        return Err(InterpError::GuardFailedNoBranch);
                    }
                    self.process.ip = resolve_label(&self.cur_module, holder.fail)?;
                    Ok(DispatchStep::Continue)
                }
                ResidentStatelessBifTerminal::MailboxAwait => {
                    *self.process.gates.resident_stateless_bif_mut() = owner.take();
                    Err(ResidentStatelessBifFailure::StaleRequest.into())
                }
                ResidentStatelessBifTerminal::Exception => {
                    let exception = holder
                        .exception
                        .take()
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    self.process.install_resident_exception(exception);
                    Err(InterpError::ResidentExceptionReady)
                }
                ResidentStatelessBifTerminal::Trap(future) => match holder.site {
                    ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::NifStartBifIntercept => {
                        self.bif_trap_step(future, holder.tail)
                    }
                    ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => {
                        Err(InterpError::Trapped {
                            resume_ip: self.process.ip + 1,
                            future: DebugFuture(future),
                        })
                    }
                },
                ResidentStatelessBifTerminal::Yielding(start) => {
                    let origin_bif = match holder.target {
                        ResidentBifTarget::Stateless(bif) => Some((bif, holder.site)),
                        _ => None,
                    };
                    let mut retained_start = Some(start);
                    let admission = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.process.install_yielding_bif_from_arguments(
                            &mut retained_start,
                            &holder.arguments,
                            origin_bif,
                        )
                    }));
                    if let Some(start) = retained_start {
                        holder.terminal = Some(ResidentStatelessBifTerminal::Yielding(start));
                    }
                    match admission {
                        Ok(result) => {
                            result.map_err(|_| ResidentStatelessBifFailure::YieldingAdmission)?
                        }
                        Err(incident) => std::panic::resume_unwind(incident),
                    }
                    self.process.yielding_bif_dst = holder.destination;
                    self.process.yielding_bif_fail = holder.fail;
                    if !holder.tail {
                        self.process.ip += 1;
                    } else {
                        match self.process.pop_return_frame() {
                            Some(frame)
                                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                                    || frame.return_trace.is_some() =>
                            {
                                self.process.push_return_frame(frame);
                                self.process.resume_via_sentinel_return = true;
                            }
                            Some(frame) => {
                                self.process.y_top = frame.caller_y_top;
                                self.process.restore_stack_words(frame.caller_stack_words);
                                self.process.ip = frame.return_ip;
                                if let Some(module) = frame.return_module {
                                    drop(self.cur_module.replace(module));
                                }
                            }
                            None => self.process.terminate_on_resume = true,
                        }
                    }
                    self.save_dispatch_module();
                    Err(InterpError::ResidentYieldingBifReady)
                }
            }
        }));
        drop(line_breakpoint);
        if let Some(owner) = owner {
            let retired = if matches!(&result, Ok(Ok(DispatchStep::Continue))) {
                if let Some(lender) = original_lender {
                    owner.try_retire_nonfinal_dispatch(lender)
                } else {
                    // Ordinary replay retains the move-only owner in cur_module.
                    // A saved terminal may instead have moved it back to Process.
                    match self
                        .cur_module
                        .0
                        .as_ref()
                        .or(self.process.dispatch_module.as_ref())
                    {
                        Some(lender) => owner.try_retire_nonfinal(lender),
                        None => Err(owner),
                    }
                }
            } else {
                Err(owner)
            };
            match retired {
                Ok(storage) => self.process.stateless_vacant = Some(storage),
                Err(owner) => self.process.retire_stateless_owner(owner),
            }
        }
        match result {
            Ok(result) => result,
            Err(incident) => std::panic::resume_unwind(incident),
        }
    }

    // Run the original fixed-result body without creating a rooted holder.
    // The result slot and canonical atom are admitted before any atomic effect.
    fn try_inline_fixed_counter_add(
        &mut self,
        bif: BifRef,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
    ) -> Result<bool, InterpError> {
        let destination = self.process.reserve_operand_destination(Register::X(0))?;
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return Ok(false);
        };
        let Some(context) = ctx.term_context else {
            return Ok(false);
        };
        let Some(atom) = self.bif_table.selected_nonreplayable_fixed_return_atom(bif) else {
            return Ok(false);
        };
        let Ok(index) = ctx.atom_table.intern(atom.as_str()) else {
            return Ok(false);
        };
        let Ok(result) = context.atom_word(&index) else {
            return Ok(false);
        };
        let arguments = self
            .process
            .x_regs
            .get(..3)
            .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
        // Wider and invalid scalar inputs keep the complete original path.
        if arguments[1..]
            .iter()
            .any(|word| !matches!(context.owner_lexical_small(*word), Ok(Some(_))))
        {
            return Ok(false);
        }
        let mut fcalls = self.process.fcalls;
        let mut retirement_incident = None;
        let mut trace_retirement = Vec::new();
        let invocation = context.with_term_read_loan(|loan| {
            let backend = DirectProcessBifTermBackend {
                arguments,
                context: loan,
            };
            ProcessImpl::<P>::invoke_resident_stateless_body(
                ResidentBifTarget::Stateless(bif),
                ResidentStatelessBifSite::CallExt,
                &mut retirement_incident,
                &mut trace_retirement,
                &mut fcalls,
                &backend,
                self.bif_table,
                Some(atom.clone()),
                prepared_scope,
            )
        })?;
        if let Some(incident) = retirement_incident {
            std::panic::resume_unwind(incident);
        }
        if !trace_retirement.is_empty() {
            return Err(ResidentStatelessBifFailure::Dispatch.into());
        }
        match invocation {
            ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(returned),
                retained_pins,
            } if returned == atom && retained_pins.is_empty() => {
                *self.process.prepared_operand_destination_slot(destination) = result;
                self.process.fcalls = fcalls;
                Ok(true)
            }
            ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::Exception { value: None, .. },
                retained_pins,
            } if retained_pins.is_empty() => {
                // Canonical argument rejection applies no update. Let its
                // ordinary request publish the complete exception frame.
                Ok(false)
            }
            _ => Err(ResidentStatelessBifFailure::Dispatch.into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_static_bif_call(
        &mut self,
        bif_ref: BifRef,
        module_name: &str,
        func_name: &str,
        dest_arity: u32,
        arity: u32,
        arg_count: usize,
        trace_label: &'static str,
        site: DispatchSite,
        is_tail: bool,
        original_lender: Option<&ExecutionModuleDispatchBorrow>,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
    ) -> Result<DispatchStep, InterpError> {
        debug_assert_eq!(dest_arity, arity);
        trace_dispatch(
            trace_label,
            module_name,
            func_name,
            dest_arity,
            DispatchOutcome::Bif,
        );
        let selected_site = if is_tail {
            ResidentStatelessBifSite::CallExtOnly
        } else {
            ResidentStatelessBifSite::CallExt
        };
        if arg_count == 3
            && module_name == "counters"
            && func_name == "add"
            && !is_tail
            && self.bif_table.is_selected_counters_add(bif_ref)
            && self.process.gates.resident_stateless_bif().is_none()
            && self.process.selected_call_trace.is_none()
            && self
                .process
                .gates
                .selected_completed_call_trace_entry()
                .is_none()
            && self.process.resident_lexical_semantic.identity.is_none()
            && self.proc_ctx.as_deref().is_some_and(|ctx| {
                self.cur_module
                    .activated_module()
                    .belongs_to_vm(ctx.services.identity_domain())
                    && ctx.lexical_semantics.as_ref().is_some_and(|semantic| {
                        semantic.workspace.is_clear()
                            && !semantic.workspace.has_instruction_barrier()
                    })
            })
            && self.try_inline_fixed_counter_add(bif_ref, prepared_scope)?
        {
            return self.advance_after_intercept(false);
        }
        if module_name == "erlang"
            && func_name == "++"
            && arg_count == 2
            && self.process.gates.resident_stateless_bif().is_none()
            && self.process.selected_call_trace.is_none()
            && self.process.resident_lexical_semantic.identity.is_none()
            && self.proc_ctx.as_deref().is_some_and(|ctx| {
                self.cur_module
                    .activated_module()
                    .belongs_to_vm(ctx.services.identity_domain())
                    && ctx.lexical_semantics.as_ref().is_some_and(|semantic| {
                        semantic.workspace.is_clear()
                            && !semantic.workspace.has_instruction_barrier()
                    })
            })
            && let Some(context) = self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context)
        {
            let arguments = self
                .process
                .x_regs
                .get(..arg_count)
                .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
            let forwarded = context.with_term_read_loan(|loan| {
                let backend = DirectProcessBifTermBackend {
                    arguments,
                    context: loan,
                };
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
                self.bif_table.probe_argument_forwarding(bif_ref, args)
            });
            if let Some((argument, cost)) = forwarded {
                let result = arguments[argument];
                let charge = cost
                    .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                    .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                    .unwrap_or(0)
                    .min(i32::MAX as u32) as i32;
                self.process.fcalls = self.process.fcalls.saturating_sub(charge);
                self.process.write_process_word(Register::X(0), result)?;
                return self.advance_after_intercept(is_tail);
            }
        }
        if arg_count == 2 {
            let operands = [
                Operand::Register(Register::X(0)),
                Operand::Register(Register::X(1)),
            ];
            if let Some(step) = self.try_dispatch_selected_map_update_bif(
                bif_ref,
                &operands,
                Register::X(0),
                Label::NO_FAIL,
                2,
                selected_site,
            )? {
                return Ok(step);
            }
            if let Some(step) = self.try_dispatch_selected_map_query_bif(
                bif_ref,
                &operands,
                Register::X(0),
                Label::NO_FAIL,
                selected_site,
            )? {
                return Ok(step);
            }
        }
        if arg_count == 3 {
            let operands = [
                Operand::Register(Register::X(0)),
                Operand::Register(Register::X(1)),
                Operand::Register(Register::X(2)),
            ];
            if let Some(step) = self.try_dispatch_selected_map_update_bif(
                bif_ref,
                &operands,
                Register::X(0),
                Label::NO_FAIL,
                3,
                selected_site,
            )? {
                return Ok(step);
            }
            if let Some(step) = self.try_dispatch_selected_map_query_bif(
                bif_ref,
                &operands,
                Register::X(0),
                Label::NO_FAIL,
                selected_site,
            )? {
                return Ok(step);
            }
        }
        self.process.prepare_resident_stateless_bif_x_prefix(
            bif_ref,
            selected_site,
            Register::X(0),
            Label::NO_FAIL,
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            arg_count,
        )?;
        debug_assert_eq!(site.is_tail(), is_tail);
        self.finish_resident_stateless_bif_replay_with_lender(original_lender)
    }

    /// IP-advance for an intercept / BIF that produced a value (non-trap):
    /// `ip += 1` (non-tail) or the frame-popping `tail_return_step` (tail).
    /// Mirrors `finish_intercept_value` minus the `x_regs[0]` write (callers
    /// store the result themselves).
    fn advance_after_intercept(&mut self, is_tail: bool) -> Result<DispatchStep, InterpError> {
        let step = if is_tail {
            self.tail_return_step()?
        } else {
            self.process.ip += 1;
            DispatchStep::Continue
        };
        if matches!(step, DispatchStep::Continue) && self.check_post_bif_gc_yield() {
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        Ok(step)
    }

    /// A BIF / process-BIF returned `Trap(future)`: non-tail resumes at `ip + 1`;
    /// tail pops the caller's frame and resumes at its return IP, honouring the
    /// `APPLY_FUN_RETURN_SENTINEL` (closure body / top-level tail) edge cases.
    fn bif_trap_step(
        &mut self,
        future: dreamvm_process::TrapFuture,
        is_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        if !is_tail {
            return Err(InterpError::Trapped {
                resume_ip: self.process.ip + 1,
                future: DebugFuture(future),
            });
        }
        match self.process.pop_return_frame() {
            Some(frame)
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL || frame.return_trace.is_some() =>
            {
                self.trap_terminating_sentinel(frame, future)
            }
            Some(frame) => {
                self.process.y_top = frame.caller_y_top;
                self.process.restore_stack_words(frame.caller_stack_words);
                self.process.ip = frame.return_ip;
                if let Some(cm) = frame.return_module {
                    drop(self.cur_module.replace(cm));
                }
                Err(InterpError::Trapped {
                    resume_ip: self.process.ip,
                    future: DebugFuture(future),
                })
            }
            None => self.trap_terminating_top_level(future),
        }
    }

    /// call_ext {arity, dest} -- non-tail external call.
    ///
    /// Resolution runs through [`Self::dispatch_resolved_mfa`]: the ordered
    /// intercept chain, then the static BIF table, the process-BIF table, the
    /// higher-order tables, and the ETS tables. Anything none of those serve
    /// falls through to [`Self::op_call_ext_user_module_fallback`], which
    /// dispatches to the loaded module, signals an autoload, or raises
    /// `error:undef`.
    /// Opcode helper for [`Instruction::CallExt`].
    fn op_call_ext(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        self.op_call_ext_with_prepared_scope(arity, dest, module, None)
    }

    fn op_call_ext_with_prepared_scope(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &ExecutionModuleDispatchBorrow,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
    ) -> Result<DispatchStep, InterpError> {
        if self.retained_external_caller_requires_materialization() {
            return Err(self.request_retained_external_materialization(true));
        }
        #[cfg(feature = "test-observability")]
        let native_boundary_scope = enter_external_callsite(module, self.process.ip, dest);
        #[cfg(feature = "test-observability")]
        if native_boundary_scope.is_some()
            && !self
                .process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| {
                    self.process
                        .validate_resident_stateless_bif_replay(
                            holder.target,
                            ResidentStatelessBifSite::CallExt,
                            Register::X(0),
                            Label::NO_FAIL,
                            false,
                            &module.shared(),
                            *arity as usize,
                        )
                        .is_ok()
                })
        {
            record_native_boundary_event(NativeBoundaryEvent::InterpreterCallsiteHit);
        }
        // The opcode `arity` operand and `dest.arity` are the same value for a
        // well-formed CallExt; `dispatch_resolved_mfa` keys on `dest.arity`.
        debug_assert_eq!(*arity, dest.arity);
        // Borrow the MFA name views directly from `dest`. `dest` is rooted in
        // the dispatch loop's loop-local `module` Arc (see `run`'s `module_arc`),
        // NOT in `self.cur_module`, so these `&str` views stay valid across the
        // `self.cur_module` reassignments the cross-module dispatch arms perform
        // below -- no owned copy is required.
        let target_module = module.atom(dest.module);
        let target_function = module.atom(dest.function);
        // Resolve the MFA through the shared dispatch choke-point: the
        // ordered intercept chain + static BIF / process-BIF / HO tables /
        // ETS / runtime BIF. On `FallThrough` (none of those) run the
        // CallExt-specific user-module / autoload Fallback 3 below.
        match self.dispatch_resolved_mfa_after_preflight(
            target_module.atom(),
            target_function.atom(),
            dest.arity,
            DispatchSite::CallExt,
            MfaDispatchHints {
                static_bif: dest.bif_ref(),
                process_bif: dest.process_bif_index(),
            },
            None,
            prepared_scope,
        ) {
            MfaDispatchOutcome::Handled(step) => step,
            MfaDispatchOutcome::FallThrough => {
                self.op_call_ext_user_module_fallback(dest, target_module, target_function)
            }
        }
    }

    /// CallExt user-module / autoload tail (Fallback 3), reached when
    /// [`Self::dispatch_resolved_mfa`] returns `FallThrough`: the MFA is not an
    /// intercept, BIF, process-BIF, HO-table, ETS BIF, or runtime BIF.
    ///
    /// Pushes a cross-module `ReturnFrame` and switches `cur_module` when the
    /// target module is loaded; otherwise signals autoload (ctx-present) or
    /// raises `undef` (no-ctx unit / inner-loop path). The typed target
    /// resolution is shared with the tail fallback.
    fn op_call_ext_user_module_fallback(
        &mut self,
        dest: &ExtFunc,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
    ) -> Result<DispatchStep, InterpError> {
        let module_name: &str = target_module.atom().as_str();
        let func_name: &str = target_function.atom().as_str();
        let dest_arity: u32 = dest.arity;
        let (code_server, module_table) = match self.proc_ctx.as_ref() {
            Some(ctx) => (ctx.code_server.as_deref(), ctx.module_table.as_ref()),
            None => (None, self.process.module_table.as_ref()),
        };
        let target_resolution = resolve_direct_mfa_target(
            &self.cur_module,
            self.process.ip,
            module_table,
            self.process.code_load_epoch(),
            code_server,
            DirectCallTarget {
                dest,
                module: target_module,
                function: target_function,
            },
        );

        if !matches!(
            target_resolution,
            DirectMfaTargetResolution::CurrentExport { .. }
        ) && self
            .process
            .native_local_call
            .pending_external
            .as_ref()
            .is_some_and(|attachment| attachment.frozen_bank().is_some())
        {
            return Err(self.request_retained_external_materialization(true));
        }

        if let Some(ctx) = self.proc_ctx.as_mut() {
            // Fallback 3: cross-module user-code dispatch through the typed
            // resolution above. A live CodeServer supplies the sole current
            // owner; only a registry-free context consults its module-table
            // snapshot.
            //
            // When the target module is loaded in the VM, push a
            // cross-module ReturnFrame and switch self.cur_module to
            // the target. The dispatch loop continues inside the
            // new module until it hits a Return that restores
            // self.cur_module back here.
            //
            // OTP: the C BEAM makes direct inter-module calls via
            // the export table pointer. DREAM's IP is module-local
            // so cross-module calls need an explicit save/restore.
            //
            let (module_present, target, current_owner_for_handler) = match target_resolution {
                DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                    (true, Some((owner, entry_ip)), None)
                }
                DirectMfaTargetResolution::CurrentMissingExport { owner } => {
                    (true, None, Some(owner))
                }
                DirectMfaTargetResolution::Absent => (false, None, None),
            };
            let dispatched = if let Some((target_owner, entry_ip)) = target {
                trace_dispatch(
                    "CallExt",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::UserModule,
                );
                // Chain B (f): call_count + call trace for
                // user-module calls.  call_count fires
                // unconditionally (OTP beam_bp.c model);
                // call_time/call_memory gated on TRACE_CALLS
                // (OTP beam_bp.c::do_session_breakpoint);
                // emit_call_event gated on TRACE_CALLS.
                // Match-spec decision for the
                // call about to be made; arms
                // `return_from` on the pushed
                // frame when `{return_trace}` /
                // `{exception_trace}` fired.

                // Consume the named preflight's exact synthetic frame before
                // installing the ordinary BEAM continuation. Leaving both
                // frames would hide its mark from tail-return collapse.
                let return_trace_mark = self.selected_call_trace_preflight(
                    &target_owner.dispatch_borrow(),
                    entry_ip,
                    false,
                )?;
                // ep-5: last_calls record now lives at the head of
                // op_call_ext (covers BIF + user-module + intercept
                // paths symmetrically).
                // Push cross-module return frame.
                let native_caller = self.process.commit_native_external_caller(
                    self.cur_module.owner(),
                    self.process.ip,
                    false,
                );
                let caller = self.cur_module.replace(target_owner);
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_trace: return_trace_mark,

                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller,
                });
                self.process.ip = entry_ip;
                // The original caller boundary and exact callee owner are
                // committed before the selected consumer borrows this entry.
                return self.finish_resolved_beam_entry(
                    dest_arity,
                    entry_ip,
                    Some(NativeLocalCallKind::Call),
                );
            } else {
                false
            };
            if !dispatched {
                // D1b auto-load hook. Module absent ->
                // signal a load (the scheduler, or the
                // apply_fun inline retry, resolves it on
                // the code path and re-runs this call: OTP
                // error_handler:undefined_function/3 ->
                // code:ensure_loaded/1). Module PRESENT but
                // the export is missing -> a genuine
                // catchable undef (OTP raises undef after a
                // successful ensure_loaded when the MFA is
                // not exported -- never an interpreter
                // fault / VM crash). S1.
                if !module_present {
                    let can_autoload = ctx.code_server.is_some();
                    return self.signal_autoload(
                        "CallExt",
                        target_module.clone(),
                        target_function.clone(),
                        dest_arity,
                        can_autoload,
                        false,
                    );
                }
                // Check process_flag(error_handler, M) before raising undef.
                //
                // OTP: `call_error_handler` in `beam_emu.c` / `beam_common.c`
                // reads `c_p->u.error_handler` (set by `process_flag_2`
                // `am_error_handler` arm) and dispatches to
                // `ErrorHandler:undefined_function(Mod, Fun, Args)`.
                // If that dispatch also fails (no CUSTOM handler set, or the
                // handler is not loaded), fall through to the ordinary undef
                // exception.
                // A custom handler replaces `undefined_function/3` wholesale,
                // so it is consulted first; only the DEFAULT handler goes on
                // to the module's own `'$handle_undefined_function'/2`.
                let dispatched_to_handler = match self.try_dispatch_error_handler(
                    target_module,
                    target_function,
                    dest_arity,
                    false,
                )? {
                    UndefinedFunctionHandlerDisposition::StockDefault => self
                        .try_dispatch_module_undefined_handler_with_entry(
                            target_module,
                            target_function,
                            dest_arity,
                            UndefinedFunctionEntryMode::Opcode { is_tail: false },
                            current_owner_for_handler,
                        )?,
                    UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                    UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                };

                if dispatched_to_handler {
                    // error_handler dispatch succeeded; continue the dispatch loop.
                    // The handler will be called on the next iteration.
                } else {
                    trace_dispatch(
                        "CallExt",
                        module_name,
                        func_name,
                        dest_arity,
                        DispatchOutcome::Undef,
                    );

                    {
                        return Err(self
                            .process
                            .request_synthetic_undef_materialization(
                                target_module.atom().clone(),
                                target_function.atom().clone(),
                                dest_arity as usize,
                                false,
                            )
                            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                    }
                }
            }
        } else {
            // No self.proc_ctx (we are inside the recursive
            // dispatch_loop spawned by `apply_fun`). Fall
            // back to the module_table stashed on the
            // self.process at first dispatch_loop entry so
            // cross-module user-code calls inside fun
            // bodies still dispatch (G1d: supervisor's
            // `Start` fun calls gen_server:start_link/...).
            //
            // Static BIF table was already consulted by
            // the outer match arm above; this branch only
            // handles cross-module user code.
            let (module_present, target) = match target_resolution {
                DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                    (true, Some((owner, entry_ip)))
                }
                DirectMfaTargetResolution::CurrentMissingExport { .. } => (true, None),
                DirectMfaTargetResolution::Absent => (false, None),
            };
            let dispatched = if let Some((target_owner, entry_ip)) = target {
                trace_dispatch(
                    "CallExt",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::UserModule,
                );
                let return_trace_mark = self.selected_call_trace_preflight(
                    &target_owner.dispatch_borrow(),
                    entry_ip,
                    false,
                )?;
                let caller = self.cur_module.replace(target_owner);
                self.process.push_return_frame(ReturnFrame {
                    return_ip: self.process.ip + 1,
                    return_module: Some(caller),
                    caller_y_top: self.process.y_top,
                    caller_stack_words: self.process.stack_words,
                    return_trace: return_trace_mark,

                    resident_ets_fold: None,
                    retained_y_ceiling: 0,
                    debugger_saved_x: None,
                    native_caller: None,
                });
                self.process.ip = entry_ip;
                return self.finish_resolved_beam_entry(dest_arity, entry_ip, None);
            } else {
                false
            };
            if !dispatched {
                // D1b: this is the self.proc_ctx-absent dispatch
                // loop -- no code server is reachable here, so
                // no auto-load can be satisfied. (`apply_fun`
                // with a ctx threads it into the inner loop, so
                // a ctx-bearing closure body takes the ctx-path
                // above; this no-ctx arm is the standalone /
                // unit-test path.) Module absent -> undef;
                // module present but no export -> undef (S1).
                if !module_present {
                    return self.signal_autoload(
                        "CallExt",
                        target_module.clone(),
                        target_function.clone(),
                        dest_arity,
                        false,
                        false,
                    );
                }
                trace_dispatch(
                    "CallExt",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::Undef,
                );

                {
                    return Err(self
                        .process
                        .request_synthetic_undef_materialization(
                            target_module.atom().clone(),
                            target_function.atom().clone(),
                            dest_arity as usize,
                            false,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// call_ext_only {arity, dest} -- tail external call (+ call_ext_last).
    ///
    /// Same BIF dispatch as call_ext but without pushing a return frame
    /// (tail call). At v0.2, self.process-aware BIFs are checked as a fallback
    /// when the main BIF table has no match.
    /// Opcode helper for [`Instruction::CallExtOnly`].
    fn op_call_ext_only(
        &mut self,
        arity: &u32,
        dest: &ExtFunc,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        #[cfg(feature = "test-observability")]
        let native_boundary_scope = enter_external_callsite(module, self.process.ip, dest);
        #[cfg(feature = "test-observability")]
        if native_boundary_scope.is_some()
            && !self
                .process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| {
                    self.process
                        .validate_resident_stateless_bif_replay(
                            holder.target,
                            ResidentStatelessBifSite::CallExtOnly,
                            Register::X(0),
                            Label::NO_FAIL,
                            true,
                            &module.shared(),
                            *arity as usize,
                        )
                        .is_ok()
                })
        {
            record_native_boundary_event(NativeBoundaryEvent::InterpreterCallsiteHit);
        }
        // Borrow the MFA name views directly from `dest`. `dest` is rooted in
        // the dispatch loop's loop-local `module` Arc (see `run`'s `module_arc`),
        // NOT in `self.cur_module`, so these canonical atom loans stay valid across the
        // `self.cur_module` reassignments the cross-module dispatch arms perform
        // below -- no owned copy is required.
        // The opcode `arity` operand and `dest.arity` are the same value for a
        // well-formed CallExtOnly; `dispatch_resolved_mfa` keys on `dest.arity`.
        debug_assert_eq!(*arity, dest.arity);
        let target_module = module.atom(dest.module);
        let target_function = module.atom(dest.function);
        // Resolve the MFA through the shared dispatch choke-point (tail
        // site). On `FallThrough` run the CallExtOnly-specific user-module /
        // autoload Fallback 3 below.
        match self.dispatch_resolved_mfa_after_preflight(
            target_module.atom(),
            target_function.atom(),
            dest.arity,
            DispatchSite::CallExtOnly,
            MfaDispatchHints {
                static_bif: dest.bif_ref(),
                process_bif: dest.process_bif_index(),
            },
            Some(module),
            None,
        ) {
            MfaDispatchOutcome::Handled(step) => step,
            MfaDispatchOutcome::FallThrough => {
                self.op_call_ext_only_user_module_fallback(dest, target_module, target_function)
            }
        }
    }

    /// CallExtOnly user-module / autoload tail (Fallback 3, tail-call variant),
    /// reached when [`Self::dispatch_resolved_mfa`] returns `FallThrough`.
    ///
    /// Tail-call frame management: NO new return frame is pushed -- the current
    /// module is stamped onto the top frame (C16) then `cur_module` is swapped.
    /// The typed target resolution is shared with the non-tail fallback.
    fn op_call_ext_only_user_module_fallback(
        &mut self,
        dest: &ExtFunc,
        target_module: &AtomIndex,
        target_function: &AtomIndex,
    ) -> Result<DispatchStep, InterpError> {
        let module_name: &str = target_module.atom().as_str();
        let func_name: &str = target_function.atom().as_str();
        let dest_arity: u32 = dest.arity;
        let (code_server, module_table) = match self.proc_ctx.as_ref() {
            Some(ctx) => (ctx.code_server.as_deref(), ctx.module_table.as_ref()),
            None => (None, self.process.module_table.as_ref()),
        };
        let target_resolution = resolve_direct_mfa_target(
            &self.cur_module,
            self.process.ip,
            module_table,
            self.process.code_load_epoch(),
            code_server,
            DirectCallTarget {
                dest,
                module: target_module,
                function: target_function,
            },
        );
        if let Some(ctx) = self.proc_ctx.as_mut() {
            // Read up front, because this is the only thing the not-dispatched
            // path still needs `ctx` for. Reading it here ends the `ctx` borrow
            // before the dispatched arm below, which lets that arm call
            // `&mut self` helpers (`push_tail_trace_return_frame`) rather than
            // open-code them. The two paths are mutually exclusive, so the
            // conflict this avoids was a borrow-checker constraint rather than a
            // real one, and the cost is one `Option::is_some()` on a field.
            let can_autoload = ctx.code_server.is_some();
            // Fallback 3: cross-module user-code dispatch through the same
            // CodeServer-first typed resolution as CallExt. Tail-call variant:
            // no new return frame is pushed; just switch self.cur_module.
            let (module_present, target, current_owner_for_handler) = match target_resolution {
                DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                    (true, Some((owner, entry_ip)), None)
                }
                DirectMfaTargetResolution::CurrentMissingExport { owner } => {
                    (true, None, Some(owner))
                }
                DirectMfaTargetResolution::Absent => (false, None, None),
            };
            let dispatched = if let Some((target_owner, entry_ip)) = target {
                trace_dispatch(
                    "CallExtOnly",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::UserModule,
                );
                // Chain B (f): call_count + call trace for the
                // cross-module TAIL call. A `[local]` pattern
                // (`dbg:tpl`) fires on the callee regardless of
                // how it is reached -- including a `call_ext_only`
                // tail call into another module's user code (the
                // gen_server / gen mutual-tail pattern). The
                // non-tail CallExt arm runs the identical seam; the
                // tail arm previously skipped it, dropping the
                // `call` event (OTP delivers it). call_count fires
                // unconditionally (OTP beam_bp.c model);
                // call_time/call_memory and emit gated on TRACE_CALLS.

                let return_trace_mark = self.selected_call_trace_preflight(
                    &target_owner.dispatch_borrow(),
                    entry_ip,
                    true,
                )?;
                // Tail call: swap modules without pushing a frame. Repair the
                // active return boundary before the optional tail-trace frame
                // is pushed. The existing stack may already end in a trace
                // sentinel, so the shared helper searches past that transparent
                // frame while still stopping at an apply-fun owner boundary.
                drop(self.process.commit_native_external_caller(
                    self.cur_module.owner(),
                    self.process.ip,
                    true,
                ));
                self.enter_tail_module(target_owner);
                self.push_tail_trace_return_frame(return_trace_mark);
                self.process.ip = entry_ip;
                // The original caller boundary and exact callee owner are
                // committed before the selected consumer borrows this entry.
                return self.finish_resolved_beam_entry(
                    dest_arity,
                    entry_ip,
                    Some(NativeLocalCallKind::Only),
                );
            } else {
                false
            };
            if !dispatched {
                // D1b auto-load hook (tail-call). resume_ip
                // is this CallExtOnly so the load + re-run
                // re-executes the tail call. Module present
                // but no export -> catchable undef (S1).
                if !module_present {
                    return self.signal_autoload(
                        "CallExtOnly",
                        target_module.clone(),
                        target_function.clone(),
                        dest_arity,
                        can_autoload,
                        true,
                    );
                }
                let dispatched_to_handler = match self.try_dispatch_error_handler(
                    target_module,
                    target_function,
                    dest_arity,
                    true,
                )? {
                    UndefinedFunctionHandlerDisposition::StockDefault => self
                        .try_dispatch_module_undefined_handler_with_entry(
                            target_module,
                            target_function,
                            dest_arity,
                            UndefinedFunctionEntryMode::Opcode { is_tail: true },
                            current_owner_for_handler,
                        )?,
                    UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                    UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                };
                if dispatched_to_handler {
                    return Ok(DispatchStep::Continue);
                }
                trace_dispatch(
                    "CallExtOnly",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::Undef,
                );

                {
                    return Err(self
                        .process
                        .request_synthetic_undef_materialization(
                            target_module.atom().clone(),
                            target_function.atom().clone(),
                            dest_arity as usize,
                            true,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
            }
        } else {
            // No self.proc_ctx: recursive dispatch_loop spawned
            // by `apply_fun`. Fall back to `self.process.module_table`
            // for cross-module tail dispatch so a fun body
            // can tail-call user code in another module.
            let (module_present, target) = match target_resolution {
                DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                    (true, Some((owner, entry_ip)))
                }
                DirectMfaTargetResolution::CurrentMissingExport { .. } => (true, None),
                DirectMfaTargetResolution::Absent => (false, None),
            };
            let dispatched = if let Some((target_owner, entry_ip)) = target {
                trace_dispatch(
                    "CallExtOnly",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::UserModule,
                );
                // Tail call: NO return frame push. Stamp
                // the current module onto the top frame
                // (C16) before the swap so a `None` frame
                // pushed by a local `call` restores the
                // right module on the eventual return.
                let return_trace_mark = self.selected_call_trace_preflight(
                    &target_owner.dispatch_borrow(),
                    entry_ip,
                    true,
                )?;
                self.enter_tail_module(target_owner);
                self.push_tail_trace_return_frame(return_trace_mark);
                self.process.ip = entry_ip;
                return self.finish_resolved_beam_entry(dest_arity, entry_ip, None);
            } else {
                false
            };
            if !dispatched {
                // D1b: self.proc_ctx-absent (standalone / unit-test)
                // tail call -- no code server reachable, so no
                // auto-load. Absent or no-export both -> undef.
                if !module_present {
                    return self.signal_autoload(
                        "CallExtOnly",
                        target_module.clone(),
                        target_function.clone(),
                        dest_arity,
                        false,
                        true,
                    );
                }
                trace_dispatch(
                    "CallExtOnly",
                    module_name,
                    func_name,
                    dest_arity,
                    DispatchOutcome::Undef,
                );

                {
                    let dispatched_to_handler = match self.try_dispatch_error_handler(
                        target_module,
                        target_function,
                        dest_arity,
                        true,
                    )? {
                        UndefinedFunctionHandlerDisposition::StockDefault => self
                            .try_dispatch_module_undefined_handler(
                                target_module,
                                target_function,
                                dest_arity,
                                true,
                            )?,
                        UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                        UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                    };
                    if dispatched_to_handler {
                        return Ok(DispatchStep::Continue);
                    }
                    return Err(self
                        .process
                        .request_synthetic_undef_materialization(
                            target_module.atom().clone(),
                            target_function.atom().clone(),
                            dest_arity as usize,
                            true,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
            }
        }
        Ok(DispatchStep::Continue)
    }

    fn try_dispatch_small_arithmetic(
        &mut self,
        bif: BifRef,
        left: &Operand,
        right: &Operand,
        destination: Register,
    ) -> Result<Option<DispatchStep>, InterpError> {
        // A fitting Small arithmetic result needs no graph construction or
        // heap admission. Retained operations must finish through their
        // original holder; every unsupported scalar case keeps that path.
        let Some(operator) = self.bif_table.selected_small_arithmetic_operator(bif) else {
            return Ok(None);
        };
        let semantic = &self.process.resident_lexical_semantic;
        let clear = self.process.gates.resident_stateless_bif().is_none()
            && self.process.selected_call_trace.is_none()
            && semantic.identity.is_none()
            && semantic.roots.is_empty()
            && semantic.semantic_root_admission.is_none()
            && semantic.semantics.is_clear()
            && self.proc_ctx.as_deref().is_some_and(|context| {
                context.lexical_semantics.as_ref().is_some_and(|context| {
                    context.workspace.is_clear() && !context.workspace.has_instruction_barrier()
                }) && self
                    .cur_module
                    .activated_module()
                    .belongs_to_vm(context.services.identity_domain())
            });
        if clear
            && let Some(terms) = self
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)
        {
            let module = self.cur_module.activated_module();
            let left = selected_operand_small(left, self.process, module, terms)?;
            let right = selected_operand_small(right, self.process, module, terms)?;
            if let (Some(left), Some(right)) = (left, right) {
                let value = match operator {
                    "+" => left.checked_add(right),
                    "-" => left.checked_sub(right),
                    "*" => left.checked_mul(right),
                    "div" => left.checked_div(right),
                    "rem" => left.checked_rem(right),
                    "band" => Some(left & right),
                    "bor" => Some(left | right),
                    "bxor" => Some(left ^ right),
                    _ => unreachable!("the exact canonical arithmetic callback qualified"),
                };
                if let Some(value) = value
                    && let Ok(word) = terms.small_word(value)
                {
                    self.process.write_process_word(destination, word)?;
                    self.process.ip += 1;
                    return Ok(Some(DispatchStep::Continue));
                }
            }
        }
        Ok(None)
    }

    fn dispatch_resident_stateless_opcode(
        &mut self,
        bif: BifRef,
        operands: &[Operand],
        destination: Register,
        fail: Label,
        gc_aware: bool,
        live: u32,
    ) -> Result<DispatchStep, InterpError> {
        if let Some(operation) = self.selected_pdict_target(bif)? {
            if gc_aware {
                return Err(ResidentStatelessBifFailure::InvalidProcessDictionaryRoute.into());
            }
            self.process.prepare_resident_process_dictionary_operands(
                bif,
                operation,
                ResidentStatelessBifSite::Bif,
                destination,
                fail,
                false,
                self.cur_module.owner().dispatch_borrow(),
                operands,
            )?;
            return self.finish_resident_stateless_bif_replay();
        }
        let site = if gc_aware {
            ResidentStatelessBifSite::GcBif
        } else {
            ResidentStatelessBifSite::Bif
        };
        let process_index = self.bif_table.process_bif_index(bif).and_then(|index| {
            self.proc_ctx.as_deref().and_then(|context| {
                context
                    .process_bif_table
                    .entry_view(index)
                    .filter(|entry| usize::try_from(entry.arity).ok() == Some(operands.len()))
                    .and_then(|_| context.process_bif_table.selected_index(index))
            })
        });
        if let Some(process_index) = process_index {
            self.process.prepare_resident_inline_process_bif_operands(
                process_index,
                site,
                destination,
                fail,
                self.cur_module.owner().dispatch_borrow(),
                operands,
            )?;
            // Preparation validates the original site, owner and destination.
            // A completed call consumes its retained terminal instead of
            // materializing and invoking the process provider again.
            if self
                .process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.terminal.is_some())
            {
                return self.finish_resident_stateless_bif_replay();
            }
            let call = self.process.materialized_inline_process_bif_call(
                process_index,
                site,
                operands.len(),
            )?;
            return self.dispatch_direct_process_bif(call);
        }
        if let Some(step) =
            self.try_dispatch_selected_map_update_bif(bif, operands, destination, fail, live, site)?
        {
            return Ok(step);
        }
        if let Some(step) =
            self.try_dispatch_selected_map_query_bif(bif, operands, destination, fail, site)?
        {
            return Ok(step);
        }
        let terms = self.proc_ctx.as_deref().and_then(|context| {
            self.cur_module
                .activated_module()
                .belongs_to_vm(context.services.identity_domain())
                .then_some(context.term_context)
                .flatten()
        });
        let module = self.cur_module.activated_module();
        let nil = self.process.nil_word;
        let immediate = |value: &ModuleValue| match value {
            ModuleValue::Small(value) => terms.and_then(|terms| terms.small_word(*value).ok()),
            ModuleValue::Atom(locus) => terms.and_then(|terms| {
                module
                    .atom(*locus)
                    .and_then(|atom| terms.atom_word(atom).ok())
            }),
            ModuleValue::Nil => terms.map(|_| nil),
            ModuleValue::Image(_) => None,
        };
        self.process.prepare_resident_stateless_bif_operands(
            bif,
            site,
            destination,
            fail,
            false,
            self.cur_module.owner().dispatch_borrow(),
            operands,
            Some(&immediate),
        )?;
        self.finish_resident_stateless_bif_replay()
    }

    #[allow(clippy::too_many_arguments)]
    fn op_gc_bif2(
        &mut self,
        fail: &Label,
        live: &u32,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        self.process.record_gc_live(*live);
        if let Some(step) = self.try_dispatch_small_arithmetic(*bif, a, b, *dst)? {
            return Ok(step);
        }
        self.dispatch_resident_stateless_opcode(
            *bif,
            &[a.clone(), b.clone()],
            *dst,
            *fail,
            true,
            *live,
        )
    }

    fn op_gc_bif1(
        &mut self,
        fail: &Label,
        live: &u32,
        bif: &BifRef,
        a: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        self.process.record_gc_live(*live);
        self.dispatch_resident_stateless_opcode(
            *bif,
            core::slice::from_ref(a),
            *dst,
            *fail,
            true,
            *live,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn op_gc_bif3(
        &mut self,
        fail: &Label,
        live: &u32,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        c: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        self.process.record_gc_live(*live);
        self.dispatch_resident_stateless_opcode(
            *bif,
            &[a.clone(), b.clone(), c.clone()],
            *dst,
            *fail,
            true,
            *live,
        )
    }

    fn op_bif2(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        if let Some(step) = self.try_dispatch_small_arithmetic(*bif, a, b, *dst)? {
            return Ok(step);
        }
        self.dispatch_resident_stateless_opcode(
            *bif,
            &[a.clone(), b.clone()],
            *dst,
            *fail,
            false,
            0,
        )
    }

    fn op_bif1(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        self.dispatch_resident_stateless_opcode(
            *bif,
            core::slice::from_ref(a),
            *dst,
            *fail,
            false,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn op_bif3(
        &mut self,
        fail: &Label,
        bif: &BifRef,
        a: &Operand,
        b: &Operand,
        c: &Operand,
        dst: &Register,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        self.dispatch_resident_stateless_opcode(
            *bif,
            &[a.clone(), b.clone(), c.clone()],
            *dst,
            *fail,
            false,
            0,
        )
    }

    fn op_bif0(
        &mut self,
        dest: &ExtFunc,
        dst: &Register,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let module_name = module.atom(dest.module).atom().as_str();
        let function_name = module.atom(dest.function).atom().as_str();
        let process_hint = dest.process_bif_index();
        let static_bif = dest.bif_ref().or_else(|| {
            if process_hint.is_some() {
                None
            } else {
                self.bif_table.lookup(module_name, function_name, 0)
            }
        });
        if let Some(bif) = static_bif {
            return self.dispatch_resident_stateless_opcode(
                bif,
                &[],
                *dst,
                Label::NO_FAIL,
                false,
                0,
            );
        }
        let selected = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| {
                process_hint
                    .map(|index| index as usize)
                    .or_else(|| ctx.process_bif_table.lookup(module_name, function_name, 0))
            })
            .and_then(|idx| {
                self.proc_ctx
                    .as_deref()
                    .and_then(|ctx| ctx.process_bif_table.selected_index(idx))
            })
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        trace_dispatch(
            "Bif0",
            module_name,
            function_name,
            0,
            DispatchOutcome::ProcessBif,
        );
        self.dispatch_direct_process_bif_x_prefix(
            selected,
            ResidentStatelessBifSite::Bif,
            *dst,
            Label::NO_FAIL,
            false,
            self.cur_module.owner().dispatch_borrow(),
            0,
            None,
        )
    }

    /// Resolve a loaded module by name for a cross-module native-record
    /// definition lookup (external `#Module:Name{}` create in a foreign module).
    ///
    /// Checks the process's `module_table` snapshot (the `Vm::call` path seeds
    /// it directly) and the on-slot `ProcessBifCtx` snapshot (the scheduler
    /// path). Returns `None` if the module is not loaded -- OTP's
    /// `erts_record_find_entry` returns NULL for an unloaded module, which the
    /// caller maps to `badrecord`. Returns a refcount-bumped `Arc` so the caller
    /// can borrow the module's `RecordDef`s past this call.
    fn resolve_loaded_module(&self, name: &AtomIndex) -> Option<Arc<ActivatedExecutionModule>> {
        if let Some(mt) = self.process.module_table.as_ref()
            && let Some(m) = mt.get(name)
        {
            return Some(Arc::clone(m));
        }
        if let Some(ctx) = self.proc_ctx.as_ref()
            && let Some(mt) = ctx.module_table.as_ref()
            && let Some(m) = mt.get(name)
        {
            return Some(Arc::clone(m));
        }
        None
    }

    /// Start or replay one exact selected process send without moving either
    /// register before the scheduler has published every trace phase.
    /// Inspect the existing lexical argument roles only when diagnostics are enabled.
    fn trace_selected_send_roles(&self, site: &'static str) {
        if !dispatch_trace::send_enabled() {
            return;
        }
        let Some(context) = self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context) else {
            return;
        };
        let Some(arguments) = self.process.x_regs.get(..2) else {
            return;
        };
        let backend = DirectProcessBifTermBackend { arguments, context };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        dispatch_trace::trace_selected_send(site, u64::from(self.process.pid.id()), args);
    }

    fn finish_or_request_selected_send(
        &mut self,
        request: SelectedSendRequest,
    ) -> Result<DispatchStep, InterpError> {
        let (target, priority) = {
            let holder = self.process.validate_selected_send_request(&request)?;
            // Ready send/3 holders have already validated and charged options.
            // Tail sends retain owning settlement until their original return
            // continuation can be consumed in this Dispatcher.
            if !matches!(
                holder.site,
                SelectedSendSite::Opcode
                    | SelectedSendSite::External {
                        function: "send",
                        arity: 3,
                        tail: false,
                        ..
                    }
            ) || !holder.routes.is_empty()
                || holder.detach.is_some()
                || holder.badarg_prepared
            {
                return Err(InterpError::SelectedSendRequested { request });
            }
            match &holder.target {
                SelectedSendTarget::Pid(pid) => (
                    dreamvm_process::FittingOwnerLocalSendTarget::Pid(pid),
                    holder.policy.priority,
                ),
                SelectedSendTarget::Alias(alias) => (
                    dreamvm_process::FittingOwnerLocalSendTarget::Alias(alias),
                    holder.policy.priority,
                ),
                _ => return Err(InterpError::SelectedSendRequested { request }),
            }
        };
        self.process.validate_selected_send_completion(&request)?;
        let outcome = {
            let ctx = self
                .proc_ctx
                .as_deref_mut()
                .ok_or(SelectedSendFailure::StaleRequest)?;
            let terms = ctx.term_context.ok_or(SelectedSendFailure::StaleRequest)?;
            let result =
                self.process
                    .prepare_selected_send_completion(&request, terms, ctx.atom_table)?;
            // Completion is `ok` for send/3, while X1 remains the payload.
            let message = self.process.selected_send_message_word(&request)?;
            let outcome = ctx
                .resident_ops
                .try_fitting_owner_local_send(target, message, priority);
            (outcome, result)
        };
        match outcome {
            (dreamvm_process::FittingOwnerLocalEffectResult::Miss, _) => {
                Err(InterpError::SelectedSendRequested { request })
            }
            (dreamvm_process::FittingOwnerLocalEffectResult::Published, result) => {
                if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                    ctx.resident_ops.record_saved_call(
                        &self.process.pid,
                        dreamvm_process::SavedCallEvent::Send,
                    );
                }
                self.process.complete_selected_send(request, result);
                Ok(DispatchStep::Continue)
            }
            (dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop, result) => {
                if let Some(ctx) = self.proc_ctx.as_deref_mut() {
                    ctx.resident_ops.record_saved_call(
                        &self.process.pid,
                        dreamvm_process::SavedCallEvent::Send,
                    );
                }
                self.process.complete_selected_send(request, result);
                Err(InterpError::Yielded {
                    resume_ip: self.process.ip,
                })
            }
        }
    }

    fn selected_process_send_opcode(
        &mut self,
        target: Option<SelectedSendTarget>,
        site: SelectedSendSite,
        policy: Option<SelectedSendPolicy>,
    ) -> Result<DispatchStep, InterpError> {
        if let Some(holder) = self
            .process
            .selected_send
            .as_ref()
            .and_then(SelectedSendState::ready)
        {
            if holder.resume_ip != self.process.ip || holder.site != site {
                self.process.selected_send = None;
                return Err(SelectedSendFailure::StaleRequest.into());
            }
            let request = SelectedSendRequest {
                generation: holder.generation,
                resume_ip: holder.resume_ip,
                _thread_bound: core::marker::PhantomData,
            };
            return self.finish_or_request_selected_send(request);
        }

        let Some(ctx) = self.proc_ctx.as_deref() else {
            return Err(SelectedSendFailure::StaleRequest.into());
        };
        let Some(vm) = ctx.vm_registries else {
            return Err(SelectedSendFailure::StaleRequest.into());
        };
        let target = target.ok_or(SelectedSendFailure::StaleRequest)?;
        let policy = policy.ok_or(SelectedSendFailure::StaleRequest)?;
        let routes = if ctx.resident_ops.process_is_sensitive(&self.process.pid) == Some(true) {
            Vec::new()
        } else {
            dreamvm_bif_erlang::trace::snapshot_selected_message_routes(
                vm,
                &self.process.pid,
                dreamvm_trace::registry::SelectedMessageTraceClass::Send,
            )
            .map_err(|_| InterpError::Yielded {
                resume_ip: self.process.ip,
            })?
        };
        let generation = self
            .process
            .next_selected_send_generation
            .ok_or(SelectedSendFailure::StaleRequest)?;
        self.process.next_selected_send_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.process.selected_send = Some(SelectedSendState::Ready(SelectedSendHolder {
            generation,
            resume_ip: self.process.ip,
            site,
            target,
            routes,
            detach: None,
            badarg_prepared: false,
            policy,
        }));
        match site {
            SelectedSendSite::Opcode => {
                // Route snapshot refusal may yield before this holder exists.
                // The admitted original holder now owns every retry.
                if self.process.save_calls_depth.is_some()
                    && let Some(ctx) = self.proc_ctx.as_deref_mut()
                {
                    ctx.resident_ops.record_saved_call(
                        &self.process.pid,
                        dreamvm_process::SavedCallEvent::Mfa(
                            erly_symbols::Atom::known("erlang"),
                            erly_symbols::Atom::known("send"),
                            2,
                        ),
                    );
                }
                self.trace_selected_send_roles("Send");
            }
            SelectedSendSite::External {
                function: "send",
                arity: 2,
                diagnostic_site,
                ..
            } => {
                self.trace_selected_send_roles(diagnostic_site);
            }
            _ => {}
        }
        self.finish_or_request_selected_send(SelectedSendRequest {
            generation,
            resume_ip: self.process.ip,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// send -- send X[1] to X[0]; requires ProcessBifCtx.
    ///
    /// X[0] = target Pid, X[1] = message.
    /// Returns the message in X[0] per BEAM semantics.
    /// Opcode helper for [`Instruction::Send`].
    fn op_send(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if self.process.release_saved_call_refresh() {
            return Err(InterpError::Yielded {
                resume_ip: self.process.ip,
            });
        }
        if self.process.selected_send.is_some() {
            return self.selected_process_send_opcode(None, SelectedSendSite::Opcode, None);
        }
        let designator = {
            let ctx = self
                .proc_ctx
                .as_deref()
                .ok_or(SelectedSendFailure::StaleRequest)?;
            let terms = ctx.term_context.ok_or(SelectedSendFailure::StaleRequest)?;
            let target = self
                .process
                .x_regs
                .first()
                .copied()
                .ok_or(SelectedSendFailure::StaleRequest)?;
            decode_selected_send_designator(terms, &ctx.services, target)
                .map_err(|()| SelectedSendFailure::StaleRequest)?
        };
        match designator {
            SelectedSendDesignator::Process(target) => self.selected_process_send_opcode(
                Some(target),
                SelectedSendSite::Opcode,
                Some(SelectedSendPolicy::default()),
            ),
            SelectedSendDesignator::Port { target, authored } => {
                let operation = {
                    let context = self
                        .proc_ctx
                        .as_deref()
                        .and_then(|ctx| ctx.term_context)
                        .ok_or(SelectedSendFailure::StaleRequest)?;
                    let arguments = self
                        .process
                        .x_regs
                        .get(..2)
                        .ok_or(SelectedSendFailure::StaleRequest)?;
                    let backend = DirectProcessBifTermBackend { arguments, context };
                    let brand = NativeCallBrand::new();
                    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
                    selected_port_bang_operation(args, 1).map_err(|failure| {
                        InterpError::ResidentPortPrepublicationFailed { failure }
                    })?
                };
                self.selected_process_send_opcode(
                    Some(SelectedSendTarget::Port {
                        port: target,
                        authored,
                        operation,
                    }),
                    SelectedSendSite::Opcode,
                    Some(SelectedSendPolicy::default()),
                )
            }
            SelectedSendDesignator::MalformedTuple => {
                // This terminal transfers directly into the existing exception
                // materialization owner; it never replays the send opcode.
                if self.process.save_calls_depth.is_some()
                    && let Some(ctx) = self.proc_ctx.as_deref_mut()
                {
                    ctx.resident_ops.record_saved_call(
                        &self.process.pid,
                        dreamvm_process::SavedCallEvent::Mfa(
                            erly_symbols::Atom::known("erlang"),
                            erly_symbols::Atom::known("send"),
                            2,
                        ),
                    );
                }
                self.trace_selected_send_roles("Send");
                Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "send", 2)
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
            }
            SelectedSendDesignator::InvalidTraceable => self.selected_process_send_opcode(
                Some(SelectedSendTarget::InvalidTraceable {
                    role: SelectedSendAuthoredTargetRole::TargetArgument,
                }),
                SelectedSendSite::Opcode,
                Some(SelectedSendPolicy::default()),
            ),
        }
    }

    /// loop_rec {fail, dst} -- peek at the mailbox head
    ///
    /// Signal drain (E2): before each LoopRec scan, drain the self.process's
    /// signal queue. Signals checked preemptively here -- Exit signals
    /// may kill the self.process (returning immediately), while Down/Monitor/
    /// Link/Unlink signals update self.process state or deliver mailbox
    /// messages.
    ///
    /// OTP: the middle-queue drain (`erts_proc_sig_receive_helper` in
    /// `erl_proc_sig_queue.c:7716`, called from `msg_instrs.tab:88`)
    /// is invoked when the mailbox is empty at the `loop_rec__` entry
    /// point. DREAM mirrors this by draining before each `LoopRec`
    /// dispatch.
    ///
    /// If the self.process has a message (after signal drain), put it in `dst`
    /// and fall through. If no message, jump to `fail` (which should
    /// reach a `wait`).
    ///
    /// Requires ProcessBifCtx to access the self.process's mailbox and signal
    /// queue via ResidentOps. If self.proc_ctx is None (single-process
    /// mode without a scheduler), jump to fail unconditionally.
    /// Opcode helper for [`Instruction::LoopRec`].
    fn op_loop_rec(
        &mut self,
        fail: &Label,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if self.process.release_saved_call_refresh() {
            return Err(InterpError::Yielded {
                resume_ip: self.process.ip,
            });
        }

        {
            if self.process.resident_receive_candidate.is_some() {
                return Err(ResidentReceiveFailure::StaleCandidate.into());
            }
            let Some(ctx) = self.proc_ctx.as_mut() else {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
                return Ok(DispatchStep::Continue);
            };
            drain_signals(ctx)?;
            let destination = match self.process.reserve_operand_destination(*dst) {
                Ok(destination) => destination,
                Err(_) => {
                    return Err(InterpError::ResidentReceiveService {
                        resume_ip: self.process.ip,
                        allocation_retry: true,
                    });
                }
            };
            let target = self.process.prepared_operand_destination_slot(destination);
            let candidate = ctx
                .resident_ops
                .install_exact_current_receive_candidate(target)
                .map_err(|_| ResidentReceiveFailure::MailboxChanged)?;
            dreamvm_process::observe_selective_receive_scan!(
                &mut ctx.resident_ops,
                candidate.is_some()
            );
            if let Some(candidate) = candidate {
                self.process.resident_receive_candidate = Some(ResidentReceiveCandidateHolder {
                    candidate,
                    selection_ip: self.process.ip,
                });
                self.process.ip += 1;
            } else if *fail == Label::NO_FAIL {
                return Err(InterpError::GuardFailedNoBranch);
            } else {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
            }
            Ok(DispatchStep::Continue)
        }
    }

    /// loop_rec_end {start} -- advance mailbox past current; retry
    /// Opcode helper for [`Instruction::LoopRecEnd`].
    fn op_loop_rec_end(
        &mut self,
        start: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let holder = self
                .process
                .resident_receive_candidate
                .as_ref()
                .ok_or(ResidentReceiveFailure::StaleCandidate)?;
            let Some(ctx) = self.proc_ctx.as_mut() else {
                return Err(ResidentReceiveFailure::StaleCandidate.into());
            };
            ctx.resident_ops
                .advance_exact_current_receive_candidate(&holder.candidate)
                .map_err(|_| ResidentReceiveFailure::MailboxChanged)?;
            self.process.resident_receive_candidate = None;
            self.process.charge_reductions(1);
            self.process.ip = resolve_label(&self.cur_module, *start)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// remove_message -- remove the current message from the mailbox
    /// Opcode helper for [`Instruction::RemoveMessage`].
    fn op_remove_message(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let holder = self
            .process
            .resident_receive_candidate
            .as_ref()
            .ok_or(ResidentReceiveFailure::StaleCandidate)?;
        let request = ResidentReceiveRemovalRequest {
            generation: holder.candidate.generation(),
            selection_ip: holder.selection_ip,
            resume_ip: self.process.ip,
            _thread_bound: core::marker::PhantomData,
        };
        // Qualification precedes the irreversible mailbox removal. Both the
        // candidate and its instruction remain under this Dispatcher loan.
        self.process
            .ip
            .checked_add(1)
            .ok_or(ResidentReceiveFailure::StaleCandidate)?;
        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            let removed = ctx
                .resident_ops
                .try_remove_tokenless_current_receive(&holder.candidate);
            if removed {
                self.process.finish_resident_receive_removal(request);
                if let Some(term_ctx) = ctx.term_context {
                    let observation = term_ctx.observation();
                    if ctx.resident_ops.is_gc_desired(
                        &self.process.pid,
                        &observation,
                        self.process.stack_words,
                    ) {
                        self.process.bump_leave_reductions(5);
                    }
                }
                return Ok(DispatchStep::Continue);
            }
        }
        Err(InterpError::ResidentReceiveRemovalRequested { request })
    }

    fn op_wait(
        &mut self,
        start: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if let Some(ctx) = self.proc_ctx.as_mut() {
            drain_signals(ctx)?;
        }
        let resume_ip = resolve_label(&self.cur_module, *start)?;
        // Save self.cur_module so the self.process resumes in the correct module
        // if it was parked inside a cross-module callee.
        self.save_dispatch_module();
        Ok(DispatchStep::Wait { resume_ip })
    }

    /// Return true when a receive start label leads to a `LoopRec` scanner.
    ///
    /// A receive with no clauses, such as `receive after T -> ... end`, points
    /// the wait start label back at marker opcodes immediately before
    /// `WaitTimeout`, not at a `LoopRec`. In that shape a pending mailbox
    /// message cannot match anything, so `WaitTimeout` must keep parking rather
    /// than jumping back to the start label forever.
    fn receive_start_scans_mailbox(&self, start: Label) -> Result<bool, InterpError> {
        let mut ip = resolve_label(&self.cur_module, start)?;
        loop {
            let Some(instr) = self.cur_module.instructions.get(ip) else {
                return Err(InterpError::InstructionPointerOutOfRange {
                    ip,
                    module: self
                        .cur_module
                        .atom(self.cur_module.name)
                        .atom()
                        .as_str()
                        .to_owned(),
                });
            };
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::DebugLine { .. } => ip += 1,
                Instruction::LoopRec { .. } => return Ok(true),
                _ => return Ok(false),
            }
        }
    }

    /// case_end {src} -- raise error:{case_clause, Src}.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab case_end/1.
    /// Semantics: c_p->fvalue = Src; c_p->freason = EXC_CASE_CLAUSE;
    ///            goto find_func_info;
    /// Opcode helper for [`Instruction::CaseEnd`].
    fn op_case_end(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        Err(self
            .process
            .request_tagged_operand_error_materialization(
                src,
                self.cur_module.owner().dispatch_borrow(),
                "case_clause",
            )
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
    }

    /// wait_timeout {start, timeout} -- block until message or timeout.
    ///
    /// Mirrors OTP `wait.src`/`wait.int` + `wait.execute`
    /// (`emu/msg_instrs.tab:317-385`):
    ///   - a message is already present  -> jump to `start` (LoopRec) and
    ///     retry the match (no parking);
    ///   - timeout `infinity`            -> set F_TIMO, park forever (same
    ///     as `wait`): WaitingForMessage;
    ///   - timeout `0`                   -> fall through immediately to the
    ///     `timeout` opcode (`$NEXT0()`), running the `after` clause now;
    ///   - timeout `N > 0`               -> arm a receive-after timer and
    ///     park: WaitingForTimeout. The scheduler resumes at `start` on a
    ///     message or at the `timeout` opcode (ip+1) on expiry;
    ///   - any other value (negative, non-integer, too large) ->
    ///     error:timeout_value (EXC_TIMEOUT_VALUE).
    ///
    /// The interpreter does not read the clock (it has no `dreamvm-timer`
    /// dep); it returns the *relative* timeout and lets the scheduler --
    /// which already calls `now_ms()` each slot -- compute the absolute
    /// deadline. The `timeout` opcode sits at ip+1 (the compiler always
    /// emits it immediately after `wait_timeout`).
    /// Opcode helper for [`Instruction::WaitTimeout`].
    fn op_wait_timeout(
        &mut self,
        start: &Label,
        timeout: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        let start_scans_mailbox = self.receive_start_scans_mailbox(*start)?;
        if let Some(ctx) = self.proc_ctx.as_mut() {
            drain_signals(ctx)?;
        }

        let has_msg = start_scans_mailbox
            && self
                .proc_ctx
                .as_ref()
                .is_some_and(|ctx| ctx.resident_ops.exact_current_has_unscanned_message());

        if has_msg {
            // A message is waiting: retry the receive match at LoopRec.
            self.process.ip = resolve_label(&self.cur_module, *start)?;
        } else {
            // OTP checks F_INSLPQUEUE/F_TIMO before reading the operand.
            // An accepted receive has already discarded its X arguments,
            // including a runtime infinity or finite timeout held there.
            let timeout_started = self
                .proc_ctx
                .as_ref()
                .is_some_and(|ctx| ctx.resident_ops.receive_timeout_started(&self.process.pid));
            if timeout_started {
                let resume_ip = resolve_label(&self.cur_module, *start)?;
                self.save_dispatch_module();
                return Ok(DispatchStep::Wait { resume_ip });
            }
            // Classify the timeout operand.

            let timeout_ms: Option<u64> = {
                let terms = self
                    .proc_ctx
                    .as_ref()
                    .and_then(|ctx| ctx.term_context)
                    .ok_or(InterpError::MissingLexicalTermLender)?;
                let classified = with_lexical_operand(
                    timeout,
                    self.process,
                    self.cur_module.activated_module(),
                    terms,
                    |term| {
                        if term
                            .atom_name_is("infinity")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            return Ok(Ok(None));
                        }
                        let value = term
                            .as_small()
                            .map_err(|_| InterpError::MalformedLexicalOperand)?;
                        match value {
                            Some(value)
                                if (0..=dreamvm_ir::MAX_RECEIVE_TIMEOUT_MS as i64)
                                    .contains(&value) =>
                            {
                                Ok(Ok(Some(value as u64)))
                            }
                            _ => Ok(Err(())),
                        }
                    },
                )?;
                match classified {
                    Ok(timeout_ms) => timeout_ms,
                    Err(()) => {
                        if let Some(ctx) = self.proc_ctx.as_mut() {
                            let caller = &self.process.pid;
                            ctx.resident_ops.reset_receive_save(caller);
                        }
                        return Err(self
                            .process
                            .request_error_atom_materialization("timeout_value")
                            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                    }
                }
            };

            let resume_ip = resolve_label(&self.cur_module, *start)?;
            if timeout_ms != Some(0)
                && let Some(ctx) = self.proc_ctx.as_mut()
            {
                ctx.resident_ops
                    .mark_receive_timeout_started(&self.process.pid);
            }
            match timeout_ms {
                // infinity: park forever, no timer (identical to `wait`).
                None => {
                    // Preserve the exact active owner for cross-module resume.
                    self.save_dispatch_module();
                    return Ok(DispatchStep::Wait { resume_ip });
                }
                // Zero: do not park; run the `after` clause immediately by
                // falling through to the `timeout` opcode at ip+1.
                Some(0) => {
                    self.process.ip += 1;
                }
                // Positive: the scheduler arms the original finite timer.
                // Further unmatched wakes use the accepted flag above.
                Some(ms) => {
                    self.save_dispatch_module();
                    return Ok(DispatchStep::WaitTimeout {
                        resume_ip,
                        timeout_ip: self.process.ip + 1,
                        timeout_ms: ms,
                    });
                }
            }
        }
        Ok(DispatchStep::Continue)
    }

    /// timeout -- receive-timeout expiry marker.
    ///
    /// Resets the mailbox save pointer to the head so the next receive
    /// rescans the whole queue. The scheduler's timer delivery is
    /// responsible for resuming at the instruction *after* the
    /// wait_timeout block, which is where `timeout` sits.
    ///
    /// OTP source: erts/emulator/beam/emu/msg_instrs.tab timeout/0 --
    /// `timeout()` calls `erts_msgq_set_save_first(c_p)` ("Reset the
    /// save pointer so that the next receive statement will examine the
    /// first message first").
    /// Opcode helper for [`Instruction::Timeout`].
    fn op_timeout(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if let Some(ctx) = self.proc_ctx.as_mut() {
            let caller_erl_pid = &self.process.pid;
            ctx.resident_ops.finish_receive_timeout(caller_erl_pid);
            ctx.resident_ops
                .record_saved_call(caller_erl_pid, dreamvm_process::SavedCallEvent::Timeout);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// catch {y, fail} -- push a catch frame.
    ///
    /// Pushes a CatchFrame onto self.process.catch_stack. The handler label
    /// `fail` is also stored in Y[y] (as a u32 integer literal) matching
    /// OTP's c_p->catches++ and Y = Fail semantics.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab catch/2.
    /// Semantics: c_p->catches++; $Y = $Fail;
    /// Opcode helper for [`Instruction::Catch`].
    fn op_catch(
        &mut self,
        y: &u16,
        fail: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_idx = *y as usize;
        let stack_depth = self.process.call_stack.len() as u32;
        // Record y_top (the watermark), not y_stack.len(), so raise_exception
        // restores the logical depth rather than the physical buffer length.
        let y_stack_depth = self.process.y_top as u32;
        self.process.push_catch_frame(
            dreamvm_error::CatchFrame {
                label: fail.0,
                stack_depth,
                y_stack_depth,
                stack_words: self.process.stack_words as u32,
                heap_top: 0, // GC heap tracking deferred to dreamvm-gc.
            },
            self.cur_module.owner().catch_owner(),
            *y,
        );
        // Store the label number in Y[y] as a sentinel (matches OTP's
        // "Y = Fail" which stores the handler address in the stack slot).
        let y_top = self.process.y_top;
        if y_idx < y_top {
            {
                // The scalar catch stack is the selected handler authority.
                // Keep the corresponding Y root owner-valid without creating
                // an interpreter-side term constructor.
                self.process.y_stack[y_top - 1 - y_idx] = self.process.nil_word;
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// catch_end {y} -- pop the catch frame; handle exception if present.
    ///
    /// If X[0] is NON_VALUE (exception unwound to this handler):
    ///   - throw class: X[0] = X[1] (the thrown value)
    ///   - error class: X[0] = {'EXIT', {X[1], X[2]}} (reason + stacktrace)
    ///   - exit  class: X[0] = {'EXIT', X[1]} (bare reason)
    ///
    /// If X[0] is a normal value (no exception), just pop the frame.
    ///
    /// OTP source: erts/emulator/beam/jit/x86/instr_common.cpp
    /// `emit_catch_end_shared`: throw -> x0 = x1; error ->
    /// ARG2 = add_stacktrace(c_p, x1, x2), then fall through to
    /// build TUPLE2(am_EXIT, ARG2); exit -> skip add_stacktrace so
    /// ARG2 = x1, build TUPLE2(am_EXIT, x1). `add_stacktrace`
    /// (beam_common.c:730) = TUPLE2(Value, Where) = {Reason, Stack}.
    /// X[2] already holds the symbolic stacktrace, set by
    /// raise_exception (mirrors reg[2] = c_p->ftrace, beam_common.c:543).
    /// Opcode helper for [`Instruction::CatchEnd`].
    fn op_catch_end(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if self.process.caught_exception_pending && self.process.caught_catch_value.is_none() {
            return Err(InterpError::ResidentExceptionUnwindFailed(
                ResidentExceptionUnwindFailure::ResultProjection,
            ));
        }
        // Pop both the catch frame and its module snapshot.
        self.process.pop_catch_frame();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = self.process.nil_value();
        }
        // Check if we are on the exception path (X[0] == NON_VALUE).

        if self.process.caught_exception_pending {
            let value = self
                .process
                .caught_catch_value
                .take()
                .ok_or(ResidentExceptionUnwindFailure::ResultProjection)
                .map_err(InterpError::ResidentExceptionUnwindFailed)?;
            self.process.x_regs[0] = value;
            self.process.caught_exception_pending = false;
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try {y, fail} -- push a try frame (same mechanism as catch).
    ///
    /// On exception, the dispatcher unwinds to this frame and sets up
    /// X[0..=3] with class/reason/stacktrace/class_atom before jumping
    /// to `fail`. The `try_case` handler then reads X[3] -> X[0].
    ///
    /// OTP source: `try` is the same instruction as `catch` at bytecode
    /// level in OTP -- same increment of c_p->catches, same Y storage.
    /// OTP source: erts/emulator/beam/emu/instrs.tab catch/2.
    /// Opcode helper for [`Instruction::Try`].
    fn op_try(
        &mut self,
        y: &u16,
        fail: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_idx = *y as usize;
        let stack_depth = self.process.call_stack.len() as u32;
        // Record y_top (the watermark), not y_stack.len().
        let y_stack_depth = self.process.y_top as u32;
        self.process.push_catch_frame(
            dreamvm_error::CatchFrame {
                label: fail.0,
                stack_depth,
                y_stack_depth,
                stack_words: self.process.stack_words as u32,
                heap_top: 0,
            },
            self.cur_module.owner().catch_owner(),
            *y,
        );
        let y_top = self.process.y_top;
        if y_idx < y_top {
            {
                self.process.y_stack[y_top - 1 - y_idx] = self.process.nil_word;
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try_case {y} -- enter try exception handler; X[0] = X[3] (class).
    ///
    /// Pops the try frame. X[0] was NON_VALUE (set during unwinding);
    /// try_case moves the class atom from X[3] to X[0] so the handler
    /// body sees: X[0]=class, X[1]=reason, X[2]=stacktrace.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab try_case/1.
    /// Semantics: $try_end($Y); ASSERT(is_non_value(x(0))); x(0) = x(3);
    /// Opcode helper for [`Instruction::TryCase`].
    fn op_try_case(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Pop both the try frame and its module snapshot.
        self.process.pop_catch_frame();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = self.process.nil_value();
        }
        // `try_case` is normally reached only through exception unwinding,
        // which sets X[0] to NON_VALUE; OTP guards this with
        // `ASSERT(is_non_value(x(0)))` (debug-only). It is NOT an absolute
        // invariant, though: OTP's own compiler can lay out a `try` whose
        // protected expression is statically inferred to be `no_return` (e.g.
        // `try spawn({mymod, worker}) of ...`, where the type analysis folds
        // the success continuation -- the `try_end` + success-body + jump-past
        // -- away, leaving `call_ext` falling straight into `try_case`). When
        // that inference is wrong at runtime and the call RETURNS normally,
        // BEAM reaches `try_case` with a live X[0] (the call's result). OTP's
        // RELEASE emulator tolerates this -- the ASSERT compiles out and it
        // simply runs `x(0) = x(3)` -- so the VM does not crash; the process
        // continues into the (now misfed) handler. Match that: degrade
        // gracefully rather than panic. A host panic on user bytecode that
        // OTP's own compiler emits would violate the resilience discipline (a
        // crashing VM is worse than a quietly-misbehaving process), so this
        // path must never abort. See `op_try_case` in
        // `erts/emulator/beam/emu/instrs.tab` (the ASSERT is debug-only;
        // release is `try_end; x(0) = x(3);`).
        //
        // Move class atom from X[3] to X[0]. OTP try_case: x(0) = x(3);
        self.process.x_regs[0] = self.process.x_regs[3];

        {
            self.process.caught_catch_value.take();
            self.process.caught_exception_pending = false;
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// try_end {y} -- pop the try frame on normal (no-exception) exit.
    ///
    /// Decrements c_p->catches and blanks the Y slot. In DREAM, pops
    /// the catch_stack entry.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab try_end/1.
    /// Semantics: c_p->catches--; make_blank($Y);
    /// Opcode helper for [`Instruction::TryEnd`].
    fn op_try_end(&mut self, y: &u16, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.pop_catch_frame();
        let y_idx = *y as usize;
        let y_top = self.process.y_top;
        if y_idx < y_top {
            self.process.y_stack[y_top - 1 - y_idx] = self.process.nil_value();
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// raise/2 -- re-raise the in-flight exception (`{bif,raise,...,[Trace,Value]}`).
    ///
    /// Opcode 108 (`i_raise`). The compiler emits this at the unhandled
    /// re-raise point of a `try ... catch ... end` / `try ... after ... end`
    /// block. `erlang:raise/3` does NOT lower to this opcode -- it lowers to
    /// `raw_raise` (opcode 161, `op_raw_raise`), which reads the class from a
    /// live X[0] operand. This handler is therefore exclusively the
    /// compiler-internal re-raise.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab `i_raise` (line 1236):
    /// ```c
    /// raise_trace = x(2); raise_value = x(1);
    /// c_p->fvalue = raise_value; c_p->ftrace = raise_trace;
    /// erts_sanitize_freason(c_p, raise_trace);
    /// ```
    /// The class is NOT an operand: `erts_sanitize_freason`
    /// (`beam_common.c:1089`) recovers it from the freason embedded in the
    /// in-flight exception's saved trace, falling back to `error` if absent.
    ///
    /// DREAM's materialised stacktrace (X[2] / `caught_stacktrace`) is a plain
    /// `[{M,F,A,Loc}]` list with no embedded freason, so the class is read
    /// from `caught_class` (recorded at the same unwind that populated X[2]),
    /// mirroring `c_p->freason`. Reading X[0] would be wrong: an `after` block
    /// runs between `try_case` and this re-raise and routinely clobbers X[0]
    /// (it is a scratch register for the `after` body), which previously
    /// mis-classified `exit`/`throw` re-raises as `error` (corrupting e.g.
    /// `gen_server`'s `{stop, normal, ...}` exit into `{normal, Stacktrace}`).
    ///
    /// Opcode helper for [`Instruction::Raise`].
    fn op_raise(
        &mut self,
        trace: &Operand,
        reason: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let read = |operand: &Operand| -> Result<ProcessWord, InterpError> {
                match operand {
                    Operand::Register(Register::X(index)) => {
                        let register = Register::X(*index);
                        let index = usize::from(*index);
                        if index >= X_REG_COUNT {
                            return Err(InterpError::RegisterOutOfBounds { reg: register });
                        }
                        Ok(self
                            .process
                            .x_regs
                            .get(index)
                            .copied()
                            .unwrap_or(self.process.nil_word))
                    }
                    Operand::Register(Register::Y(index)) => {
                        let register = Register::Y(*index);
                        let index = usize::from(*index);
                        if index >= self.process.y_top {
                            return Err(InterpError::RegisterOutOfBounds { reg: register });
                        }
                        Ok(self.process.y_stack[self.process.y_top - 1 - index])
                    }
                    Operand::Literal(_) => Err(InterpError::ResidentExceptionUnwindFailed(
                        ResidentExceptionUnwindFailure::BuildPlan,
                    )),
                }
            };
            let reason = read(reason)?;
            let trace = read(trace)?;
            let metadata = ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(
                self.process.caught_class,
            );
            let mut roles =
                [self.process.nil_word; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
            roles[0] = reason;
            roles[1] = trace;
            let exception = metadata.finish_installed(roles, self.process.nil_word);
            self.process.install_resident_exception(exception);
            Err(InterpError::ResidentExceptionReady)
        }
    }

    /// make_fun3 {lambda, dst, env_list} -- allocate a closure.
    ///
    /// Reads env operands from the instruction, builds a FunClosure,
    /// and stores it in `dst`. No call frame is pushed; this is a
    /// heap allocation, not a call.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_make_fun3.
    /// Semantics: allocate ErlFunThing; fill env slots.
    /// Opcode helper for [`Instruction::MakeFun3`].
    #[allow(clippy::too_many_arguments)]
    fn op_make_fun3(
        &mut self,
        mod_idx: &ModuleAtomIndex,
        fun_idx: &ModuleAtomIndex,
        arity: &u32,
        fun_label: &u32,
        num_free: &u32,
        dst: &Register,
        env: &[Operand],
        index: &u32,
        old_index: &i32,
        old_uniq: &u32,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            let environment_len =
                usize::try_from(*num_free).map_err(|_| InterpError::UnsupportedInstruction {
                    opcode: 0,
                    name: "make_fun3 environment length",
                })?;
            if environment_len != env.len() || *arity > u32::from(u8::MAX) {
                return Err(InterpError::MalformedLexicalOperand);
            }
            if self.process.gates.resident_stateless_bif().is_some() {
                // The original holder already retains the qualified FunT answer.
                // Replay validates that same owner and request before consuming
                // its terminal; it does not reconstruct creation metadata.
                return match self.process.validate_resident_stateless_bif_replay(
                    ResidentBifTarget::MakeFun3,
                    ResidentStatelessBifSite::Bif,
                    *dst,
                    Label::NO_FAIL,
                    false,
                    &module.shared(),
                    env.len(),
                ) {
                    Ok(()) => self.finish_resident_stateless_bif_replay(),
                    Err(error) => Err(error),
                };
            }
            let new_uniq = match module.metadata.source_identity {
                dreamvm_loader::BeamSourceIdentity::RawBeam(_) => Some(module.metadata.md5),
                dreamvm_loader::BeamSourceIdentity::Synthetic => None,
            };
            let answer = ResidentMakeFun3Answer {
                module: module.atom(*mod_idx).atom().clone(),
                function: module.atom(*fun_idx).atom().clone(),
                creator: self.process.pid.fun_creator_anchor(),
                arity: *arity,
                fun_label: *fun_label,
                index: *index,
                old_index: *old_index,
                old_uniq: *old_uniq,
                new_uniq,
                environment_len,
            };
            match self
                .process
                .prepare_resident_make_fun3(*dst, module.shared(), env, answer)
            {
                Ok(()) => self.finish_resident_stateless_bif_replay(),
                Err(error) => Err(error),
            }
        }
    }

    /// Classify one call-fun source without letting its owner-relative word
    /// escape, then park the existing resident exception transaction when the
    /// opcode must raise before dispatch.
    fn selected_call_fun_exception(
        &mut self,
        fun_register: Register,
        argument_count: usize,
    ) -> Result<Option<InterpError>, InterpError> {
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let callable_arity = with_lexical_operand(
            &Operand::Register(fun_register),
            self.process,
            self.cur_module.activated_module(),
            terms,
            |term| {
                term.callable_arity()
                    .map_err(|_| InterpError::MalformedLexicalOperand)
            },
        )?;
        let kind = match callable_arity {
            None => ResidentCallFunExceptionKind::BadFun,
            Some(arity) if usize::try_from(arity).ok() != Some(argument_count) => {
                ResidentCallFunExceptionKind::BadArity
            }
            Some(_) => return Ok(None),
        };
        let retained_fun_register = match fun_register {
            Register::X(index) if usize::from(index) >= self.process.x_regs.len() => None,
            register => Some(register),
        };
        let request = self
            .process
            .request_call_fun_exception_materialization(argument_count, retained_fun_register, kind)
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed);
        Ok(Some(request))
    }

    /// call_fun {arity} -- invoke the fun in X[arity] with X[0..arity-1].
    ///
    /// X[arity] must be a Repr::Fun. On entry to the closure body,
    /// X[0..arity-1] are the arguments; X[arity..arity+num_free] are the
    /// captured env values (bound by this dispatch arm before jumping).
    ///
    /// Raises error:badfun if X[arity] is not a fun.
    /// Raises error:badarity if the fun's arity doesn't match.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun.
    /// OTP call_fun semantics: beam_common.c:1650-1706.
    /// Opcode helper for [`Instruction::CallFun`].
    fn op_call_fun(
        &mut self,
        arity: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let fun_index =
                u16::try_from(*arity).map_err(|_| InterpError::UnsupportedInstruction {
                    opcode: 0,
                    name: "call_fun register coordinate",
                })?;
            self.dispatch_selected_call_fun(
                Register::X(fun_index),
                *arity,
                "CallFun",
                DispatchSite::CallFun,
                None,
            )
        }
        // Read the fun slot via `read_x`: a never-written valid index (>= the
        // grown bank, < X_REG_COUNT) yields nil rather than panicking on a raw
        // index -- the eager-1024 read contract, preserved after the right-size.
    }

    /// Opcode helper for [`Instruction::CallFunLast`] -- the tail-call form of
    /// `call_fun` (the C BEAM `i_call_fun_last`, fused from
    /// `call_fun | deallocate D | return`). Deallocates `dealloc` Y-slots and
    /// dispatches the fun in tail position so the call grows no stack frame and
    /// leaves no caller frame in the callee's stacktrace.
    fn op_call_fun_last(
        &mut self,
        arity: &u32,
        dealloc: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let fun_index =
                u16::try_from(*arity).map_err(|_| InterpError::UnsupportedInstruction {
                    opcode: 0,
                    name: "call_fun_last register coordinate",
                })?;
            self.dispatch_selected_call_fun(
                Register::X(fun_index),
                *arity,
                "CallFunLast",
                DispatchSite::CallFunLast,
                Some(*dealloc),
            )
        }
    }

    /// Shared dispatch body for `CallFun` and `CallFun2`. Both opcodes
    /// resolve to "invoke this closure with N args from X[0..N]"; they
    /// differ only in how the closure-Term is obtained (X register slot
    /// vs annotated register operand) and in the trace/autoload label
    /// string. Factor the body here so the closure-resolution rules
    /// (badfun, badarity, env binding, external fun
    /// BIF/process-bif/module-table precedence, regular-closure
    /// cross-module dispatch, autoload-on-miss) live in exactly one
    /// place.
    ///
    /// Both labels trace: the old `trace: bool` flag preserved a
    /// historical accident (only `op_call_fun` ever emitted dispatch
    /// events), which made `CallFun2` dispatches -- the opcode modern
    /// OTP/Elixir compilers emit for fun calls -- invisible in a
    /// `dreamvm_interp=trace` run.
    fn dispatch_selected_call_fun(
        &mut self,
        fun_register: Register,
        arity: u32,
        label: &'static str,
        site: DispatchSite,
        dealloc: Option<u16>,
    ) -> Result<DispatchStep, InterpError> {
        let arity_usize = arity as usize;
        let fun_word = match fun_register {
            Register::X(index) => {
                let index = usize::from(index);
                if let Some(word) = self.process.x_regs.get(index) {
                    *word
                } else if index < X_REG_COUNT {
                    self.process.nil_word
                } else {
                    return Err(InterpError::RegisterOutOfBounds { reg: fun_register });
                }
            }
            Register::Y(index) => {
                let index = usize::from(index);
                if index >= self.process.y_top {
                    return Err(InterpError::RegisterOutOfBounds { reg: fun_register });
                }
                self.process.y_stack[self.process.y_top - 1 - index]
            }
        };
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        let mut qualified = None;
        terms
            .with_term_ref(fun_word, &mut |term| {
                qualified = Some(term.callable_arity().and_then(|callable_arity| {
                    if callable_arity.and_then(|arity| usize::try_from(arity).ok())
                        == Some(arity_usize)
                    {
                        term.fun_metadata()
                            .map(|metadata| (callable_arity, metadata))
                    } else {
                        Ok((callable_arity, None))
                    }
                }));
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)?;
        let (callable_arity, metadata) = qualified
            .expect("one qualified fun source invokes its lexical reader")
            .map_err(|_| InterpError::MalformedLexicalOperand)?;
        let exception = match callable_arity {
            None => Some(ResidentCallFunExceptionKind::BadFun),
            Some(arity) if usize::try_from(arity).ok() != Some(arity_usize) => {
                Some(ResidentCallFunExceptionKind::BadArity)
            }
            Some(_) => None,
        };
        if let Some(kind) = exception {
            let retained_fun_register = match fun_register {
                Register::X(index) if usize::from(index) >= self.process.x_regs.len() => None,
                register => Some(register),
            };
            return Err(self
                .process
                .request_call_fun_exception_materialization(
                    arity_usize,
                    retained_fun_register,
                    kind,
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }
        let metadata = metadata.ok_or(InterpError::MalformedLexicalOperand)?;
        self.dispatch_selected_call_fun_with_metadata(
            (fun_register, fun_word),
            arity,
            label,
            site,
            dealloc,
            metadata.into(),
        )
    }

    /// Dispatch one callable from already qualified rootless metadata.
    ///
    /// Ordinary fun calls qualify arity and metadata in one source loan;
    /// selected apply retains its existing badfun and argument-list ordering.
    fn dispatch_selected_call_fun_with_metadata(
        &mut self,
        qualified_fun: (Register, ProcessWord),
        arity: u32,
        label: &'static str,
        site: DispatchSite,
        dealloc: Option<u16>,
        metadata: SelectedFunDispatchMetadata,
    ) -> Result<DispatchStep, InterpError> {
        let (fun_register, fun_word) = qualified_fun;
        let arity_usize = arity as usize;
        let terms = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.term_context)
            .ok_or(InterpError::MissingLexicalTermLender)?;
        if metadata.kind == dreamvm_term::FunKind::External {
            let module_name = metadata.module.atom().as_str();
            let function_name = metadata.function.atom().as_str();
            match self.dispatch_resolved_mfa(
                metadata.module.atom(),
                metadata.function.atom(),
                arity,
                site,
                None,
                None,
            ) {
                MfaDispatchOutcome::Handled(step) => return step,
                MfaDispatchOutcome::FallThrough => {}
            }

            let target_owner = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.code_server.as_deref())
                .and_then(|server| acquire_external_fun_generation(&metadata.module, Some(server)));
            let module_present = target_owner.is_some();
            let entry = target_owner.as_ref().and_then(|owner| {
                owner
                    .module()
                    .resolve_exported_function(metadata.function.atom(), arity)
            });
            if let (Some(entry_ip), Some(target_owner)) = (entry, target_owner) {
                trace_dispatch(
                    label,
                    module_name,
                    function_name,
                    arity,
                    DispatchOutcome::UserModule,
                );
                #[cfg(feature = "scoped-term-control-jit")]
                let native_caller = self.process.commit_native_external_caller(
                    self.cur_module.owner(),
                    self.process.ip,
                    site.is_tail(),
                );
                if site.is_tail() {
                    if let Some(words) = dealloc {
                        self.process.retire_atomic_tail_y_slots(words as usize);
                        self.process.y_top = self.process.y_top.saturating_sub(words as usize);
                        self.process
                            .shrink_stack_words((words as usize).saturating_add(1));
                    }
                    self.enter_tail_module(target_owner);
                } else {
                    let return_module = Some(self.cur_module.replace(target_owner));
                    self.process.push_return_frame(ReturnFrame {
                        return_ip: self.process.ip + 1,
                        return_module,
                        caller_y_top: self.process.y_top,
                        caller_stack_words: self.process.stack_words,
                        return_trace: None,

                        resident_ets_fold: None,
                        retained_y_ceiling: 0,
                        debugger_saved_x: None,
                        #[cfg(feature = "scoped-term-control-jit")]
                        native_caller,
                        #[cfg(not(feature = "scoped-term-control-jit"))]
                        native_caller: None,
                    });
                }
                self.process.ip = entry_ip;
                #[cfg(feature = "scoped-term-control-jit")]
                return self.finish_resolved_beam_entry(
                    arity,
                    entry_ip,
                    Some(if site.is_tail() {
                        NativeLocalCallKind::Only
                    } else {
                        NativeLocalCallKind::Call
                    }),
                );
                #[cfg(not(feature = "scoped-term-control-jit"))]
                return self.finish_resolved_beam_entry(arity, entry_ip, None);
            }

            let already_failed = self.process.autoload_already_failed(&metadata.module);
            if !module_present && self.proc_ctx.is_some() && !already_failed {
                return self.signal_autoload(
                    label,
                    metadata.module,
                    metadata.function,
                    arity,
                    true,
                    site.is_tail(),
                );
            }
            let dispatched_to_handler = match self.try_dispatch_error_handler(
                &metadata.module,
                &metadata.function,
                arity,
                site.is_tail(),
            )? {
                UndefinedFunctionHandlerDisposition::StockDefault => self
                    .try_dispatch_module_undefined_handler(
                        &metadata.module,
                        &metadata.function,
                        arity,
                        site.is_tail(),
                    )?,
                UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
            };
            if dispatched_to_handler {
                if let Some(words) = dealloc {
                    self.process.retire_atomic_tail_y_slots(words as usize);
                    self.process.y_top = self.process.y_top.saturating_sub(words as usize);
                    self.process
                        .shrink_stack_words((words as usize).saturating_add(1));
                }
                return Ok(DispatchStep::Continue);
            }
            trace_dispatch(
                label,
                module_name,
                function_name,
                arity,
                DispatchOutcome::Undef,
            );
            return Err(self
                .process
                .request_synthetic_undef_materialization(
                    metadata.module.atom().clone(),
                    metadata.function.atom().clone(),
                    arity_usize,
                    site.is_tail(),
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }

        let code_server = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.code_server.as_deref());
        let target_owner = match acquire_selected_local_fun_generation(&metadata, code_server) {
            LocalFunGeneration::Callable(owner) => owner,
            LocalFunGeneration::Pending(retry) => {
                self.process.park_direct_callable_admission(retry);
                self.save_dispatch_module();
                return Err(InterpError::CallablePurgePending {
                    resume_ip: self.process.ip,
                });
            }
            LocalFunGeneration::Unloaded => {
                return Err(self
                    .process
                    .request_call_fun_exception_materialization(
                        arity_usize,
                        Some(fun_register),
                        ResidentCallFunExceptionKind::BadFun,
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
            LocalFunGeneration::NoModule => {
                let autoload_possible = self.proc_ctx.is_some()
                    && !self.process.autoload_already_failed(&metadata.module)
                    && !self.is_self_pending_first_load_on_load(metadata.module.atom());
                if autoload_possible {
                    return self.signal_local_fun_autoload(
                        label,
                        metadata.module,
                        metadata.function,
                        arity,
                    );
                }
                return Err(self
                    .process
                    .request_call_fun_undef_materialization(
                        arity_usize,
                        fun_register,
                        site.is_tail(),
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
        };
        // NEW_FUN_EXT identifies a particular code generation. Resolve its
        // lambda only after the original callable admission chooses that
        // generation, including old code (OTP external.c's local fun entry).
        let Some(metadata) =
            resolve_selected_wire_local_fun(metadata, target_owner.activated_module())
        else {
            return Err(self
                .process
                .request_call_fun_exception_materialization(
                    arity_usize,
                    Some(fun_register),
                    ResidentCallFunExceptionKind::BadFun,
                )
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        };
        let target_borrow = target_owner.dispatch_borrow();
        let entry_ip = resolve_label(&target_borrow, Label(metadata.fun_label))?;
        let return_trace_mark =
            self.selected_call_trace_preflight(&target_borrow, entry_ip, site.is_tail())?;

        let env_top = arity_usize
            .checked_add(metadata.environment_len)
            .ok_or(InterpError::MalformedLexicalOperand)?;
        if env_top > 0 && !self.process.ensure_x(env_top - 1) {
            return Err(InterpError::RegisterOutOfBounds {
                reg: Register::X(u16::try_from(env_top - 1).unwrap_or(u16::MAX)),
            });
        }
        if !terms
            .project_fun_environment_into(fun_word, &mut self.process.x_regs[arity_usize..env_top])
            .map_err(|_| InterpError::MalformedLexicalOperand)?
        {
            return Err(InterpError::MalformedLexicalOperand);
        }

        if site.is_tail() {
            if let Some(words) = dealloc {
                self.process.retire_atomic_tail_y_slots(words as usize);
                self.process.y_top = self.process.y_top.saturating_sub(words as usize);
                self.process
                    .shrink_stack_words((words as usize).saturating_add(1));
            }
            self.enter_tail_module(target_owner);
            self.push_tail_trace_return_frame(return_trace_mark);
        } else {
            let return_module = Some(self.cur_module.replace(target_owner));
            self.process.push_return_frame(ReturnFrame {
                return_ip: self.process.ip + 1,
                return_module,
                caller_y_top: self.process.y_top,
                caller_stack_words: self.process.stack_words,
                return_trace: return_trace_mark,

                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        self.process.ip = entry_ip;
        self.finish_resolved_beam_entry(arity, entry_ip, None)
    }

    /// call_fun2 {tag, arity, fun_reg} -- call fun with static annotation.
    ///
    /// Identical to call_fun at the interpreted level. The `tag` operand
    /// carries a Lambda or Atom annotation for the JIT; DREAM ignores it.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun2.
    /// Opcode helper for [`Instruction::CallFun2`].
    fn op_call_fun2(
        &mut self,
        arity: &u32,
        fun_reg: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.dispatch_selected_call_fun(*fun_reg, *arity, "CallFun2", DispatchSite::CallFun, None)
    }

    /// Opcode helper for [`Instruction::CallFun2Last`] -- the tail-call form of
    /// `call_fun2` (the C BEAM `i_call_fun2_last`, fused from
    /// `call_fun2 | deallocate D | return`).
    fn op_call_fun2_last(
        &mut self,
        arity: &u32,
        fun_reg: &Register,
        dealloc: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.dispatch_selected_call_fun(
            *fun_reg,
            *arity,
            "CallFun2Last",
            DispatchSite::CallFunLast,
            Some(*dealloc),
        )
    }

    /// Insert the synthetic tail-trace return frame for a tail call whose
    /// callee-entry breakpoint armed `{return_trace}` / `return_to`.
    ///
    /// A tail call pushes no frame of its own, so the return event has nothing
    /// to hang off; OTP keeps the trace continuation on the stack instead
    /// (`erts/emulator/beam/beam_common.c`'s `return_trace` continuation
    /// pointer).
    ///
    /// Every tail-call site that can arm a mark goes through here: the local
    /// `op_call_only`, the cross-module `call_ext_only`, the `call_fun_last`
    /// family and `op_apply_last`. `caller_y_top` is the current watermark, but
    /// the sentinel path skips the y_top restore (re-returning through the real
    /// frame below restores it), so it is inert. `return_module` is set to the
    /// This synthetic frame owns no module. Tail-owner replacement skips the
    /// sentinel and stamps the real caller frame below it. When the
    /// `return_to` collapse leaves nothing to emit, no frame is pushed at all,
    /// which is what OTP does for such a tail call too.
    fn push_tail_trace_return_frame(&mut self, mark: Option<Box<ReturnTraceMark>>) {
        let Some(mut mark) = mark else {
            return;
        };
        // OTP `return_to` collapse across a stacked (cross-module) tail chain:
        // suppress a duplicate `return_to` when the chain already carries one,
        // and push no frame if nothing is left to emit.

        // A canonical BIF's surviving native origin owns its normal return
        // inside this tail caller. It must precede the outer caller's return.
        // Resolved BEAM entry consumes that origin before reaching this helper.
        if mark.native_bif_tail_origin().is_none() {
            for route in &mut mark.routes {
                if route.return_to
                    && Self::selected_tail_chain_has_return_to(
                        &self.process.call_stack,
                        route.session_id,
                    )
                {
                    route.return_to = false;
                }
            }
        }

        let keeps_exception_from = mark
            .routes
            .iter()
            .any(|route| route.exception && route.mark.is_some());

        {
            mark.return_to = mark.routes.iter().any(|route| route.return_to);
        }

        if !(mark.return_from
            || mark.return_to
            || keeps_exception_from
            || !mark.profile_returns.is_empty())
        {
            return;
        }
        self.process.push_return_frame(ReturnFrame {
            return_ip: TAIL_TRACE_RETURN_SENTINEL,
            return_module: None,
            caller_y_top: self.process.y_top,
            caller_stack_words: self.process.stack_words,
            return_trace: Some(mark),

            resident_ets_fold: None,
            retained_y_ceiling: 0,
            debugger_saved_x: None,
            native_caller: None,
        });
    }

    /// apply {arity} -- call M:F(args) where M=X[arity], F=X[arity+1].
    ///
    /// X[0..arity-1] are the arguments; X[arity]=Module atom;
    /// X[arity+1]=Function atom. Dispatches via the module's function
    /// table (intra-module) or raises error:badarg if M/F are not atoms
    /// or the function is not found in this module.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_apply.
    /// Semantics: M = reg(arity); F = reg(arity+1); call M:F(X[0..arity-1]).
    ///
    /// Dynamic targets resolve through the shared MFA funnel, then through the
    /// exact current CodeServer owner. A registry-free compatibility caller
    /// uses its exact running owner or immutable module-table snapshot.
    /// Opcode helper for [`Instruction::Apply`].
    fn op_apply(
        &mut self,
        arity: &u32,
        _module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let arity_usize = *arity as usize;

        let (mod_idx, fun_idx) = match self.project_selected_apply_target(arity_usize)? {
            Some(target) => target,
            None => {
                return Err(self
                    .process
                    .request_apply_badarg_materialization(arity_usize)
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
        };

        // BEAM-faithful precedence (Phase 0, task #71): a function
        // registered as a native BIF wins over an auto-loaded `.beam`
        // body. OTP `.beam` files compiled from C-BIF declarations
        // carry an `erlang:nif_error(undef)` stub body; executing that
        // stub would derail the boot. So check the BIF tables BEFORE
        // the module table. If the MFA is not a native BIF, fall
        // through to the user-module / auto-load path.
        //
        // OTP source: erts/emulator/beam/beam_common.c i_apply.
        let mod_name_str = mod_idx.atom().as_str();
        let fun_name_str = fun_idx.atom().as_str();

        // Route the resolved MFA through the shared dispatch choke-point.
        // For `Apply` the call args already sit in x_regs[0..arity] (M at
        // x[arity], F at x[arity+1]), exactly the layout the intercept chain +
        // BIF tail read, so no register splat is needed. On `FallThrough` run
        // the user-module / autoload tail below.
        match self.dispatch_resolved_mfa(
            mod_idx.atom(),
            fun_idx.atom(),
            *arity,
            DispatchSite::Apply,
            None,
            None,
        ) {
            MfaDispatchOutcome::Handled(step) => step,
            MfaDispatchOutcome::FallThrough => {
                let (code_server, module_table) = match self.proc_ctx.as_ref() {
                    Some(context) => (
                        context.code_server.as_deref(),
                        context
                            .module_table
                            .as_ref()
                            .or(self.process.module_table.as_ref()),
                    ),
                    None => (None, self.process.module_table.as_ref()),
                };
                match resolve_dynamic_mfa_target(
                    self.cur_module.owner(),
                    module_table,
                    code_server,
                    &mod_idx,
                    &fun_idx,
                    *arity,
                ) {
                    DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                        trace_dispatch(
                            "Apply",
                            mod_name_str,
                            fun_name_str,
                            *arity,
                            DispatchOutcome::UserModule,
                        );

                        let return_trace = None;
                        let caller = self.cur_module.replace(owner);
                        self.process.push_return_frame(ReturnFrame {
                            return_ip: self.process.ip + 1,
                            return_module: Some(caller),
                            caller_y_top: self.process.y_top,
                            caller_stack_words: self.process.stack_words,
                            return_trace,

                            resident_ets_fold: None,
                            retained_y_ceiling: 0,
                            debugger_saved_x: None,
                            native_caller: None,
                        });
                        self.process.ip = entry_ip;
                        self.finish_resolved_beam_entry(*arity, entry_ip, None)
                    }
                    DirectMfaTargetResolution::CurrentMissingExport { owner } => {
                        let dispatched = match self
                            .try_dispatch_error_handler(&mod_idx, &fun_idx, *arity, false)?
                        {
                            UndefinedFunctionHandlerDisposition::StockDefault => self
                                .try_dispatch_module_undefined_handler_with_entry(
                                    &mod_idx,
                                    &fun_idx,
                                    *arity,
                                    UndefinedFunctionEntryMode::Opcode { is_tail: false },
                                    Some(owner),
                                )?,
                            UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                            UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                        };
                        if dispatched {
                            return Ok(DispatchStep::Continue);
                        }
                        trace_dispatch(
                            "Apply",
                            mod_name_str,
                            fun_name_str,
                            *arity,
                            DispatchOutcome::Undef,
                        );

                        Err(self
                            .process
                            .request_synthetic_undef_materialization(
                                mod_idx.atom().clone(),
                                fun_idx.atom().clone(),
                                *arity as usize,
                                false,
                            )
                            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
                    }
                    DirectMfaTargetResolution::Absent => self.signal_autoload(
                        "Apply",
                        mod_idx,
                        fun_idx,
                        *arity,
                        code_server.is_some(),
                        false,
                    ),
                }
            }
        }
    }

    /// apply_last {arity, dealloc} -- tail-call M:F(args) then deallocate.
    ///
    /// Like apply but a tail call: deallocates `dealloc` Y-slots from the
    /// top of the stack before dispatching (no return frame pushed).
    ///
    /// BIF fallback: same as Apply -- when M is not a user module, try
    /// self.bif_table then process_bif_table. The "tail call" vs "call" distinction
    /// does not apply to BIFs (they return inline), so a BIF match here
    /// behaves identically to CallExt: store result in X[0] and advance IP.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_apply_last.
    /// Opcode helper for [`Instruction::ApplyLast`].
    fn op_apply_last(
        &mut self,
        arity: &u32,
        dealloc: &u16,
        _module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let arity_usize = *arity as usize;

        let (mod_idx, fun_idx) = match self.project_selected_apply_target(arity_usize)? {
            Some(target) => target,
            None => {
                return Err(self
                    .process
                    .request_apply_badarg_materialization(arity_usize)
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
        };

        let mod_name_str = mod_idx.atom().as_str();
        let fun_name_str = fun_idx.atom().as_str();
        // Route the resolved MFA through the shared dispatch choke-point
        // (tail-apply site). The call args already sit in x_regs[0..arity], so
        // no register splat is needed. The intercept / BIF tail arms run
        // `tail_return_step`, which restores `y_top` from the popped caller
        // frame -- subsuming this opcode's `dealloc` operand (the direct
        // `call_ext_last` lowers to a separate `Deallocate` then `CallExtOnly`
        // whose tail-return likewise overwrites `y_top`). On `FallThrough` run
        // the user-module / autoload tail, which owns the destructive dealloc.
        match self.dispatch_resolved_mfa(
            mod_idx.atom(),
            fun_idx.atom(),
            *arity,
            DispatchSite::ApplyLast,
            None,
            None,
        ) {
            MfaDispatchOutcome::Handled(step) => step,
            MfaDispatchOutcome::FallThrough => {
                // Resolve before mutating the tail frame. Only an exact callee
                // or handler entry commits the opcode's physical deallocation;
                // autoload retry and terminal unwind retain the original state.
                let (code_server, module_table) = match self.proc_ctx.as_ref() {
                    Some(context) => (
                        context.code_server.as_deref(),
                        context
                            .module_table
                            .as_ref()
                            .or(self.process.module_table.as_ref()),
                    ),
                    None => (None, self.process.module_table.as_ref()),
                };
                let can_autoload = code_server.is_some();
                let resolution = resolve_dynamic_mfa_target(
                    self.cur_module.owner(),
                    module_table,
                    code_server,
                    &mod_idx,
                    &fun_idx,
                    *arity,
                );
                let committed = match resolution {
                    DirectMfaTargetResolution::CurrentExport { owner, entry_ip } => {
                        trace_dispatch(
                            "ApplyLast",
                            mod_name_str,
                            fun_name_str,
                            *arity,
                            DispatchOutcome::UserModule,
                        );

                        let mark = None;
                        self.enter_tail_module(owner);
                        self.process.ip = entry_ip;
                        self.push_tail_trace_return_frame(mark);
                        true
                    }
                    DirectMfaTargetResolution::CurrentMissingExport { owner } => {
                        match self.try_dispatch_error_handler(&mod_idx, &fun_idx, *arity, true)? {
                            UndefinedFunctionHandlerDisposition::StockDefault => self
                                .try_dispatch_module_undefined_handler_with_entry(
                                    &mod_idx,
                                    &fun_idx,
                                    *arity,
                                    UndefinedFunctionEntryMode::Opcode { is_tail: true },
                                    Some(owner),
                                )?,
                            UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                            UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                        }
                    }
                    DirectMfaTargetResolution::Absent => {
                        match self.try_dispatch_error_handler(&mod_idx, &fun_idx, *arity, true)? {
                            UndefinedFunctionHandlerDisposition::CustomDispatched => true,
                            UndefinedFunctionHandlerDisposition::CustomMissingTerminal => false,
                            UndefinedFunctionHandlerDisposition::StockDefault => {
                                if can_autoload
                                    && !self.process.autoload_already_failed(&mod_idx)
                                    && !self.is_self_pending_first_load_on_load(mod_idx.atom())
                                {
                                    return self.signal_stock_autoload(
                                        "ApplyLast",
                                        mod_idx,
                                        fun_idx,
                                        *arity,
                                    );
                                }
                                false
                            }
                        }
                    }
                };
                if !committed {
                    trace_dispatch(
                        "ApplyLast",
                        mod_name_str,
                        fun_name_str,
                        *arity,
                        DispatchOutcome::Undef,
                    );

                    return Err(self
                        .process
                        .request_synthetic_undef_materialization(
                            mod_idx.atom().clone(),
                            fun_idx.atom().clone(),
                            *arity as usize,
                            true,
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }

                self.process.retire_atomic_tail_y_slots(*dealloc as usize);
                self.process.y_top = self.process.y_top.saturating_sub(*dealloc as usize);
                self.process
                    .shrink_stack_words((*dealloc as usize).saturating_add(1));
                self.finish_resolved_beam_entry(*arity, self.process.ip, None)
            }
        }
    }

    /// recv_marker_reserve {dst} -- reserve a receive marker slot.
    ///
    /// At v0.4 DREAM does not implement the selective-receive marker
    /// optimisation. OTP's `erts_msgq_recv_marker_insert` returns
    /// `am_undefined` when no marker is reserved (empty queue) and
    /// `am_new_uniq` when one is created; we always return `am_undefined`,
    /// which is the faithful "no marker" sentinel and matches what an
    /// observer would see. `recv_marker_bind`/`use`/`clear` gate on
    /// is_small/is_big/is_internal_ref, so an atom slot is inert there:
    /// identical effect to nil but BEAM-observable-correct.
    /// The receive loop via `loop_rec`/`wait` is unaffected.
    ///
    /// OTP source: erts/emulator/beam/emu/msg_instrs.tab
    /// recv_marker_reserve(Dst) { $Dst = erts_msgq_recv_marker_insert(c_p); }
    /// Opcode helper for [`Instruction::RecvMarkerReserve`].
    fn op_recv_marker_reserve(
        &mut self,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            self.process
                .write_process_word(*dst, self.process.nil_word)?;
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        };

        drain_signals(ctx)?;

        let token = ctx.resident_ops.reserve_exact_current_recv_marker();
        let word = if let Some(token) = token {
            dreamvm_term::execution_word_proof()
                .small(token)
                .expect("valid small for receive marker")
        } else {
            let terms = ctx
                .term_context
                .expect("selected receive-marker reserve retains term context");
            let undefined = ctx
                .atom_table
                .existing("undefined")
                .expect("the VM atom table retains the undefined atom");
            terms
                .atom_word(&undefined)
                .expect("the exact process term context retains admitted atoms")
        };
        self.process.write_process_word(*dst, word)?;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_bind {marker, reference} -- bind marker to reference.
    /// Opcode helper for [`Instruction::RecvMarkerBind`].
    fn op_recv_marker_bind(
        &mut self,
        marker: &Register,
        reference: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            let marker_word = self.process.resident_process_word(*marker)?;
            if let Ok(dreamvm_term::DecodedExecutionWord::Small(token)) =
                dreamvm_term::execution_word_proof().classify_public(marker_word)
            {
                let ref_word = self.process.resident_process_word(*reference)?;
                let ref_words = ctx
                    .term_context
                    .and_then(|terms| terms.owner_lexical_internal_ref_words(ref_word));
                ctx.resident_ops
                    .bind_exact_current_recv_marker(token, ref_words);
            }
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_clear {reference} -- release a receive marker.
    /// Opcode helper for [`Instruction::RecvMarkerClear`].
    fn op_recv_marker_clear(
        &mut self,
        reference: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            let word = self.process.resident_process_word(*reference)?;
            let (token, ref_words) =
                match dreamvm_term::execution_word_proof().classify_public(word) {
                    Ok(dreamvm_term::DecodedExecutionWord::Small(token)) => (Some(token), None),
                    _ => {
                        let ref_words = ctx
                            .term_context
                            .and_then(|terms| terms.owner_lexical_internal_ref_words(word));
                        (None, ref_words)
                    }
                };
            ctx.resident_ops
                .clear_exact_current_recv_marker(ref_words, token);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// recv_marker_use {reference} -- activate a reserved marker.
    /// Opcode helper for [`Instruction::RecvMarkerUse`].
    fn op_recv_marker_use(
        &mut self,
        reference: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if let Some(ctx) = self.proc_ctx.as_deref_mut() {
            drain_signals(ctx)?;
            let ref_word = self.process.resident_process_word(*reference)?;
            let ref_words = ctx
                .term_context
                .and_then(|terms| terms.owner_lexical_internal_ref_words(ref_word));
            ctx.resident_ops.use_exact_current_recv_marker(ref_words);
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// badmatch {src} -- raise error:{badmatch, Src}.
    /// OTP opcode 72.
    /// Opcode helper for [`Instruction::Badmatch`].
    fn op_badmatch(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        Err(self
            .process
            .request_tagged_operand_error_materialization(
                src,
                self.cur_module.owner().dispatch_borrow(),
                "badmatch",
            )
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
    }

    /// raw_raise -- re-raise exception from X[0]=class, X[1]=reason, X[2]=trace.
    /// OTP opcode 161.
    /// Opcode helper for [`Instruction::RawRaise`].
    fn op_raw_raise(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let ctx = self
                .proc_ctx
                .as_ref()
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let terms = ctx
                .term_context
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let class_word = self
                .process
                .x_regs
                .first()
                .copied()
                .unwrap_or(self.process.nil_word);
            let mut classification: Option<Result<Option<dreamvm_error::Class>, InterpError>> =
                None;
            terms
                .with_term_ref(class_word, &mut |class| {
                    classification = Some((|| {
                        if class
                            .atom_name_is("error")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            Ok(Some(dreamvm_error::Class::Error))
                        } else if class
                            .atom_name_is("exit")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            Ok(Some(dreamvm_error::Class::Exit))
                        } else if class
                            .atom_name_is("throw")
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            Ok(Some(dreamvm_error::Class::Throw))
                        } else {
                            Ok(None)
                        }
                    })());
                })
                .map_err(|_| InterpError::MalformedLexicalOperand)?;
            let class =
                classification.expect("an admitted raw_raise class invokes its lexical reader")?;
            let Some(class) = class else {
                let badarg = ctx
                    .atom_table
                    .by_name("badarg")
                    .ok_or(InterpError::MalformedLexicalOperand)?;
                let badarg = terms
                    .atom_word(&badarg)
                    .map_err(|_| InterpError::MalformedLexicalOperand)?;
                if !self.process.ensure_x(0) {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::X(0),
                    });
                }
                self.process.x_regs[0] = badarg;
                self.process.ip += 1;
                return Ok(DispatchStep::Continue);
            };
            let reason = self
                .process
                .x_regs
                .get(1)
                .copied()
                .unwrap_or(self.process.nil_word);
            let supplied_trace = self
                .process
                .x_regs
                .get(2)
                .copied()
                .unwrap_or(self.process.nil_word);
            let metadata =
                ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(class);
            let mut roles =
                [self.process.nil_word; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
            roles[0] = reason;
            roles[1] = supplied_trace;
            self.process.install_resident_exception(
                metadata.finish_installed(roles, self.process.nil_word),
            );
            Err(InterpError::ResidentExceptionReady)
        }
    }

    /// build_stacktrace -- materialise the raw stacktrace handle in X[0]
    /// into a proper `[{M, F, A, Loc}, ...]` list. OTP opcode 153.
    ///
    /// OTP semantics: `x(0) = build_stacktrace(c_p, x(0))`. The compiler
    /// emits a `move x(2) -> x(0)` (copying the raw handle the try_case
    /// delivered into X[2]) immediately before this opcode, so on entry
    /// X[0] is the handle.
    ///
    /// DREAM has no raw stacktrace handles -- the list is materialised
    /// eagerly at raise time by the selected stacktrace plan and stored in
    /// X[2] (and copied to X[0] by the same compiler-emitted move). The
    /// value in X[0] is therefore already the proper list this opcode
    /// would otherwise build; pass through unchanged.
    ///
    /// The previous v0.4 placeholder clobbered X[0] with `Nil`, which
    /// silently dropped every catch'd stacktrace -- the Phase 3 design
    /// pass surfaced this when the boot driver's `Class:Reason:Stack`
    /// catch reported `Stack = []` on every BIF crash even though
    /// the selected stacktrace plan had produced a populated list at raise.
    /// Opcode helper for [`Instruction::BuildStacktrace`].
    fn op_build_stacktrace(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// Opcode helper for [`Instruction::TryCaseEnd`].
    fn op_try_case_end(
        &mut self,
        src: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // raise error:{try_clause, Src}

        Err(self
            .process
            .request_tagged_operand_error_materialization(
                src,
                self.cur_module.owner().dispatch_borrow(),
                "try_clause",
            )
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
    }

    /// Opcode helper for [`Instruction::IfEnd`].
    fn op_if_end(&mut self, module: &DreamModule) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // raise error:if_clause

        Err(self
            .process
            .request_error_atom_materialization("if_clause")
            .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
    }
}

// ---------------------------------------------------------------------------
// run -- public convenience entry using LatencyPolicy
// ---------------------------------------------------------------------------

/// Run a process against a module until it returns normally or raises.
///
/// Uses [`LatencyPolicy`] (the BEAM-compatible default). For other policies,
/// construct a [`Dispatcher<P>`] directly.
///
/// Returns the value in `X[0]` at top-level `Return`, or an [`InterpError`]
/// if an uncaught exception propagates or an interpreter fault occurs.
///
/// `proc_ctx` carries call-scoped resident operations and the remaining
/// scheduler-owned services for process-aware BIFs. Pass `None` when process
/// BIFs are not needed.
///
/// # Errors
///
/// `Err(InterpError::Exception(exc))` when the function raises an
/// uncaught exception. `preemptible = false` means reduction exhaustion
/// cannot end the run early with `Yielded`, but a body that blocks on an
/// empty mailbox (`WaitingForMessage` and siblings) or otherwise needs the
/// scheduler still returns that signal variant: this convenience entry has
/// no scheduler to hand it to, so callers that may execute `receive`
/// should drive a [`Dispatcher<P>`] directly instead. The remaining
/// [`InterpError`] variants signal an interpreter or bytecode consistency
/// fault; see the enum's own docs, and [`Dispatcher::run`] for the full
/// variant breakdown this shares.
// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
pub fn run(
    process: &mut Process,
    module: &ActivatedExecutionModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_>>,
) -> Result<ProcessWord, InterpError> {
    // `preemptible = false`: the free `run` surface runs to completion with no
    // scheduler to yield into (v0.1 single-call semantics). The scheduler path
    // drives processes via `Dispatcher::run`, which is preemptible.
    dispatch_loop::<LatencyPolicy>(process, module, bif_table, proc_ctx, false)
}

// ---------------------------------------------------------------------------
// call_function -- convenience entry point
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// drain_signals -- shared signal-queue drain (A.15)
// ---------------------------------------------------------------------------

// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
fn drain_signals(ctx: &mut ProcessBifCtx<'_>) -> Result<(), InterpError> {
    if ctx.resident_ops.exact_current_has_pending_signal() {
        Err(InterpError::ResidentSignalServiceBoundary)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// dispatch_loop -- the generic hot path
// ---------------------------------------------------------------------------

/// The inner dispatch loop, monomorphized per `P: SchedulingPolicy`.
///
/// All policy-specific constants (`P::SLOT_BUDGET`, `P::ALLOW_PREEMPTION`,
/// `P::CostModel::cost`, `P::YieldStrategy::should_yield`) are compile-time
/// or inlined pure functions. The compiler sees one concrete type per
/// instantiation and generates code equivalent to a hand-written single-policy
/// loop.
///
/// `proc_ctx` carries call-scoped resident operations, scheduler-owned
/// services, and the process-aware BIF table.
/// When `Some`, the loop checks the `ProcessBifTable` as a fallback when
/// the main `BifTable` has no match for an MFA. When `None`, an unmatched
/// external call falls back to the module table stashed on the process, and
/// raises `error:undef` when that cannot serve it either.
///
/// Preemption: the top-level invocation (the one the scheduler
/// drives per slot) honours the reduction boundary; it yields and handles
/// signals when the budget is exhausted. Nested invocations (the recursive
/// call from [`ProcessImpl::apply_fun`] driving a higher-order BIF's fun
/// argument) pass `preemptible = false`: a BIF is not preempted mid-execution
/// in OTP either (the yield happens at the next bytecode boundary, after the
/// BIF returns), and `apply_fun` cannot resume a parked/yielded closure body --
/// it would surface a `Yielded`/`WaitingForMessage` as an interpreter fault.
/// So a long HO-BIF callback runs to completion within the slot, which is the
/// BEAM behaviour (a BIF may overrun the reduction boundary).
// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
fn dispatch_loop<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &ActivatedExecutionModule,
    bif_table: &dreamvm_bif_erlang::BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_>>,
    preemptible: bool,
) -> Result<ProcessWord, InterpError> {
    Dispatcher::new(process, module, bif_table, proc_ctx)
        .with_preemptible(preemptible)
        .run()
}

// ---------------------------------------------------------------------------
// eval_register -- read a Register (not Operand) by value
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// eval_operand
// ---------------------------------------------------------------------------

/// One selected nonescaping operand view from either the current process owner
/// or the exact activated module generation.
enum LexicalOperandRef<'term> {
    Resident(RegionSetTermRef<'term>),
    Activated(ActivatedModuleLiteralTermRef<'term>),
}

/// One selected semantic operand resolved from its original instruction
/// coordinate for the current bounded continuation.
enum LexicalSemanticOperand<'module> {
    Resident(ExecutionWord),
    Activated(ActivatedModuleOperandRef<'module>),
}

type LexicalExactImmediate = RegionSetExactImmediate;
type LexicalExactProbe = RegionSetExactProbe;

impl LexicalOperandRef<'_> {
    fn tuple_arity(&self) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.tuple_arity(),
            Self::Activated(term) => term.tuple_arity(),
        }
    }

    fn class(&self) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.class(),
            Self::Activated(term) => term.class(),
        }
    }

    fn is_tagged_tuple(
        &self,
        arity: usize,
        tag: &AtomIndex,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.is_tagged_tuple(arity, tag),
            Self::Activated(term) => term.is_tagged_tuple(arity, tag),
        }
    }

    fn as_small(&self) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => Ok(term.as_small()),
            Self::Activated(term) => term.as_small(),
        }
    }

    fn exact_f64(&self) -> Result<Option<f64>, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.exact_f64(),
            Self::Activated(term) => term.exact_f64(),
        }
    }

    fn fconv_f64(&self) -> Result<LexicalFconvF64, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.fconv_f64(),
            Self::Activated(term) => term.fconv_f64(),
        }
    }

    fn callable_arity(&self) -> Result<Option<u32>, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.callable_arity(),
            Self::Activated(term) => term.callable_arity(),
        }
    }

    fn function_arity_argument(
        &self,
    ) -> Result<LexicalFunctionArityArgument, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.function_arity_argument(),
            Self::Activated(term) => term.function_arity_argument(),
        }
    }

    fn atom_name_is(&self, expected: &str) -> Result<bool, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.atom_name_is(expected),
            Self::Activated(term) => term.atom_name_is(expected),
        }
    }
}

#[allow(
    clippy::result_large_err,
    reason = "lexical projection keeps the interpreter's canonical move-only error inline"
)]
fn selected_operand_small<P: SchedulingPolicy>(
    op: &Operand,
    process: &ProcessImpl<P>,
    module: &ActivatedExecutionModule,
    terms: &dreamvm_process::ProcessTermContext<'_>,
) -> Result<Option<i64>, InterpError> {
    if let Some(word) = resident_lexical_word(op, process)? {
        return terms
            .owner_lexical_small(word)
            .map_err(|_| InterpError::MalformedLexicalOperand);
    }
    let Operand::Literal(value) = op else {
        unreachable!("a register operand has an admitted resident word");
    };
    module
        .operand(value)
        .map_err(|_| InterpError::ForeignActivatedOperand)?
        .as_small()
        .map_err(|_| InterpError::MalformedLexicalOperand)
}

#[allow(
    clippy::result_large_err,
    reason = "lexical projection keeps the interpreter's canonical move-only error inline"
)]
fn selected_exact_probe<P: SchedulingPolicy>(
    op: &Operand,
    process: &ProcessImpl<P>,
    module: &ActivatedExecutionModule,
    terms: &dreamvm_process::ProcessTermContext<'_>,
) -> Result<LexicalExactProbe, InterpError> {
    if let Some(word) = resident_lexical_word(op, process)? {
        return terms
            .owner_lexical_exact_probe(word)
            .map_err(|_| InterpError::MalformedLexicalOperand)?
            .map_err(|_| InterpError::MalformedLexicalOperand);
    }
    let Operand::Literal(value) = op else {
        unreachable!("a register operand has an admitted resident word");
    };
    module
        .operand(value)
        .map_err(|_| InterpError::ForeignActivatedOperand)?
        .exact_probe()
        .map_err(|_| InterpError::MalformedLexicalOperand)
}

// ---------------------------------------------------------------------------
// peek_operand -- inspect a source operand with exact atom authority
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// peek_int_operand -- borrow an operand and extract a small integer, no clone
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// store_register
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Float-register bank access
// ---------------------------------------------------------------------------

/// Read float register `fr`, returning `0.0` for a never-written slot.
///
/// Loader-validated bytecode always writes a float register (via `fconv` /
/// `fmove` / a prior arith op) before reading it, so the `0.0` default is a
/// defensive fallback that never fires for valid input.
fn read_freg<P: SchedulingPolicy>(process: &ProcessImpl<P>, fr: FReg) -> f64 {
    process.fr_regs.get(fr.0 as usize).copied().unwrap_or(0.0)
}

/// Write `value` into float register `fr`, growing the bank on demand.
///
/// The bank grows to `fr + 1` slots, zero-filling any gap. The modern OTP
/// compiler addresses float registers densely from `FR0`, so growth is
/// monotone and small.
fn write_freg<P: SchedulingPolicy>(process: &mut ProcessImpl<P>, fr: FReg, value: f64) {
    let idx = fr.0 as usize;
    if idx >= process.fr_regs.len() {
        process.fr_regs.resize(idx + 1, 0.0);
    }
    process.fr_regs[idx] = value;
}

// ---------------------------------------------------------------------------
// resolve_label
// ---------------------------------------------------------------------------

/// Resolve a `Label` to an instruction offset.
///
/// Returns `InterpError::InvalidLabel` if the label is not in the module's
/// offset table.
// Keep the canonical move-only interpreter handoff inline on the Err path.
#[allow(clippy::result_large_err)]
fn resolve_label(module: &DreamModule, label: Label) -> Result<usize, InterpError> {
    module
        .label_offsets
        .get(&label)
        .copied()
        .ok_or_else(|| InterpError::InvalidLabel(label))
}

/// Result of resolving the process-level `undefined_function/3` handler.
///
/// OTP gives a configured custom handler exclusive authority over an
/// unresolved target. Only the stock `error_handler` module continues into
/// its `ensure_loaded/1` and target `'$handle_undefined_function'/2` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UndefinedFunctionHandlerDisposition {
    /// No override is configured, or the configured module is `error_handler`.
    StockDefault,
    /// The custom handler entry is installed as the next bytecode target.
    CustomDispatched,
    /// A custom module is configured but has no callable
    /// `undefined_function/3`; the original target MFA must raise `undef`.
    CustomMissingTerminal,
}

/// Cached `AtomIndex` for the `error_handler` module name (the breakpoint
/// reroute target). `AtomIndex` equality + hashing key on the canonical atom
/// only (the canonical atom), so a `pack(atom, 0, 0)` value is a valid module-table key.
fn error_handler_atom_index() -> &'static dreamvm_term::AtomIndex {
    use std::sync::OnceLock;
    static IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    IDX.get_or_init(|| {
        let atom = erly_symbols::Atom::from_utf8(b"error_handler").expect("static atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    })
}

/// Cached `AtomIndex` for the `undefined_function` function name -- the
/// `<ErrorHandlerModule>:undefined_function/3` reroute entry
/// (`try_dispatch_error_handler`).
fn undefined_function_atom_index() -> &'static dreamvm_term::AtomIndex {
    use std::sync::OnceLock;
    static IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    IDX.get_or_init(|| {
        let atom = erly_symbols::Atom::from_utf8(b"undefined_function").expect("static atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    })
}

/// Cached `AtomIndex` for `'$handle_undefined_function'` -- the per-module
/// undefined-call hook OTP's default `error_handler` consults
/// (`try_dispatch_module_undefined_handler`).
fn handle_undefined_function_atom_index() -> &'static dreamvm_term::AtomIndex {
    use std::sync::OnceLock;
    static IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    IDX.get_or_init(|| {
        let atom =
            erly_symbols::Atom::from_utf8(b"$handle_undefined_function").expect("static atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    })
}

/// Cached `AtomIndex` for the `breakpoint` function name -- the
/// `error_handler:breakpoint/3` reroute entry.
fn breakpoint_func_atom_index() -> &'static dreamvm_term::AtomIndex {
    use std::sync::OnceLock;
    static IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    IDX.get_or_init(|| {
        let atom = erly_symbols::Atom::from_utf8(b"breakpoint").expect("static atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    })
}

fn find_function_entry_ip(
    module: &ActivatedExecutionModule,
    function: &dreamvm_term::AtomIndex,
    arity: u32,
) -> Option<usize> {
    // Delegates to the O(1) per-module resolution cache (built lazily on
    // first lookup), replacing the per-call `functions.iter().find(...)`
    // linear scan this helper previously did. Same first-wins semantics.
    module.module().resolve_function(function.atom(), arity)
}

/// Extra cost of a `check_process_code` lookup that finds no old generation.
#[inline]
pub const fn process_code_lookup_reductions() -> u32 {
    1
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// `#[rustler::nif]` reads the module once from the crate root, just as
// `rustler::init!` would in a standalone NIF crate. Keeping this test-only
// avoids adding a production interception or MFA.
#[cfg(test)]
const __DREAM_RUSTLER_MODULE: &str = "dreamvm_rustler_timeslice_test";

#[cfg(test)]
const DREAM_RUSTLER_CROSS_RESOURCE_MODULE: &str = "dreamvm_rustler_resource_cross_test";

#[cfg(test)]
const DREAM_RUSTLER_MISMATCHED_OWNER_MODULE: &str = "dreamvm_rustler_owner_mismatch_test";

#[cfg(test)]
struct RustlerRouteResource {
    value: i64,
}

#[cfg(test)]
impl rustler::Resource for RustlerRouteResource {}

#[cfg(test)]
struct RustlerCrossRouteResource;

#[cfg(test)]
struct RustlerMismatchedOwnerResource;

#[cfg(test)]
dreamvm_code_server::inventory::submit! {
    dreamvm_code_server::nif_interception::ModuleNifInterception {
        module: __DREAM_RUSTLER_MODULE,
        native_impl: env!("CARGO_PKG_NAME"),
        verified_against: dreamvm_code_server::nif_interception::VerifiedAgainst {
            provenance: "interpreter loaded-resource route test",
            min: "0.0.0",
            max: "0.0.0",
        },
    }
}

#[cfg(test)]
dreamvm_resources::inventory::submit! {
    dreamvm_resources::NativeResourceDeclaration {
        module: __DREAM_RUSTLER_MODULE,
        native_impl: env!("CARGO_PKG_NAME"),
        registration: dreamvm_resources::NativeResourceRegistration::new::<RustlerRouteResource>()
            .with_name("rustler-route-resource"),
    }
}

#[cfg(test)]
dreamvm_code_server::inventory::submit! {
    dreamvm_code_server::nif_interception::ModuleNifInterception {
        module: DREAM_RUSTLER_MISMATCHED_OWNER_MODULE,
        native_impl: "mismatched-native-owner",
        verified_against: dreamvm_code_server::nif_interception::VerifiedAgainst {
            provenance: "interpreter mismatched-owner route test",
            min: "0.0.0",
            max: "0.0.0",
        },
    }
}

#[cfg(test)]
dreamvm_resources::inventory::submit! {
    dreamvm_resources::NativeResourceDeclaration {
        module: DREAM_RUSTLER_MISMATCHED_OWNER_MODULE,
        native_impl: "mismatched-native-owner",
        registration: dreamvm_resources::NativeResourceRegistration::new::<RustlerMismatchedOwnerResource>()
            .with_name("rustler-mismatched-owner-resource"),
    }
}

#[cfg(test)]
dreamvm_code_server::inventory::submit! {
    dreamvm_code_server::nif_interception::ModuleNifInterception {
        module: DREAM_RUSTLER_CROSS_RESOURCE_MODULE,
        native_impl: env!("CARGO_PKG_NAME"),
        verified_against: dreamvm_code_server::nif_interception::VerifiedAgainst {
            provenance: "interpreter cross-module resource route test",
            min: "0.0.0",
            max: "0.0.0",
        },
    }
}

#[cfg(test)]
dreamvm_resources::inventory::submit! {
    dreamvm_resources::NativeResourceDeclaration {
        module: DREAM_RUSTLER_CROSS_RESOURCE_MODULE,
        native_impl: env!("CARGO_PKG_NAME"),
        registration: dreamvm_resources::NativeResourceRegistration::new::<RustlerCrossRouteResource>()
            .with_name("rustler-cross-route-resource"),
    }
}

#[cfg(test)]
mod tests;
