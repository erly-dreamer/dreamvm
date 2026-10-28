//! Selected process and port BIF effects: prepared relationships, monitors, flags and settlements.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedProcessBifEffect {
    pub(crate) request: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    /// Original ordered peer, retained when a missing target selects its reply.
    pub(crate) monitor_flush_peer: Option<DreamPid>,
    pub(crate) failure_reply: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    pub(crate) pg_request: Option<(
        dreamvm_resources::pg_service::SelectedPgRequestProducer,
        Option<dreamvm_term::OwnedTerm>,
    )>,
    pub(crate) trace_delivered: Option<crate::io::SelectedTraceDeliveredStartBatch>,
    pub(crate) relationship: Option<PreparedSelectedProcessBifRelationship>,
}

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedProcessBifRelationship {
    GroupLeader {
        operation: dreamvm_process::PendingDistGroupLeader,
        connect: Option<dreamvm_resources::connect_queue::PreparedAutoConnect>,
    },
    Allocator {
        requests: Vec<(
            SubstrateQuerySender,
            Arc<tokio::sync::Notify>,
            SubstrateQuery,
        )>,
    },
    AllocatedAreas {
        requests: Vec<(
            SubstrateQuerySender,
            Arc<tokio::sync::Notify>,
            SubstrateQuery,
        )>,
    },
    Procs {
        requests: Vec<(
            SubstrateQuerySender,
            Arc<tokio::sync::Notify>,
            SubstrateQuery,
        )>,
    },
    NativeInfo {
        requests: Vec<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    ResetSeqTrace {
        generation: dreamvm_process::SeqTraceResetGeneration,
        activated: Arc<std::sync::atomic::AtomicBool>,
        requests: Vec<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    SuspensionOrigin {
        origin: Option<dreamvm_process::PreparedSelectedSuspendOrigin>,
        failure_tag: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    Monitor {
        reference: DreamRef,
        setup: PreparedSelectedProcessMonitor,
        options: PreparedSelectedProcessMonitorOptions,
    },
    TimeOffsetDemonitor {
        reference: DreamRef,
        flush: bool,
    },
    Demonitor {
        reference: Option<DreamRef>,
        target: Option<DreamPid>,
        delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        distribution: Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>,
    },
    MonitorNode {
        node: erly_symbols::Atom,
        enabled: bool,
        connect: Option<dreamvm_resources::connect_queue::PreparedAutoConnect>,
    },
    RemoteTimerAccess {
        requester: DreamPid,
        arming_home: usize,
        reference: DreamRef,
        cancel: bool,
        ack: dreamvm_resources::SelectedTimerAccessAck,
    },
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedProcessMonitorOptions {
    pub(crate) priority: bool,
    pub(crate) tag: Option<OwnedTerm>,
    pub(crate) alias_mode: Option<dreamvm_process::AliasMonitorMode>,
    pub(crate) alias: Option<dreamvm_process::SelectedProcessAliasReservation>,
}

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedProcessMonitor {
    SelfTarget,
    TimeOffset,
    Immediate {
        origin: OutgoingMonitorTarget,
        down: dreamvm_process::PreparedResidentSignalDelivery,
    },
    Local {
        origin: OutgoingMonitorTarget,
    },
    Remote {
        origin: OutgoingMonitorTarget,
        admission: dreamvm_process::PreparedSelectedDistMonitorAdmission,
        connect: Option<dreamvm_resources::connect_queue::PreparedAutoConnect>,
    },
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "the cold conversion retains its preadmitted control and wake without a new allocation"
)]
pub(crate) enum PreparedSelectedProcessFlag {
    Scheduler {
        binding: usize,
        nomination: Option<DreamPid>,
    },
    Plain(dreamvm_process::SelectedProcessFlag),
    MessageQueueDataOffHeap {
        value: bool,
        conversion: Option<dreamvm_process::PreparedMessageQueueDataConversion>,
        wake: Option<dreamvm_process::PreparedMailboxModeWake>,
    },
    ErrorHandler(dreamvm_term::AtomIndex),
    MonitorNodes {
        enabled: bool,
        options: dreamvm_process::MonitorNodesOpts,
        prior: usize,
    },
    SaveCalls {
        depth: usize,
        calls: VecDeque<dreamvm_process::SavedCallEvent>,
    },
}

/// Prevalidated owner-exit authority held across one visible direct-BIF effect.
///
/// Preparation performs every fallible seat and attachment check before the
/// effect publishes. The carrier is rootless and is consumed only when a
/// caught postpublication incident must terminate the caller.
#[cfg(feature = "beam")]
pub(crate) struct PreparedRunningProcessBifContainment {
    pub(crate) retry: PreparedPendingResident,
    pub(crate) terminal: PreparedResidentTerminal,
}

#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainment {
    pub(crate) fn into_dispatcher_cleanup_spare(self) -> PreparedResidentTerminalCleanupOwner {
        let Self { retry: _, terminal } = self;
        terminal.into_dispatcher_cleanup_spare()
    }
}

/// Sole Dispatcher-local cleanup receipt, prepared or required by a completed terminal.
#[cfg(feature = "beam")]
pub(crate) enum DispatcherEffectContainment {
    Prepared(PreparedRunningProcessBifContainment),
    TerminalRequired(PreparedRunningProcessBifContainment),
}

#[cfg(feature = "beam")]
impl DispatcherEffectContainment {
    pub(crate) fn require_terminal(slot: &mut Option<Self>) {
        let receipt = match slot
            .take()
            .expect("a published effect preadmits containment")
        {
            Self::Prepared(receipt) | Self::TerminalRequired(receipt) => receipt,
        };
        *slot = Some(Self::TerminalRequired(receipt));
    }
}

// Event loans return their original owner on refusal so retirement occurs
// after the exact resident lease, without allocating on the failure path.
#[cfg(feature = "beam")]
pub(crate) type SelectedTraceEventLoanRejection = (
    ResidentSeatError,
    Option<crate::selected_tracer_event::SelectedTracerEvent>,
);

#[cfg(feature = "beam")]
pub(crate) type SelectedTraceEventLoan = Result<
    Option<crate::selected_tracer_event::SelectedTracerEvent>,
    SelectedTraceEventLoanRejection,
>;

#[cfg(feature = "beam")]
pub(crate) type SelectedCallTraceCallbackLoan = Result<
    Option<crate::task::SelectedCallTraceCallback>,
    (
        ResidentSeatError,
        Option<crate::task::SelectedCallTraceCallback>,
    ),
>;

#[cfg(feature = "beam")]
pub(crate) type IndexedSelectedTraceEventLoan = Result<
    Option<(
        usize,
        bool,
        crate::selected_tracer_event::SelectedTracerEvent,
    )>,
    SelectedTraceEventLoanRejection,
>;

/// Physical indirection for one exact send containment receipt, never a queue.
#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedSendAdmission {
    pub(crate) containment: Vec<PreparedRunningProcessBifContainment>,
    pub(crate) native_prepublication_complete: bool,
    pub(crate) native_source_retirement: Vec<dreamvm_process::ResidentSendSourceRetirement>,
    pub(crate) native_delivery_retirement: Vec<(
        dreamvm_process::PreparedResidentSignalDelivery,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    )>,
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmission {
    #[allow(
        clippy::result_large_err,
        reason = "failed fallible receipt admission returns the original containment without another allocation"
    )]
    pub(crate) fn try_new(
        containment: PreparedRunningProcessBifContainment,
    ) -> Result<Self, PreparedRunningProcessBifContainment> {
        let mut receipt = Vec::new();
        if receipt.try_reserve_exact(1).is_err() {
            return Err(containment);
        }
        receipt.push(containment);
        Ok(Self {
            containment: receipt,
            native_prepublication_complete: false,
            native_source_retirement: Vec::new(),
            native_delivery_retirement: Vec::new(),
        })
    }

    pub(crate) fn reserve_native_source_retirement(&mut self) -> Result<(), ()> {
        if self.native_source_retirement.capacity() == 0 {
            self.native_source_retirement
                .try_reserve_exact(1)
                .map_err(|_| ())?;
        }
        if self.native_delivery_retirement.capacity() < 2 {
            self.native_delivery_retirement
                .try_reserve_exact(2)
                .map_err(|_| ())?;
        }
        Ok(())
    }

    pub(crate) fn take_containment(&mut self) -> PreparedRunningProcessBifContainment {
        assert_eq!(
            self.containment.len(),
            1,
            "one exact send admission receipt"
        );
        self.containment
            .pop()
            .expect("the sole containment is consumed once")
    }

    pub(crate) fn restore_containment(
        &mut self,
        containment: PreparedRunningProcessBifContainment,
    ) {
        assert!(self.containment.is_empty());
        assert!(self.containment.capacity() >= 1);
        self.containment.push(containment);
    }

    pub(crate) fn retain_for_retry(
        mut admission: Option<Self>,
        containment: PreparedRunningProcessBifContainment,
    ) -> Option<Self> {
        if let Some(admission) = &mut admission {
            admission.restore_containment(containment);
        }
        admission
    }
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedProcessBifPublication {
    pub(crate) effect: PreparedSelectedProcessBifEffect,
    pub(crate) containment: PreparedRunningProcessBifContainment,
}

#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningSelectedProcessBifEffectCommit {
    Committed,
    TraceDelivered(crate::io::SelectedTraceDeliveredStartBatch),
    PostpublicationIncident(PreparedRunningProcessBifContainment),
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedSeqTraceDestination<'trace> {
    Direct(dreamvm_interp::ResidentProcessBifCall),
    CallTrace(&'trace dreamvm_interp::SelectedCallTraceSourceRequest),
    MatchSpec(&'trace dreamvm_interp::SelectedMatchSpecSourceRequest),
}

#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningSelectedProcessBifSettlement {
    Continue,
    CallbackApply(dreamvm_process::SelectedProcessApply),
    NameRegistry(crate::task::PendingResidentNameRegistry),
    ProcessInfoProbe(crate::process_info_probe::PendingResidentProcessInfoProbe),
    LocalSpawn(crate::task::PendingResidentLocalSpawn),
    NativeSpawn(crate::selected_native_spawn::PendingResidentNativeSpawn),
    TraceDelivered(crate::io::SelectedTraceDeliveredStartBatch),
    SchedulerOnline {
        pending: crate::offline_evacuation::PendingSchedulerOnline,
        prepared: crate::offline_evacuation::PreparedSchedulerOnlineRequest,
    },
    PostpublicationIncident(PreparedRunningProcessBifContainment),
    Trap {
        call: dreamvm_interp::ResidentProcessBifCall,
        future: dreamvm_error::TrapFuture,
        publication: Option<PreparedSelectedProcessBifPublication>,
    },
    MailboxAwait {
        call: dreamvm_interp::ResidentProcessBifCall,
        start: dreamvm_error::MailboxAwaitStart,
    },
    Yield,
    /// Continue the same logical turn after a private service boundary.
    Service {
        resume_ip: usize,
        retire_sources: bool,
    },
    /// A synchronous rootless ProcessBIF terminal committed and must reach the
    /// ordinary yielded-slot epilogue before the process is re-enqueued.
    DirectProcessBifYield {
        resume_ip: usize,
    },
    SelfGcYield {
        resume_ip: usize,
    },
}

/// Scheduler disposition of one selected lexical port call.
#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningSelectedPortSettlement {
    RootlessTrace(PendingSelectedRootlessTrace),
    PortHome(crate::port_home_operation::PendingResidentPortHome),
    /// Original classic birth moves to postlease admission in the same task.
    ClassicBirth(crate::task::PendingResidentClassicBirth),
    PrimitivePortConnect(crate::primitive_port_connect::PendingResidentPrimitivePortConnect),
    ClassicDatagram(crate::classic_datagram::PendingResidentClassicDatagram),
    /// Resume the original call after one bounded source detach step.
    Retry {
        request: dreamvm_interp::ResidentPortSettlementRequest,
    },
    /// The synchronous terminal is installed and execution may continue.
    Continue,
    /// An immediate driver callback captured profile edges. End this BEAM
    /// slot before another instruction so the VM-wide delivery gate drains.
    ProfiledContinue {
        resume_ip: usize,
    },
    /// A visible table effect committed, but retirement of its displaced
    /// source raised a contained host incident.
    PostpublicationIncident(PreparedRunningProcessBifContainment),
    /// One host write retained a destination-scoped completion future.
    Trap {
        request: dreamvm_interp::ArmedResidentPortSettlementRequest,
        future: dreamvm_error::TrapFuture,
    },
    /// The pending trap, lexical continuation, and lower port effect have
    /// already committed in their one borrowed settlement frame.
    TrapInstalled,
}

