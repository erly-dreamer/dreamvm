//! Settlement, drive and build outcome enums for the resident kernel.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "a refused resident build returns the original move-only plan without allocating"
)]
pub(crate) enum RunningResidentOnceBuild {
    Built {
        built: dreamvm_gc::ProcessBuiltTerm,
        retirement_incident: bool,
    },
    Retry(dreamvm_term::PreparedTermBuildPlan),
    Fatal(dreamvm_interp::ResidentStatelessBifFailure),
}

#[cfg(feature = "beam")]
pub(crate) enum RunningSelectedPortControlEffect<'table> {
    Tracer(dreamvm_port::PreparedTracerPortControl<'table>),
    Inet(dreamvm_port::PreparedInetPortControl<'table>),
}

/// One private inet control reply retained after a host socket effect.
///
/// Both effect paths keep their exact private bytes in a fixed value. A
/// refused destination rebuilds from those bytes without repeating a syscall.
#[cfg(feature = "beam")]
#[derive(Clone, Copy)]
pub(crate) enum SelectedInetControlReply {
    Bind(dreamvm_port::SelectedInetBindReply),
    ListenOk,
    ListenError(dreamvm_port::SelectedInetBindReply),
}

#[cfg(feature = "beam")]
impl SelectedInetControlReply {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Bind(reply) | Self::ListenError(reply) => reply.as_bytes(),
            Self::ListenOk => &[1],
        }
    }

    pub(crate) fn listen_result(
        result: Result<(), dreamvm_bif_inet::InetDriverListenError>,
    ) -> Self {
        match result {
            Ok(()) => Self::ListenOk,
            Err(error) => {
                let error = match error {
                    dreamvm_bif_inet::InetDriverListenError::BadPort => {
                        dreamvm_bif_inet::InetDriverBindError::BadPort
                    }
                    dreamvm_bif_inet::InetDriverListenError::Invalid => {
                        dreamvm_bif_inet::InetDriverBindError::Invalid
                    }
                    dreamvm_bif_inet::InetDriverListenError::Host(error) => {
                        dreamvm_bif_inet::InetDriverBindError::Host(error)
                    }
                };
                Self::ListenError(dreamvm_port::SelectedInetBindReply::from_result(Err(error)))
            }
        }
    }
}

/// Result of one stopped selected child activation attempt.
#[cfg(feature = "beam")]
pub(crate) enum SelectedPendingBeamActivation {
    /// Argument import, private task installation, directory publication, and
    /// initial run-lane publication all completed in that order.
    Activated { retirement_incident: bool },
    /// No heap, resident, directory, or queue publication changed.
    Retry,
    /// The candidate no longer names the exact pending child front.
    Stale,
    /// A structurally invalid source was consumed and the taskless child must
    /// close through the ordinary selected exit path.
    Fatal,
}

#[cfg(feature = "beam")]
// Transfer the complete unpublished interpreter without another allocation at
// child activation or retry restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedPendingBeamBuild {
    Ready {
        interp: dreamvm_interp::ProcessImpl,
        literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        retirement_incident: bool,
    },
    Retry,
    Fatal,
}

/// Result of building one selected pre-activation child exit reason.
#[cfg(feature = "beam")]
pub(crate) enum SelectedPendingBeamExit {
    Ready {
        reason: ExitReason,
        literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
        retirement_incident: bool,
    },
    Retry,
    Stale,
    Fatal,
}

#[cfg(feature = "beam")]
pub(crate) enum RunningGetMapElementsSettlement {
    Installed,
    Retry,
    Fatal(dreamvm_interp::GetMapElementsSettlementFailure),
}

#[cfg(feature = "beam")]
pub(crate) enum RunningMapUpdateSettlement {
    Continue,
    Completed,
    Retry { allocation_retry: bool },
    ExceptionFatal(dreamvm_interp::ResidentExceptionMaterializationFailure),
    Fatal(dreamvm_interp::MapUpdateSettlementFailure),
}

/// Scheduler settlement for one selected Rustler module initialization.
#[cfg(feature = "beam")]
// Retry and send transfer their exact retained request owners inline; boxing
// would introduce another refusal after source admission.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentNifInitSettlement {
    ResultReady(dreamvm_interp::ResidentStatelessBifRequest),
    Retry {
        request: dreamvm_interp::ResidentNifInitRequest,
        allocation_retry: bool,
    },
    Send(crate::task::PendingResidentSend),
    Fatal(dreamvm_interp::ResidentNifInitFailure),
}

/// Outcome of one selected writable-construction phase-one attempt.
#[cfg(feature = "beam")]
pub(crate) enum RunningWritableConstructionPhaseOne {
    /// The unpublished writer and copied-bit charge are rooted in the holder.
    Installed,
    /// Every input was restored for an unchanged-IP retry.
    Retry,
    /// Reversible sizing recorded an ordinary branch or EEP-54 terminal.
    SemanticFailure,
    /// The exact holder could not continue safely.
    Fatal(dreamvm_interp::WritableConstructionSettlementFailure),
}

/// Outcome of selected puts and their original destination publication phase.
#[cfg(feature = "beam")]
pub(crate) enum RunningWritableConstructionPostAppend {
    Installed,
    Branched,
    ExceptionRequired,
    Fatal(dreamvm_interp::WritableConstructionSettlementFailure),
}

/// Outcome of one complete resident-exception heap transaction.
#[cfg(feature = "beam")]
pub(crate) enum RunningResidentExceptionMaterialization {
    Installed,
    /// A writable failure holder retained every input for exception-only retry.
    Retry,
    Fatal(dreamvm_interp::ResidentExceptionMaterializationFailure),
}

/// Outcome of the retryable EEP-54 terminal after a writable put failure.
#[cfg(feature = "beam")]
pub(crate) enum RunningWritableConstructionException {
    Installed,
    Retry(dreamvm_interp::WritableConstructionSettlementRequest),
    WritableFatal(dreamvm_interp::WritableConstructionSettlementFailure),
    ExceptionFatal(dreamvm_interp::ResidentExceptionMaterializationFailure),
}

/// Complete scheduler settlement for one selected writable opcode.
#[cfg(feature = "beam")]
// The terminal error can carry the completed move-only interpreter handoff.
// Returning it must not allocate after writable effects have committed.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningWritableConstructionSettlement {
    Installed,
    /// Retain the original construction before phase one or after completed puts.
    RetryPhaseOne(dreamvm_interp::WritableConstructionSettlementRequest),
    RetryException(dreamvm_interp::WritableConstructionSettlementRequest),
    Fatal(dreamvm_interp::InterpError),
}

/// Complete scheduler settlement for one selected `bs_init_writable`.
#[cfg(feature = "beam")]
// Preserve the exact terminal handoff without allocating on the failure path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningWritableInitialization {
    Installed,
    Retry(dreamvm_interp::WritableInitializationRequest),
    Fatal(dreamvm_interp::InterpError),
}

/// Outcome of selected raw-socket deferred-message admission.
#[cfg(feature = "beam")]
pub(crate) enum SelectedSocketDataAdmission {
    /// The destination placeholder owns the copied builder.
    Installed,
    /// The destination retired before it could accept this delivery.
    Absent,
    /// The exact scheduler-held delivery must remain at the FIFO head.
    Retry,
}