/// Armed retirement for a decoded port request until one terminal or trap
/// consumes its lexical coordinates.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedPortRequest(Option<dreamvm_interp::ResidentPortSettlementRequest>);

#[cfg(feature = "beam")]
impl PendingSelectedPortRequest {
    pub(crate) fn new(request: dreamvm_interp::ResidentPortSettlementRequest) -> Self {
        Self(Some(request))
    }

    pub(crate) fn take(&mut self) -> dreamvm_interp::ResidentPortSettlementRequest {
        self.0
            .take()
            .expect("one selected port terminal consumes its request once")
    }

    pub(crate) fn as_ref(&self) -> &dreamvm_interp::ResidentPortSettlementRequest {
        self.0
            .as_ref()
            .expect("one selected port request remains armed until publication")
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingSelectedPortRequest {
    fn drop(&mut self) {
        let Some(request) = self.0.take() else {
            return;
        };
        if let Err(payload) = request.retire() {
            crate::host_attachment::retire_panic_contained(payload);
        }
    }
}

/// Install one private port BIF atom after all earlier checks have settled.
#[cfg(feature = "beam")]
pub(crate) fn finish_running_selected_port_atom(
    task: &mut crate::Task,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    pending_request: &mut PendingSelectedPortRequest,
    atom: &dreamvm_term::AtomIndex,
) -> Result<RunningSelectedPortSettlement, dreamvm_interp::ResidentStatelessBifFailure> {
    let word = task
        .interp
        .prepare_direct_port_atom_return(heap_scope, atom)?;
    let request = pending_request.take();
    let armed = match task.interp.arm_direct_port_call(request) {
        Ok(armed) => armed,
        Err((failure, request)) => {
            if let Err(payload) = request.retire() {
                crate::host_attachment::retire_panic_contained(payload);
            }
            return Err(failure);
        }
    };
    task.interp.finish_direct_port_return_word(armed, word);
    Ok(RunningSelectedPortSettlement::Continue)
}