/// Result of one bounded selected BEAM-fiber receive service pass.
#[cfg(feature = "beam")]
pub(crate) struct SelectedFiberReceiveStep {
    pub(crate) work_performed: usize,
    pub(crate) result: SelectedFiberReceiveDrive,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedFiberReceiveDrive {
    /// No selected receive holder belongs to this task.
    Absent,
    /// A postcommit resume may be consumed after this lease is restored.
    Ready {
        resume: crate::task::PendingFiberReceiveResume,
    },
    /// No candidate exists. Mailbox or timer ingress must republish the trap.
    Parked,
    /// Exact work remains installed and needs another service pass.
    Retry { attempt: u8 },
    /// Removal or timeout committed and a later pass may poll the fiber once.
    Installed,
    /// The exact holder was retired without resuming the fiber body.
    Fatal {
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one bounded selected native mailbox-await service pass.
#[cfg(feature = "beam")]
pub(crate) enum SelectedMailboxAwaitDrive {
    /// No selected mailbox-await holder belongs to this task.
    Absent,
    /// No watched message is present and no exact deadline has fired.
    Parked,
    /// One nonmatching inbox coordinate was consumed from the private cursor.
    ///
    /// This is deterministic progress, not a resource refusal. The scheduler
    /// owes another immediate bounded Service pass rather than retry backoff.
    Progress,
    /// Exact scan, trace preparation, or destination work must retry.
    Retry,
    /// The matched-message or timeout return committed exactly once.
    Installed,
    /// The holder could not preserve its terminal.
    Fatal {
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedMailboxAwaitReturnPreparation {
    Built(RunningResidentStatelessBuild),
    Retry,
    Fatal(dreamvm_error::ResumeFailure),
}

#[cfg(feature = "beam")]
// The prepared signal carrier already reserves publication; keep that owner
// inline rather than adding a fallible allocation before its terminal.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedMailboxAwaitDemonitor {
    Resident,
    Routed(Option<dreamvm_process::PreparedResidentSignalDelivery>),
    Distributed(Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>),
}

/// Outcome of one selected send preparation or publication attempt.
#[cfg(feature = "beam")]
// Restore the complete paused send source on retry without another allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentSendSettlement {
    PortHome(crate::port_home_operation::PendingResidentPortHome),
    PrimitivePortConnect(crate::primitive_port_connect::PendingResidentPrimitivePortConnect),
    Installed(crate::task::PendingResidentSendOutcome),
    Retry(crate::task::PendingResidentSend),
    Fatal(dreamvm_interp::SelectedSendFailure),
}

/// Outcome of one bounded selected classic-inet ownership-transfer pass.
#[cfg(feature = "beam")]
// All phases transfer their admitted forwarding or paused source owners
// directly, preserving retry without a new allocation refusal.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentInetControlSettlement {
    /// One matching message is ready for the common send transaction.
    Send(crate::task::PendingResidentSend),
    /// The exact paused source or prepared forwarding step must retry.
    Retry(crate::task::PendingResidentInetControl),
    /// A pending fatal exit must run before the restored transfer holder.
    SignalFirst(crate::task::PendingResidentInetControl),
    /// Grant publication or a passive terminal follows an installed final wait.
    Wait,
    /// An invariant or postpublication incident retires the transfer.
    Fatal(dreamvm_interp::SelectedSendFailure),
}

/// Source-free Rust-host send preflight outcome.
#[cfg(feature = "beam")]
// Retain the exact admitted destination across preparation refusal without a
// new allocation on the source-conserving return path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RustHostResidentSendPreflightOutcome {
    Ready(crate::task::PendingResidentSendPreflight),
    Retry(crate::task::PendingResidentSendTarget),
    Fatal {
        target: crate::task::PendingResidentSendTarget,
        failure: dreamvm_interp::SelectedSendFailure,
    },
}

/// Result of one task-independent Rust-host send settlement pass.
#[cfg(feature = "beam")]
// The failed pass returns the exact admitted send holder inline for restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RustHostResidentSendSettlement {
    Installed,
    Cancelled(crate::task::PendingResidentSend),
    Retry(crate::task::PendingResidentSend),
    Reprice(crate::task::PendingResidentSend),
    FatalRetiring {
        retirement_incident: bool,
        pending: crate::task::PendingResidentSend,
        failure: dreamvm_interp::SelectedSendFailure,
        incident: Option<crate::host_attachment::HostPanic>,
    },
    Fatal {
        failure: dreamvm_interp::SelectedSendFailure,
        retirement_incident: bool,
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one exact Rust-host source-build pass before common settlement.
#[cfg(feature = "beam")]
pub(crate) enum RustHostSendSourceSettlement {
    SystemLimit,

    Ready(crate::task::PendingResidentSend),
    Retry(crate::host_attachment::PendingSelectedRustHostSend),
    PhaseAdvanced(crate::host_attachment::PendingSelectedRustHostSend),
    Fatal {
        failure: dreamvm_interp::SelectedSendFailure,
        retirement_incident: bool,
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one durable Rust-host send drive pass.
#[cfg(feature = "beam")]
pub(crate) enum RustHostSelectedSendDrive {
    SystemLimit,

    /// Ordinary trace, sequential trace, and payload publication completed.
    Installed,
    /// A successful finite preparation phase restored the same FIFO head.
    PhaseAdvanced,
    /// The exact holder was restored behind the HostOp cutoff.
    Retry,
    /// The exact source was retired. The caller owns host terminal selection.
    Fatal {
        failure: dreamvm_interp::SelectedSendFailure,
        retirement_incident: bool,
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one callback-requested selected hosted-exit preparation pass.
pub(crate) enum RustHostSelectedExitDrive {
    /// The owner-exit transaction now owns the exact reason source.
    Installed,
    /// The exact semantic source remains behind the HostOp cutoff.
    Retry,
    /// The source or exact resident disappeared before selection.
    Retired,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "host publication transfers the exact source or unfinished plan into its existing preflight holder"
)]
pub(crate) enum EitherRustHostSource {
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        retirement_incident: bool,
    },
    Owned {
        source: dreamvm_term::OwnedTerm,
        retirement_incident: bool,
    },
    Detaching {
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        retirement_incident: bool,
    },
    PaidStart {
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentSendSources,
        retirement_incident: bool,
    },
    PaidProgress {
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentNativeSendPaidSources,
        retirement_incident: bool,
    },
    PaidFailed {
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentNativeSendPaidSources,
        error: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        retirement_incident: bool,
    },
}

#[cfg(feature = "beam")]
impl EitherRustHostSource {
    pub(crate) fn with_preflight(
        self,
        preflight: crate::task::PendingResidentSendPreflight,
    ) -> crate::host_attachment::PendingSelectedRustHostSendState {
        match self {
            Self::Build {
                owned,
                plan,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::Build {
                preflight,
                owned,
                plan,
                retirement_incident,
            },
            Self::Owned {
                source,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::Owned {
                preflight,
                source,
                retirement_incident,
            },
            Self::Detaching {
                request,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::Detaching {
                preflight,
                request,
                retirement_incident,
            },
            Self::PaidStart {
                request,
                sources,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::PaidStart {
                preflight,
                request,
                sources,
                retirement_incident,
            },
            Self::PaidProgress {
                request,
                sources,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::PaidProgress {
                preflight,
                request,
                sources,
                retirement_incident,
            },
            Self::PaidFailed {
                request,
                sources,
                error,
                retirement_incident,
            } => crate::host_attachment::PendingSelectedRustHostSendState::PaidFailed {
                preflight,
                request,
                sources,
                error,
                retirement_incident,
            },
        }
    }

    pub(crate) fn detach_request(
        &self,
    ) -> Option<dreamvm_process::ResidentSendSourceDetachRequest> {
        match self {
            Self::Detaching { request, .. }
            | Self::PaidStart { request, .. }
            | Self::PaidProgress { request, .. } => Some(*request),
            Self::PaidFailed { request, .. } => Some(*request),
            Self::Build { .. } | Self::Owned { .. } => None,
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) enum RustHostSourceBuildPass {
    SystemLimit,

    Ready(crate::task::PendingResidentSend),
    Retry(crate::host_attachment::PendingSelectedRustHostSendState),
    Fatal {
        failure: dreamvm_interp::SelectedSendFailure,
        retirement_incident: bool,
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "exit-build refusal returns the original source cohort and plan without another allocation"
)]
pub(crate) enum RustHostExitSourceBuildPass {
    Ready {
        source: OwnedTerm,
        retirement_incident: bool,
    },
    Retry {
        owned: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        retirement_incident: bool,
    },
    Fatal,
}

pub(crate) enum RunningNativeEncodeBuild {
    Ready {
        source: dreamvm_term::OwnedTerm,
        retirement_incident: bool,
    },
    Retry(crate::selected_timer_arm::PendingNativeResidentSendSource),
    Fatal(Option<crate::selected_timer_arm::PendingNativeResidentSendSource>),
}

/// One bounded selected fiber Eval argument-build pass.
#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "fiber eval refusal returns its complete admitted argument holder without allocating"
)]
pub(crate) enum RunningResidentFiberEvalSettlement {
    /// Every argument is a canonical owner and may cross the postlease gate.
    Ready(crate::task::PreparedResidentFiberEval),
    /// No child or route became visible and the exact sources must retry.
    Retry(crate::task::PendingResidentFiberEval),
    /// Source construction failed and every formed owner was contained.
    Fatal,
}

/// One bounded selected native-fiber resolver source-build pass.
#[cfg(feature = "beam")]
// Prepared and retry phases move the existing resolver owners directly;
// boxing would add a refusal after source construction.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentFiberResolverSettlement {
    /// The resolver name and retained operation payload are canonical owners.
    Ready(crate::task::PreparedResidentFiberResolver),
    /// No child or callback route became visible and the exact sources retry.
    Retry(crate::task::PendingResidentFiberResolver),
    /// Source construction failed and every remaining owner was contained.
    Fatal,
}

/// One bounded selected native-fiber `exit/2` pass.
#[cfg(feature = "beam")]
// A refused exit returns its complete admitted holder without allocating.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentFiberExitSettlement {
    /// The signal committed, the local target was absent, or distribution is
    /// unavailable and the exact application outcome may resume the fiber.
    Ready(dreamvm_process::FiberDeliver),
    /// No trace or exit signal became visible and the exact holder must retry.
    Retry(crate::task::PendingResidentFiberExit),
    /// Source construction or postcommit containment failed.
    Fatal,
}

/// One bounded selected native-fiber monitor or demonitor pass.
#[cfg(feature = "beam")]
pub(crate) enum RunningResidentFiberRelationshipSettlement {
    /// Both relationship halves, or one exact no-op result, are committed.
    Ready(dreamvm_process::FiberDeliver),
    /// No relationship half became visible and the scalar request must retry.
    Retry(crate::task::PendingResidentFiberRelationship),
    /// A postcommit publication or contained retirement failed.
    Fatal,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedFiberRelationshipPreparationFailure {
    Retry,
    Fatal,
}

/// Result of applying one arrival-ordered selected signal under its resident
/// owner. A retry leaves the original signal rooted behind its exact marker.
pub(crate) enum SelectedSignalFoldService {
    Absent,
    Retry,
    Progressed,
    Exited,
}

#[cfg(not(feature = "beam"))]
pub(crate) enum ResidentSignalFoldSliceOutcome {
    Absent,
    Retry,
    Installed {
        retirement_incident: bool,
        priority_insert_count_units: u64,
    },
}

// The sibling signal is allocation-complete before reply publication. Keep
// its exact carrier inline rather than adding a fallible boxing step.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedReplyDemonitor {
    Local {
        reference: DreamRef,
        target: DreamPid,
    },
    Sibling {
        reference: DreamRef,
        target: DreamPid,
        delivery: dreamvm_process::PreparedResidentSignalDelivery,
    },
    #[cfg(feature = "beam")]
    Remote {
        reference: DreamRef,
        target: DreamPid,
        admission: dreamvm_process::PreparedSelectedDistDemonitorAdmission,
    },
}

/// One bounded selected fiber timer-arm pass.
#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "timer admission refusal retains its original payload and plan without allocating"
)]
pub(crate) enum RunningResidentFiberTimerSettlement {
    /// The canonical payload was committed to the wheel.
    Ready(dreamvm_process::FiberDeliver),
    /// No wheel entry became visible and the exact source must retry.
    Retry(crate::task::PendingResidentFiberTimerArm),
    /// Source construction failed and every formed owner was contained.
    Fatal,
}

#[cfg(feature = "beam")]
// Preserve admitted send and await-source owners across phase transitions.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentMailboxAwaitStartSettlement {
    Send(crate::task::PendingResidentSend),
    Retry(crate::task::PendingResidentMailboxAwaitSeed),
    Fatal,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedNativeFiberPrepublication {
    Continue,
    Retry,
    Fatal(dreamvm_interp::SelectedSendFailure),
}

impl RunningNativeEncodeBuild {
    pub(crate) fn fatal(
        owned: &mut Option<Vec<OwnedTerm>>,
        plan: &mut Option<dreamvm_term::PreparedTermBuildPlan>,
    ) -> Self {
        let source = match (owned.take(), plan.take()) {
            (Some(owned), Some(plan)) => Some(
                crate::selected_timer_arm::PendingNativeResidentSendSource::Build { owned, plan },
            ),
            (None, None) => None,
            _ => unreachable!("a native build retains or consumes both recipe components"),
        };
        Self::Fatal(source)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retry(
        owned: &mut Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: &mut Option<dreamvm_term::PreparedTermBuildPlan>,
    ) -> Self {
        Self::Retry(
            crate::selected_timer_arm::PendingNativeResidentSendSource::Build {
                owned: owned
                    .take()
                    .expect("a prepublication native build retains its owned roles"),
                plan: plan
                    .take()
                    .expect("a prepublication native build retains its semantic plan"),
            },
        )
    }
}

/// Result of advancing one ordered selected `exception_from` sequence.
#[cfg(feature = "beam")]
// Keep the original ordered trace sequence inline through retry and terminal
// incident transfer, without another postpublication allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentExceptionFromSequenceSettlement {
    /// One bounded event was settled and the sequence is complete.
    Complete(crate::task::CompletedResidentExceptionFromSequence),
    /// The exact current event remains unpublished for a later Service slot.
    Retry(crate::task::PendingResidentExceptionFromSequence),
}

#[cfg(feature = "beam")]
pub(crate) enum RunningOrdinarySendTraceAdvance {
    Ready(crate::task::PendingResidentOrdinarySendTrace, usize),
    Retry(
        crate::task::PendingResidentOrdinarySendTrace,
        usize,
        crate::task::SelectedPortTracePending,
    ),
    Unsupported,
}
