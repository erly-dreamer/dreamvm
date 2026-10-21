//! Selected trace preparation: relationship, rootless, port-start, schedule and GC traces.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedRelationshipTraceEvent {
    Complete,
    Module(crate::selected_tracer_event::SelectedTracerEvent),
    Process(dreamvm_process::PreparedResidentSignalDelivery),
    Port(crate::task::PendingSelectedPortTrace),
    RoutedPort {
        sender: dreamvm_node_substrate::HostOpSender,
        frame: Option<dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame>,
    },
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedRelationshipTrace {
    storage: Vec<PreparedSelectedRelationshipTraceState>,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedRelationshipTraceState {
    pub(crate) cursor: usize,
    pub(crate) events: Vec<PreparedSelectedRelationshipTraceEvent>,
    pub(crate) ports: Option<dreamvm_port::PreparedSelectedTracePortBatch>,
    pub(crate) work_charged: usize,
    pub(crate) clock_modes: Vec<u32>,
}

#[cfg(feature = "beam")]
impl PreparedSelectedRelationshipTrace {
    // Structural retained-source control; it does not execute tracer callbacks.
    #[cfg(any(test, feature = "relationship-trace-bench"))]
    pub(crate) fn qualification_empty() -> Self {
        Self::try_empty().expect("qualification trace header admission")
    }

    /// Reserve the retained header before any event or port seat is prepared.
    fn try_empty() -> Result<Self, ()> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        storage.push(PreparedSelectedRelationshipTraceState {
            cursor: 0,
            events: Vec::new(),
            ports: None,
            work_charged: 0,
            clock_modes: Vec::new(),
        });
        Ok(Self { storage })
    }

    fn into_state(mut self) -> PreparedSelectedRelationshipTraceState {
        self.storage
            .pop()
            .expect("relationship trace keeps its preadmitted header")
    }

    pub(crate) fn needs_postlease(&self) -> bool {
        self.clock_modes.iter().any(|mode| *mode != 0)
            || self.events.iter().any(|event| {
                matches!(
                    event,
                    PreparedSelectedRelationshipTraceEvent::Module(_)
                        | PreparedSelectedRelationshipTraceEvent::RoutedPort { .. }
                        | PreparedSelectedRelationshipTraceEvent::Port(_)
                )
            })
    }

    /// Retire accepted edge sources off-loan, retaining an empty accepted
    /// header so an admission retry cannot recapture or replay that edge.
    pub(crate) fn retire_completed_sources(&mut self) -> std::thread::Result<()> {
        assert_eq!(self.cursor, self.events.len());
        let result = Self::retire_state_sources(self);
        self.cursor = 0;
        self.clock_modes.clear();
        result
    }

    fn retire_state_sources(
        source: &mut PreparedSelectedRelationshipTraceState,
    ) -> std::thread::Result<()> {
        let mut first = None;
        for event in source.events.drain(..) {
            let retired = match event {
                PreparedSelectedRelationshipTraceEvent::Module(event) => event.retire(),
                event => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))),
            };
            retain_first_panic(retired, &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source.ports.take()))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        Self::retire_state_sources(&mut self.into_state())
    }
}

#[cfg(feature = "beam")]
impl std::ops::Deref for PreparedSelectedRelationshipTrace {
    type Target = PreparedSelectedRelationshipTraceState;

    fn deref(&self) -> &Self::Target {
        &self.storage[0]
    }
}

#[cfg(feature = "beam")]
impl std::ops::DerefMut for PreparedSelectedRelationshipTrace {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.storage[0]
    }
}

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedCallerRelationship {
    Noop,
    Priority {
        target: DreamPid,
        priority: bool,
    },
    Exception(dreamvm_bif_traits::ExceptionSpec),
    Link {
        target: DreamPid,
        priority: bool,
        route: PreparedSelectedCallerLinkRoute,
    },
    Unlink {
        target: DreamPid,
        id: u64,
        delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        distribution: Option<dreamvm_process::PreparedSelectedDistUnlinkAdmission>,
    },
    Remove {
        target: DreamPid,
    },
}

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PreparedSelectedCallerLinkRoute {
    Local {
        delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        fallback: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
    },
    Remote(dreamvm_process::PreparedSelectedDistLinkAdmission),
    Immediate(Option<dreamvm_process::PreparedResidentSignalDelivery>),
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedCallerLinkPublication {
    Committed,
    Retry,
    Revoked,
}

/// Ordered trace sources retained by one committed spawn or prepared relationship.
/// No resident word or callback survives outside its existing task purpose.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedRootlessTrace {
    pub(crate) lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    pub(crate) cohorts: [Option<PreparedSelectedRelationshipTrace>; 3],
    pub(crate) next: usize,
    pub(crate) complete: bool,
    pub(crate) relationship: Option<PreparedSelectedCallerRelationship>,
    // These are original call metadata and canonical atom identity only. The
    // input words remain in the interpreter's existing inventoried holder.
    pub(crate) relationship_call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) relationship_result: Option<dreamvm_term::AtomIndex>,
    pub(crate) relationship_settled: bool,
    pub(crate) relationship_revoked: bool,
    pub(crate) route_sources: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) retired: bool,
    pub(crate) terminal_incident: Option<crate::host_attachment::HostPanic>,
    pub(crate) port_birth: Option<dreamvm_trace::registry::PreparedSelectedPortTraceBirth>,
    pub(crate) port_call: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    pub(crate) port_trace_phase: SelectedPortBirthTracePhase,
    pub(crate) port_start: Option<PendingSelectedPortStart>,
    // Preadmitted endpoint of this exact accepted start, moved to the original
    // terminal link cohort if its caller exits before Live publication.
    pub(crate) start_exit: Vec<PreparedPortExitEndpoint>,
}

#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedPortStart {
    pub(crate) identity: Option<dreamvm_port::DetachedPreparedPortOpenIdentity>,
    pub(crate) handle: Option<tokio::runtime::Handle>,
    pub(crate) armed: Option<dreamvm_interp::ArmedResidentPortSettlementRequest>,
    pub(crate) caller: DreamPid,
    pub(crate) resume_ip: usize,
    pub(crate) out: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) linked: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedPortTraceRoute>,
    pub(crate) error: Option<dreamvm_port::ResidentPortOpenError>,
    pub(crate) host_panicked: bool,
    pub(crate) incident: Option<crate::host_attachment::HostPanic>,
}

#[cfg(feature = "beam")]
impl PendingSelectedPortStart {
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.incident.take();
        if let Some(armed) = self.armed.take() {
            retain_first_panic(armed.retire(), &mut first);
        }
        for event in [self.out.take(), self.linked.take()].into_iter().flatten() {
            retain_first_panic(event.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.identity.take()))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.handle.take()))),
            &mut first,
        );
        for route in std::mem::take(&mut self.routes) {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route.destination))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route.program))),
                &mut first,
            );
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedPortBirthTracePhase {
    None,
    Unpublished,
    Published,
    StartPrefix,
    StartHost,
    StartOut,
    AwaitStartOut { resume_ip: usize },
    StartComplete,
    StartFinalizing,
}

#[cfg(feature = "beam")]
impl PendingSelectedRootlessTrace {
    pub(crate) fn has_accepted_port_start_endpoint(&self) -> bool {
        !self.start_exit.is_empty()
            && matches!(
                self.port_trace_phase,
                SelectedPortBirthTracePhase::AwaitStartOut { .. }
                    | SelectedPortBirthTracePhase::StartComplete
                    | SelectedPortBirthTracePhase::StartFinalizing
            )
    }

    pub(crate) fn port_birth(
        birth: dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
        cohort: Option<PreparedSelectedRelationshipTrace>,
        call: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    ) -> Self {
        Self {
            lifecycle: None,
            cohorts: [cohort, None, None],
            next: 0,
            complete: false,
            relationship: None,
            relationship_call: None,
            relationship_result: None,
            relationship_settled: false,
            relationship_revoked: false,
            route_sources: Vec::new(),
            retired: false,
            terminal_incident: None,
            port_birth: Some(birth),
            port_call: call,
            port_trace_phase: SelectedPortBirthTracePhase::Unpublished,
            port_start: None,
            start_exit: Vec::new(),
        }
    }

    pub(crate) fn start_waiter(
        resume_ip: usize,
        start_exit: Vec<PreparedPortExitEndpoint>,
    ) -> Self {
        Self {
            lifecycle: None,
            cohorts: [None, None, None],
            next: 0,
            complete: false,
            relationship: None,
            relationship_call: None,
            relationship_result: None,
            relationship_settled: false,
            relationship_revoked: false,
            route_sources: Vec::new(),
            retired: false,
            terminal_incident: None,
            port_birth: None,
            port_call: None,
            port_trace_phase: SelectedPortBirthTracePhase::AwaitStartOut { resume_ip },
            port_start: None,
            start_exit,
        }
    }

    pub(crate) fn start_admission_refusal(
        birth: dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
        open: Option<PreparedSelectedRelationshipTrace>,
        entering: Option<PreparedSelectedRelationshipTrace>,
        call: dreamvm_interp::ResidentPortSettlementRequest,
        start: PendingSelectedPortStart,
    ) -> Self {
        let mut pending = Self::port_birth(birth, open, Some(call));
        pending.cohorts[1] = entering;
        pending.port_start = Some(start);
        pending
    }

    pub(crate) fn needs_trace_lifecycle_progress(&self) -> bool {
        self.lifecycle.is_some()
            || (self.complete
                && self.retired
                && self.relationship.is_none()
                && self.relationship_call.is_none()
                && self.terminal_incident.is_none())
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.terminal_incident.take();
        if let Some(start) = self.port_start.take() {
            retain_first_panic(start.retire(), &mut first);
        }
        if let Some(birth) = self.port_birth.take() {
            retain_first_panic(birth.retire(), &mut first);
        }
        if let Some(call) = self.port_call.take() {
            retain_first_panic(call.retire(), &mut first);
        }
        for cohort in &mut self.cohorts {
            if let Some(cohort) = cohort.take() {
                retain_first_panic(cohort.retire(), &mut first);
            }
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.relationship.take())
            })),
            &mut first,
        );
        for route in std::mem::take(&mut self.route_sources) {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route.destination))),
                &mut first,
            );
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.relationship_call.take());
                drop(self.relationship_result.take());
            })),
            &mut first,
        );
        drop(self.lifecycle.take());
        first.map_or(Ok(()), Err)
    }
}

/// Prepared unpublished spawn sources held by the original LocalSpawn seat.
/// Terminal takeover leaves its interpreter input holder untouched. Output
/// words are not retained here; they remain ordinary unpublished arena words.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedRevokedSpawn {
    pub(crate) trace: PendingSelectedRootlessTrace,
    pub(crate) trace_arguments: Option<dreamvm_term::OwnedTerm>,
    pub(crate) reply_tag: Option<dreamvm_term::OwnedTerm>,
    pub(crate) monitor_tag: Option<dreamvm_term::OwnedTerm>,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) target_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) ordinary_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
    pub(crate) child_trace: Option<dreamvm_trace::registry::PreparedSelectedLinkTraceTarget>,
    pub(crate) unused_intent: Option<dreamvm_process::SpawnIntent>,
    pub(crate) containment: Option<PreparedRunningProcessBifContainment>,
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawn {
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        retain_first_panic(self.trace.retire(), &mut first);
        // Each immutable source retires separately after the invoking lease.
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.trace_arguments.take())
            })),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.reply_tag.take()))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.monitor_tag.take())
            })),
            &mut first,
        );
        for source in self.routes.drain(..) {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                &mut first,
            );
        }
        for source in self.target_routes.drain(..) {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                &mut first,
            );
        }
        for source in self.ordinary_routes.drain(..) {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                &mut first,
            );
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.inheritance.take())
            })),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.child_trace.take())
            })),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.unused_intent.take())
            })),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.containment.take())
            })),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }
}

/// A schedule edge whose route snapshot has not yet been admitted.
/// Only source-free edge data survives refusal; completion remains gated.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedScheduleCapture {
    pub(crate) tracee: DreamPid,
    pub(crate) resume_generation: Option<dreamvm_process::DirectoryGeneration>,
    pub(crate) operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
    pub(crate) mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    pub(crate) scheduler_id: u32,
}

#[cfg(feature = "beam")]
impl PendingSelectedScheduleCapture {
    pub(crate) fn capture(
        &self,
        vm: &dreamvm_bif_erlang::VmRegistries,
    ) -> Result<Option<PendingSelectedScheduleTrace>, ()> {
        let mut event = PendingSelectedScheduleTrace::capture(
            vm,
            &self.tracee,
            self.operation,
            &self.mfa,
            self.scheduler_id,
        )?;
        if let Some(event) = &mut event {
            event.resume_generation = self.resume_generation;
        }
        Ok(event)
    }
}

/// Frozen source-free scheduler edge. Destination admission may retry without
/// resampling the trace sessions, timestamp, or suspended function.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedScheduleTrace {
    pub(crate) prepared: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) tracee: DreamPid,
    pub(crate) resume_generation: Option<dreamvm_process::DirectoryGeneration>,
    pub(crate) operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
    mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    scheduler_id: u32,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    timestamps: Vec<dreamvm_trace::message::TraceTimestampSnapshot>,
}

#[cfg(feature = "beam")]
impl PendingSelectedScheduleTrace {
    /// Retire a cancelled frozen edge after restoring its source lease.
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        if let Some(prepared) = self.prepared.take() {
            retain_first_panic(prepared.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn capture(
        vm: &dreamvm_bif_erlang::VmRegistries,
        tracee: &DreamPid,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: &Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: u32,
    ) -> Result<Option<Self>, ()> {
        let routes = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_schedule_routes(tracee, operation)
            .map_err(|_| ())?;
        if routes.is_empty() {
            return Ok(None);
        }
        let mut timestamps = Vec::new();
        timestamps.try_reserve_exact(routes.len()).map_err(|_| ())?;
        timestamps.extend(routes.iter().map(|route| {
            dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(route.flags))
        }));
        Ok(Some(Self {
            prepared: None,
            tracee: tracee.clone(),
            resume_generation: None,
            operation,
            mfa: mfa.clone(),
            scheduler_id,
            routes,
            timestamps,
        }))
    }

    pub(crate) fn prepare(
        &self,
        state: &mut ProcessState,
        port_table: &mut dreamvm_port::PortTable,
        scheduler_id: Option<u32>,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<PreparedSelectedRelationshipTrace, ()> {
        prepare_selected_rootless_trace_with_modules(
            state,
            Some(port_table),
            Some(&self.tracee),
            &self.routes,
            |index, route| {
                let timestamp = self.timestamps[index];
                dreamvm_process::ResidentCallTraceRecipe::schedule_event(
                    self.tracee.clone(),
                    self.operation,
                    self.mfa.clone(),
                    (route.flags & dreamvm_trace::flags::TRACE_SCHED_NO != 0)
                        .then_some(self.scheduler_id),
                    timestamp,
                )
            },
            scheduler_id,
            port_senders,
        )
    }
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectedGcTraceEdge {
    Start,
    MaxHeap,
    End,
}

/// Exact routes and scalar collection edge retained across publication refusal.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedGcTrace {
    pub(crate) prepared: Option<PreparedSelectedRelationshipTrace>,
    tracee: DreamPid,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    timestamps: Vec<dreamvm_trace::message::TraceTimestampSnapshot>,
    major: bool,
    edge: SelectedGcTraceEdge,
    info: dreamvm_process::inbox::ResidentGcTraceInfo,
}

#[cfg(feature = "beam")]
impl PendingSelectedGcTrace {
    /// Retire a cancelled frozen edge after restoring its source lease.
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        if let Some(prepared) = self.prepared.take() {
            retain_first_panic(prepared.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn capture(
        vm: &dreamvm_bif_erlang::VmRegistries,
        tracee: DreamPid,
        major: bool,
        info: dreamvm_process::inbox::ResidentGcTraceInfo,
    ) -> Result<Self, ()> {
        let routes = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_gc_routes(&tracee)
            .map_err(|_| ())?;
        let mut timestamps = Vec::new();
        timestamps.try_reserve_exact(routes.len()).map_err(|_| ())?;
        timestamps.extend(routes.iter().map(|route| {
            dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(route.flags))
        }));
        Ok(Self {
            prepared: None,
            tracee,
            routes,
            timestamps,
            major,
            edge: SelectedGcTraceEdge::Start,
            info,
        })
    }

    pub(crate) fn finish_collection(&mut self, info: dreamvm_process::inbox::ResidentGcTraceInfo) {
        assert!(
            self.edge != SelectedGcTraceEdge::End,
            "a collection completes once"
        );
        self.advance_edge(SelectedGcTraceEdge::End, info);
    }

    pub(crate) fn max_heap_size(&mut self, info: dreamvm_process::inbox::ResidentGcTraceInfo) {
        assert!(
            self.edge == SelectedGcTraceEdge::Start,
            "a collection admits one prospective allocation"
        );
        self.advance_edge(SelectedGcTraceEdge::MaxHeap, info);
    }

    pub(crate) fn max_heap_size_after_literal_major(
        &mut self,
        info: dreamvm_process::inbox::ResidentGcTraceInfo,
    ) {
        assert!(
            self.major && self.edge == SelectedGcTraceEdge::End,
            "literal OLD admission follows the completed ordinary Major"
        );
        self.advance_edge(SelectedGcTraceEdge::MaxHeap, info);
    }

    pub(crate) fn start_major_collection(
        &mut self,
        info: dreamvm_process::inbox::ResidentGcTraceInfo,
    ) {
        assert!(
            !self.major && self.edge == SelectedGcTraceEdge::End,
            "an unsuccessful Minor precedes its original Full"
        );
        self.major = true;
        self.advance_edge(SelectedGcTraceEdge::Start, info);
    }

    fn advance_edge(
        &mut self,
        edge: SelectedGcTraceEdge,
        info: dreamvm_process::inbox::ResidentGcTraceInfo,
    ) {
        // Only a fully accepted edge can advance on the same frozen routes.
        if let Some(prepared) = self.prepared.take() {
            assert_eq!(
                prepared.cursor,
                prepared.events.len(),
                "a collection waits for its retained trace edge"
            );
        }
        self.edge = edge;
        self.info = info;
        for (timestamp, route) in self.timestamps.iter_mut().zip(&self.routes) {
            *timestamp = dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(
                route.flags,
            ));
        }
    }

    pub(crate) fn prepare(
        &self,
        state: &mut ProcessState,
        port_table: &mut dreamvm_port::PortTable,
        scheduler_id: Option<u32>,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<PreparedSelectedRelationshipTrace, ()> {
        prepare_selected_rootless_trace_with_modules(
            state,
            Some(port_table),
            Some(&self.tracee),
            &self.routes,
            |index, _| {
                dreamvm_process::ResidentCallTraceRecipe::garbage_collection_edge(
                    self.tracee.clone(),
                    match (self.major, self.edge) {
                        (true, SelectedGcTraceEdge::Start) => {
                            dreamvm_process::inbox::ResidentGcTraceOperation::MajorStart
                        }
                        (false, SelectedGcTraceEdge::Start) => {
                            dreamvm_process::inbox::ResidentGcTraceOperation::MinorStart
                        }
                        (true, SelectedGcTraceEdge::End) => {
                            dreamvm_process::inbox::ResidentGcTraceOperation::MajorEnd
                        }
                        (false, SelectedGcTraceEdge::End) => {
                            dreamvm_process::inbox::ResidentGcTraceOperation::MinorEnd
                        }
                        (_, SelectedGcTraceEdge::MaxHeap) => {
                            dreamvm_process::inbox::ResidentGcTraceOperation::MaxHeapSize
                        }
                    },
                    self.info,
                    self.timestamps[index],
                )
            },
            scheduler_id,
            port_senders,
        )
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the exact event joins target, authored role and actual scheduler identity"
)]
pub(crate) fn prepare_selected_relationship_trace(
    state: &mut ProcessState,
    port_table: Option<&mut dreamvm_port::PortTable>,
    tracee: &DreamPid,
    routes: &[dreamvm_trace::registry::SelectedProcTraceRoute],
    operation: dreamvm_process::inbox::ResidentRelationshipTraceOperation,
    target: &DreamPid,
    authored: Option<&OwnedTerm>,
    scheduler_id: Option<u32>,
    port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
) -> Result<PreparedSelectedRelationshipTrace, ()> {
    use dreamvm_process::inbox::ResidentRelationshipTraceTarget as Target;
    prepare_selected_rootless_trace_with_modules(
        state,
        port_table,
        Some(tracee),
        routes,
        |_, route| {
            dreamvm_process::ResidentCallTraceRecipe::relationship_event(
                tracee.clone(),
                operation,
                authored.map_or_else(
                    || Target::Pid(target.clone()),
                    |source| Target::Owned(source.clone()),
                ),
                dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(
                    route.flags,
                )),
            )
        },
        scheduler_id,
        port_senders,
    )
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedSpawnSeqTrace {
    pub(crate) request: PreparedSelectedRelationshipTrace,
    pub(crate) reply: PreparedSelectedRelationshipTrace,
    pub(crate) reply_metadata: dreamvm_process::inbox::ResidentSeqTraceMetadata,
}

/// Detached original trace roles prepared while the inbound event is retained.
#[cfg(feature = "beam")]
pub(crate) struct SelectedInboundDistSpawnTraceRoles {
    pub(crate) request: OwnedTerm,
    pub(crate) label: OwnedTerm,
    pub(crate) metadata: dreamvm_process::ResidentSeqTraceMetadata,
}

/// Allocation-complete trace deliveries and original reply-token custody.
#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedInboundDistSpawnTrace {
    pub(crate) events: PreparedSelectedRelationshipTrace,
    pub(crate) reply_token: dreamvm_process::OwnedSeqTraceToken,
}

/// Prepare the exact wire receive, synthetic reply send, and consumed argument
/// receive before publishing either the private child or a refusal reply.
#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_selected_inbound_dist_spawn_trace(
    state: &mut ProcessState,
    vm: &dreamvm_bif_erlang::VmRegistries,
    roles: &SelectedInboundDistSpawnTraceRoles,
    receiver: dreamvm_resources::SeqTraceSender,
    parent: &DreamPid,
    reference: &DreamRef,
    result: Result<&DreamPid, &erly_symbols::Atom>,
    arguments: Option<&OwnedTerm>,
) -> Result<PreparedSelectedInboundDistSpawnTrace, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;
    let mut events =
        PreparedSelectedRelationshipTrace::try_empty().map_err(|_| Failure::HolderAllocation)?;
    events
        .events
        .try_reserve_exact(3)
        .map_err(|_| Failure::HolderAllocation)?;
    let reference = reference.clone();
    let result = result.cloned().map_err(Clone::clone);
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let tag = builder.atom(erly_symbols::Atom::known("spawn_reply"))?;
        let reference = builder.reference(reference)?;
        let (status, value) = match result {
            Ok(child) => (
                builder.atom(erly_symbols::Atom::known("ok"))?,
                builder.pid(child)?,
            ),
            Err(reason) => (
                builder.atom(erly_symbols::Atom::known("error"))?,
                builder.atom(reason)?,
            ),
        };
        let reply = builder.tuple(&[tag, reference, status, value])?;
        builder.select_result(reply)
    })
    .map_err(|_| Failure::HolderAllocation)?;
    let atoms = state.arc_atom_table();
    let reply = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        state.term_domain_lease(),
        Vec::new(),
        plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    ) {
        Ok((reply, false)) => reply,
        Ok((reply, true)) => {
            if let Some(incident) = retire_selected_send_values(reply) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(Failure::TerminalInstall);
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
            if let Some(incident) = retire_selected_send_values((owned, plan)) {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(Failure::TerminalInstall);
            }
            return Err(Failure::HolderAllocation);
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
            retirement_incident,
        }) => {
            report_running_resident_stateless_build_retirement(
                retirement_incident,
                "distributed spawn trace reply",
            );
            return Err(Failure::TerminalInstall);
        }
    };
    let header = roles.metadata.selected_dist_spawn_header();
    let reply_metadata = header.selected_spawn_reply(receiver.clone());
    if let Some((tracer, recipe)) =
        dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event_for(
            vm,
            receiver.clone(),
            roles.request.clone(),
            header.with_owned_label(roles.label.clone()),
        )
        && let Some(route) = state
            .prepare_resident_delivery_route(&tracer)
            .map_err(|_| Failure::HolderAllocation)?
    {
        let delivery = route
            .prepare_seq_trace_receive(recipe)
            .map_err(|_| Failure::HolderAllocation)?;
        events
            .events
            .push(PreparedSelectedRelationshipTraceEvent::Process(delivery));
    }
    if let Some((tracer, recipe)) = dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
        vm,
        dreamvm_process::ResidentSeqTraceSendReceiver::Pid(parent.clone()),
        reply,
        reply_metadata.clone().with_owned_label(roles.label.clone()),
    )
    .map_err(|source| {
        if let Some(incident) = retire_selected_send_values(source) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Failure::TerminalInstall
    })? && let Some(route) = state
        .prepare_resident_delivery_route(&tracer)
        .map_err(|_| Failure::HolderAllocation)?
    {
        let delivery = route
            .prepare_seq_trace_send(recipe)
            .map_err(|_| Failure::HolderAllocation)?;
        events
            .events
            .push(PreparedSelectedRelationshipTraceEvent::Process(delivery));
    }
    if let Some(arguments) = arguments
        && let Some((tracer, recipe)) =
            dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event_for(
                vm,
                receiver,
                arguments.clone(),
                roles.metadata.clone().with_owned_label(roles.label.clone()),
            )
        && let Some(route) = state
            .prepare_resident_delivery_route(&tracer)
            .map_err(|_| Failure::HolderAllocation)?
    {
        let delivery = route
            .prepare_seq_trace_receive(recipe)
            .map_err(|_| Failure::HolderAllocation)?;
        events
            .events
            .push(PreparedSelectedRelationshipTraceEvent::Process(delivery));
    }
    Ok(PreparedSelectedInboundDistSpawnTrace {
        events,
        reply_token: reply_metadata.with_owned_label(roles.label.clone()),
    })
}

#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)] // Exact request identity and original option role.
pub(crate) fn build_selected_dist_spawn_trace_header(
    state: &ProcessState,
    parent: DreamPid,
    group_leader: DreamPid,
    reference: DreamRef,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: u32,
    options: &OwnedTerm,
) -> Result<OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;
    let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
        let tag = builder.atom(erly_symbols::Atom::known("spawn_request"))?;
        let reference = builder.reference(reference)?;
        let parent = builder.pid(parent)?;
        let leader = builder.pid(group_leader)?;
        let module = builder.atom(module)?;
        let function = builder.atom(function)?;
        let arity = builder.unsigned_integer(u64::from(arity))?;
        let mfa = builder.tuple(&[module, function, arity])?;
        let options = builder.existing(
            roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let request = builder.tuple(&[tag, reference, parent, leader, mfa, options])?;
        builder.select_result(request)
    })
    .map_err(|_| Failure::TerminalInstall)?;
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(1)
        .map_err(|_| Failure::HolderAllocation)?;
    roots.push(options.clone());
    let atoms = state.arc_atom_table();
    match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        state.term_domain_lease(),
        roots,
        plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    ) {
        Ok((built, false)) => Ok(built),
        Ok((built, true)) => {
            if let Some(incident) = retire_selected_send_values(built) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Err(Failure::TerminalInstall)
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
            if let Some(incident) = retire_selected_send_values((owned, plan)) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Err(Failure::HolderAllocation)
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
            retirement_incident,
        }) => {
            report_running_resident_stateless_build_retirement(
                retirement_incident,
                "distributed spawn header",
            );
            Err(Failure::TerminalInstall)
        }
    }
}

#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)] // Original request identities and detached source roles.
pub(crate) fn prepare_selected_dist_spawn_send_trace(
    state: &mut ProcessState,
    vm: &dreamvm_bif_erlang::VmRegistries,
    parent: DreamPid,
    group_leader: DreamPid,
    reference: DreamRef,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: u32,
    destination: erly_symbols::Atom,
    arguments: &OwnedTerm,
    options: &OwnedTerm,
    label: &OwnedTerm,
    metadata: dreamvm_process::inbox::ResidentSeqTraceMetadata,
) -> Result<PreparedSelectedRelationshipTrace, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;
    let mut prepared =
        PreparedSelectedRelationshipTrace::try_empty().map_err(|_| Failure::HolderAllocation)?;
    prepared
        .events
        .try_reserve_exact(2)
        .map_err(|_| Failure::HolderAllocation)?;
    let request = build_selected_dist_spawn_trace_header(
        state,
        parent,
        group_leader,
        reference,
        module,
        function,
        arity,
        options,
    )?;
    for (message, metadata) in [
        (request, metadata.selected_dist_spawn_header()),
        (arguments.clone(), metadata),
    ] {
        if let Some((tracer, recipe)) = dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
            vm,
            dreamvm_process::ResidentSeqTraceSendReceiver::Node(destination.clone()),
            message,
            metadata.with_owned_label(label.clone()),
        )
        .map_err(|source| {
            if let Some(incident) = retire_selected_send_values(source) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Failure::TerminalInstall
        })? && let Some(route) = state
            .prepare_resident_delivery_route(&tracer)
            .map_err(|_| Failure::HolderAllocation)?
        {
            let event = route
                .prepare_seq_trace_send(recipe)
                .map_err(|_| Failure::HolderAllocation)?;
            prepared
                .events
                .push(PreparedSelectedRelationshipTraceEvent::Process(event));
        }
    }
    Ok(prepared)
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the exact local spawn request joins its authored graph and canonical identities before publication"
)]
pub(crate) fn prepare_selected_spawn_seq_trace(
    state: &mut ProcessState,
    vm: &dreamvm_bif_erlang::VmRegistries,
    parent: &DreamPid,
    child: &DreamPid,
    reference: DreamRef,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: usize,
    arguments: OwnedTerm,
    options: Option<OwnedTerm>,
    default_link: bool,
    label: &OwnedTerm,
    metadata: dreamvm_process::inbox::ResidentSeqTraceMetadata,
    group_leader: DreamPid,
    reply_tag: Option<&OwnedTerm>,
    emit_reply: bool,
    asynchronous_reply: bool,
) -> Result<PreparedSelectedSpawnSeqTrace, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure as Failure;
    let mut request_header =
        PreparedSelectedRelationshipTrace::try_empty().map_err(|_| Failure::TerminalInstall)?;
    let mut reply_header =
        PreparedSelectedRelationshipTrace::try_empty().map_err(|_| Failure::TerminalInstall)?;
    let mut request_events = Vec::new();
    let mut reply_events = Vec::new();
    request_events
        .try_reserve_exact(2)
        .map_err(|_| Failure::TerminalInstall)?;
    reply_events
        .try_reserve_exact(2)
        .map_err(|_| Failure::TerminalInstall)?;
    let options_present = options.is_some();
    let root_count = 1 + usize::from(options_present) + usize::from(reply_tag.is_some());
    let tag_index = reply_tag.map(|_| root_count - 1);
    let request_parent = parent.clone();
    let request_reference = reference.clone();
    let request_plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
        let request = builder.atom(erly_symbols::Atom::known("spawn_request"))?;
        let reference = builder.reference(request_reference)?;
        let parent = builder.pid(request_parent)?;
        let group_leader = builder.pid(group_leader)?;
        let module = builder.atom(module)?;
        let function = builder.atom(function)?;
        let arity = builder.unsigned_integer(arity as u64)?;
        let mfa = builder.tuple(&[module, function, arity])?;
        let opts = if options_present {
            builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?
        } else {
            let nil = builder.nil()?;
            if default_link {
                let link = builder.atom(erly_symbols::Atom::known("link"))?;
                builder.cons(link, nil)?
            } else {
                nil
            }
        };
        let tag = if let Some(index) = tag_index {
            builder.existing(
                roots
                    .get(index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?
        } else {
            builder.atom(erly_symbols::Atom::known("spawn_reply"))?
        };
        let arguments = builder.existing(
            roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let request = builder.tuple(&[
            request,
            reference,
            parent,
            group_leader,
            mfa,
            opts,
            tag,
            arguments,
        ])?;
        builder.select_result(request)
    })
    .map_err(|_| Failure::TerminalInstall)?;
    let mut owned = Vec::new();
    owned
        .try_reserve_exact(root_count)
        .map_err(|_| Failure::TerminalInstall)?;
    owned.push(arguments);
    owned.extend(options);
    owned.extend(reply_tag.cloned());
    let atoms = state.arc_atom_table();
    let request = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        state.term_domain_lease(),
        owned,
        request_plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    ) {
        Ok((built, incident)) => {
            report_running_resident_stateless_build_retirement(incident, "spawn sequence request");
            built
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
            if let Some(incident) = retire_selected_send_values((owned, plan)) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(Failure::TerminalInstall);
        }
        Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
            retirement_incident,
        }) => {
            report_running_resident_stateless_build_retirement(
                retirement_incident,
                "spawn sequence request refusal",
            );
            return Err(Failure::TerminalInstall);
        }
    };
    let reply = if emit_reply {
        let reply_child = child.clone();
        let reply_tag_present = reply_tag.is_some();
        let reply_plan =
            PreparedTermBuildPlan::build(usize::from(reply_tag_present), move |builder, roots| {
                let tag = if reply_tag_present {
                    builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?
                } else {
                    builder.atom(erly_symbols::Atom::known("spawn_reply"))?
                };
                let reference = builder.reference(reference)?;
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let child = builder.pid(reply_child)?;
                let reply = builder.tuple(&[tag, reference, ok, child])?;
                builder.select_result(reply)
            })
            .map_err(|_| Failure::TerminalInstall)?;
        let mut reply_owned = Vec::new();
        reply_owned
            .try_reserve_exact(usize::from(reply_tag_present))
            .map_err(|_| Failure::HolderAllocation)?;
        reply_owned.extend(reply_tag.cloned());
        let reply = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            state.term_domain_lease(),
            reply_owned,
            reply_plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok((built, incident)) => {
                report_running_resident_stateless_build_retirement(
                    incident,
                    "spawn sequence reply",
                );
                built
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                if let Some(incident) = retire_selected_send_values((owned, plan)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(Failure::TerminalInstall);
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident,
            }) => {
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "spawn sequence reply refusal",
                );
                return Err(Failure::TerminalInstall);
            }
        };
        Some(reply)
    } else {
        None
    };
    let reply_metadata = metadata.selected_spawn_reply(child.clone());
    for (ordinal, (events, message, token_metadata, receiver)) in [
        (&mut request_events, Some(request), metadata, child),
        (&mut reply_events, reply, reply_metadata.clone(), parent),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(message) = message else {
            continue;
        };
        if let Some((tracer, recipe)) = dreamvm_bif_erlang::seq_trace::prepare_selected_send_event(
            vm,
            dreamvm_process::ResidentSeqTraceSendReceiver::Pid(receiver.clone()),
            message.clone(),
            token_metadata.clone().with_owned_label(label.clone()),
        )
        .map_err(|sources| {
            if let Some(incident) = retire_selected_send_values(sources) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Failure::TerminalInstall
        })? && let Some(route) = state
            .prepare_resident_delivery_route(&tracer)
            .map_err(|_| Failure::TerminalInstall)?
        {
            let delivery = route
                .prepare_seq_trace_send(recipe)
                .map_err(|_| Failure::TerminalInstall)?;
            events.push(PreparedSelectedRelationshipTraceEvent::Process(delivery));
        }
        if !(ordinal == 1 && asynchronous_reply)
            && let Some((tracer, recipe)) =
                dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                    vm,
                    receiver,
                    message,
                    token_metadata.with_owned_label(label.clone()),
                )
            && let Some(route) = state
                .prepare_resident_delivery_route(&tracer)
                .map_err(|_| Failure::TerminalInstall)?
        {
            let delivery = route
                .prepare_seq_trace_receive(recipe)
                .map_err(|_| Failure::TerminalInstall)?;
            events.push(PreparedSelectedRelationshipTraceEvent::Process(delivery));
        }
    }
    request_header.events = request_events;
    reply_header.events = reply_events;
    Ok(PreparedSelectedSpawnSeqTrace {
        request: request_header,
        reply: reply_header,
        reply_metadata,
    })
}

#[cfg(feature = "beam")]
pub(crate) trait SelectedRootlessTraceRoute {
    const PORT_SUBJECT: bool;
    fn session_id(&self) -> u64;
    fn destination(&self) -> &dreamvm_trace::registry::SelectedTraceDestination;
    fn flags(&self) -> u32;
}

#[cfg(feature = "beam")]
impl SelectedRootlessTraceRoute for dreamvm_trace::registry::SelectedProcTraceRoute {
    const PORT_SUBJECT: bool = false;

    fn session_id(&self) -> u64 {
        self.session_id
    }

    fn destination(&self) -> &dreamvm_trace::registry::SelectedTraceDestination {
        &self.destination
    }

    fn flags(&self) -> u32 {
        self.flags
    }
}

#[cfg(feature = "beam")]
impl SelectedRootlessTraceRoute for dreamvm_trace::registry::SelectedPortTraceRoute {
    const PORT_SUBJECT: bool = true;

    fn session_id(&self) -> u64 {
        self.session_id
    }

    fn destination(&self) -> &dreamvm_trace::registry::SelectedTraceDestination {
        &self.destination
    }

    fn flags(&self) -> u32 {
        self.flags
    }
}

#[cfg(feature = "beam")]
pub(crate) fn admitted_port_trace_clock(
    mode: u32,
) -> dreamvm_trace::message::TraceTimestampSnapshot {
    use dreamvm_trace::{flags, message::TraceTimestampSnapshot as Clock};
    match mode {
        flags::TRACE_TS_NOW => Clock::Now {
            mega_seconds: 0,
            seconds: 0,
            microseconds: 0,
        },
        flags::TRACE_TS_MONOTONIC => Clock::Monotonic(0),
        flags::TRACE_TS_STRICT_MONOTONIC => Clock::StrictMonotonic { time: 0, unique: 0 },
        _ => Clock::None,
    }
}

#[cfg(feature = "beam")]
pub(crate) fn port_trace_clock_admission_length(mode: u32) -> usize {
    use dreamvm_trace::flags;
    match mode {
        flags::TRACE_TS_NOW => 8,
        flags::TRACE_TS_MONOTONIC => 2,
        flags::TRACE_TS_STRICT_MONOTONIC => 6,
        _ => 0,
    }
}

#[cfg(feature = "beam")]
pub(crate) fn encode_port_trace_clock(
    clock: dreamvm_trace::message::TraceTimestampSnapshot,
) -> ([u8; 35], usize) {
    fn integer(output: &mut [u8; 35], cursor: &mut usize, value: i64) {
        if let Ok(value) = u8::try_from(value) {
            output[*cursor..*cursor + 2].copy_from_slice(&[97, value]);
            *cursor += 2;
        } else if let Ok(value) = i32::try_from(value) {
            output[*cursor] = 98;
            output[*cursor + 1..*cursor + 5].copy_from_slice(&value.to_be_bytes());
            *cursor += 5;
        } else {
            let magnitude = value.unsigned_abs();
            let length = ((64 - magnitude.leading_zeros()) as usize).div_ceil(8);
            output[*cursor..*cursor + 3].copy_from_slice(&[110, length as u8, u8::from(value < 0)]);
            output[*cursor + 3..*cursor + 3 + length]
                .copy_from_slice(&magnitude.to_le_bytes()[..length]);
            *cursor += 3 + length;
        }
    }
    use dreamvm_trace::message::TraceTimestampSnapshot as Clock;
    let mut output = [0; 35];
    let mut cursor = 0;
    match clock {
        Clock::None => {}
        Clock::Now {
            mega_seconds,
            seconds,
            microseconds,
        } => {
            output[..2].copy_from_slice(&[104, 3]);
            cursor = 2;
            for value in [mega_seconds, seconds, microseconds] {
                integer(&mut output, &mut cursor, value);
            }
        }
        Clock::Monotonic(value) => integer(&mut output, &mut cursor, value),
        Clock::StrictMonotonic { time, unique } => {
            output[..2].copy_from_slice(&[104, 2]);
            cursor = 2;
            integer(&mut output, &mut cursor, time);
            integer(&mut output, &mut cursor, unique);
        }
    }
    (output, cursor)
}

/// Complete only an unpublished call or terminal Port clock after encoding.
/// The original mode survives retries; accepted frames never return here.
#[cfg(feature = "beam")]
pub(crate) fn complete_unpublished_call_port_clock(
    parts: &mut dreamvm_process::inbox::ResidentTracePortParts,
) -> Option<(usize, [u8; 35], usize)> {
    use dreamvm_process::inbox::ResidentTracePortParts as Parts;
    use dreamvm_trace::{flags, message::TraceTimestampSnapshot as Clock};
    let timestamp = match parts {
        Parts::Call { timestamp, .. }
        | Parts::ReturnFrom { timestamp, .. }
        | Parts::ReturnTo { timestamp, .. }
        | Parts::ExceptionFrom { timestamp, .. } => timestamp,
        _ => return None,
    };
    let mode = match timestamp {
        Clock::None => return None,
        Clock::Now { .. } => flags::TRACE_TS_NOW,
        Clock::Monotonic(_) => flags::TRACE_TS_MONOTONIC,
        Clock::StrictMonotonic { .. } => flags::TRACE_TS_STRICT_MONOTONIC,
    };
    let (_, original_length) = encode_port_trace_clock(*timestamp);
    *timestamp = dreamvm_trace::message::snapshot_timestamp(mode);
    let (suffix, length) = encode_port_trace_clock(*timestamp);
    Some((original_length, suffix, length))
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedPortLifecycleTrace<'a> {
    Schedule {
        entering: bool,
        location: dreamvm_process::inbox::ResidentPortScheduleWhere,
    },
    SendMessage {
        receiver: &'a DreamPid,
        message: &'a OwnedTerm,
        recipient_exists: bool,
    },
    SendConnected {
        receiver: &'a DreamPid,
    },
    Receive {
        message: &'a OwnedTerm,
    },
    SendClosed {
        receiver: &'a DreamPid,
    },
    Process {
        operation: &'a erly_symbols::Atom,
        peer: &'a DreamPid,
    },
    Name {
        operation: &'a erly_symbols::Atom,
        name: &'a erly_symbols::Atom,
    },

    Closed {
        reason: &'a OwnedTerm,
    },
    Open {
        owner: &'a DreamPid,
        driver: &'a erly_symbols::Atom,
    },
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "original event and captured Port home routes retain distinct roles"
)]
pub(crate) fn prepare_selected_port_lifecycle_trace(
    state: &mut ProcessState,
    table: &mut dreamvm_port::PortTable,
    port: &dreamvm_term::Port,
    routes: &[dreamvm_trace::registry::SelectedPortTraceRoute],
    event: SelectedPortLifecycleTrace<'_>,
    scheduler_id: Option<u32>,
    port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
) -> Result<PreparedSelectedRelationshipTrace, ()> {
    prepare_selected_rootless_trace_with_modules(
        state,
        Some(table),
        None,
        routes,
        |_, route| {
            let timestamp = admitted_port_trace_clock(dreamvm_trace::flags::ts_type(route.flags));
            match &event {
                SelectedPortLifecycleTrace::Schedule { entering, location } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_schedule(
                        port.clone(),
                        erly_symbols::Atom::known(if *entering { "in" } else { "out" }),
                        location.clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::Receive { message } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_receive(
                        port.clone(),
                        (*message).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::SendMessage {
                    receiver,
                    message,
                    recipient_exists,
                } => dreamvm_process::ResidentCallTraceRecipe::port_send_message_with_recipient(
                    port.clone(),
                    (*receiver).clone(),
                    (*message).clone(),
                    *recipient_exists,
                    timestamp,
                ),
                SelectedPortLifecycleTrace::SendConnected { receiver } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_send_connected(
                        port.clone(),
                        (*receiver).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::SendClosed { receiver } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_send_closed(
                        port.clone(),
                        (*receiver).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::Process { operation, peer } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_process_event(
                        port.clone(),
                        (*operation).clone(),
                        (*peer).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::Name { operation, name } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_name_event(
                        port.clone(),
                        (*operation).clone(),
                        (*name).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::Closed { reason } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_closed(
                        port.clone(),
                        (*reason).clone(),
                        timestamp,
                    )
                }
                SelectedPortLifecycleTrace::Open { owner, driver } => {
                    dreamvm_process::ResidentCallTraceRecipe::port_open(
                        port.clone(),
                        (*owner).clone(),
                        (*driver).clone(),
                        timestamp,
                    )
                }
            }
        },
        scheduler_id,
        port_senders,
    )
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "original route recipe and captured home senders retain distinct roles"
)]
pub(crate) fn prepare_selected_rootless_trace_with_modules<Route: SelectedRootlessTraceRoute>(
    state: &mut ProcessState,
    mut port_table: Option<&mut dreamvm_port::PortTable>,
    _tracee: Option<&DreamPid>,
    routes: &[Route],
    mut recipe: impl FnMut(usize, &Route) -> dreamvm_process::ResidentCallTraceRecipe,
    scheduler_id: Option<u32>,
    port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
) -> Result<PreparedSelectedRelationshipTrace, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination as Destination;
    let mut header = PreparedSelectedRelationshipTrace::try_empty()?;
    let mut clock_modes = Vec::new();
    if Route::PORT_SUBJECT
        && routes
            .iter()
            .any(|route| dreamvm_trace::flags::ts_type(route.flags()) != 0)
    {
        clock_modes
            .try_reserve_exact(routes.len())
            .map_err(|_| ())?;
    }
    let mut events = Vec::new();
    let mut payloads = Vec::new();
    events.try_reserve_exact(routes.len()).map_err(|_| ())?;
    payloads.try_reserve_exact(routes.len()).map_err(|_| ())?;
    let mut work_charged = 0usize;
    for (index, route) in routes.iter().enumerate() {
        let recipe = recipe(index, route);
        let clock_mode = if recipe.selected_port_tracee().is_some() {
            dreamvm_trace::flags::ts_type(route.flags())
        } else {
            0
        };
        if let Destination::Module {
            module,
            state: source,
        } = route.destination()
            && module.as_str() != "erl_tracer"
        {
            let scheduler_id = scheduler_id.ok_or(())?;
            events.push(PreparedSelectedRelationshipTraceEvent::Module(
                crate::selected_tracer_event::SelectedTracerEvent::new(
                    module.clone(),
                    source.clone(),
                    recipe.into_selected_port_parts(),
                    route.flags(),
                    scheduler_id,
                )
                .with_session_id(route.session_id()),
            ));
            if clock_modes.capacity() != 0 {
                clock_modes.push(0);
            }
            continue;
        }
        let global_destination;
        let destination_source = if port_senders.is_some() {
            global_destination = selected_builtin_port_lifecycle_destination(
                route.destination(),
                recipe.selected_tracee(),
                port_table.as_deref(),
            )?;
            let Some(destination) = global_destination.as_ref() else {
                continue;
            };
            destination
        } else {
            route.destination()
        };
        let Some(destination) = (if port_senders.is_some() {
            Some(destination_source.clone())
        } else {
            selected_builtin_tracer_destination(
                destination_source,
                recipe.selected_tracee(),
                port_table.as_deref(),
            )?
        }) else {
            continue;
        };
        if let Destination::Port(tracer) = &destination
            && recipe
                .selected_port_tracee()
                .is_some_and(|tracee| tracee == tracer)
        {
            continue;
        }
        match destination {
            Destination::Process(tracer) => {
                let Some(route) = state.prepare_resident_delivery_route(&tracer)? else {
                    continue;
                };
                events.push(PreparedSelectedRelationshipTraceEvent::Process(
                    route.prepare_call_trace(recipe).map_err(|_| ())?,
                ));
                if clock_modes.capacity() != 0 {
                    clock_modes.push(clock_mode);
                }
            }
            Destination::Port(port) => {
                let table = port_table.as_deref().ok_or(())?;
                let home = table.selected_port_home(&port).map_err(|_| ())?.ok_or(())?;
                let remote_sender = if home != table.original_home() {
                    Some(
                        port_senders
                            .and_then(|senders| senders.get(home))
                            .ok_or(())?
                            .clone(),
                    )
                } else {
                    None
                };
                let mut event = crate::task::PendingSelectedPortTrace::new(
                    port,
                    recipe.into_selected_port_parts(),
                );
                work_charged =
                    work_charged.saturating_add(event.prepare_relationship_before_publication()?);
                if clock_modes.capacity() != 0 {
                    clock_modes.push(clock_mode);
                }
                if let Some(sender) = remote_sender {
                    let frame =
                        dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                            port: event.port.clone(),
                            domain: table.identity_domain().clone(),
                            payload: event.ready.take(),
                            encoded: [event.first.take(), event.second.take(), event.third.take()],
                            parts: Some(event.parts),
                            completion: None,
                        };
                    events.push(PreparedSelectedRelationshipTraceEvent::RoutedPort {
                        sender,
                        frame: Some(frame),
                    });
                    continue;
                }
                payloads.push((
                    event.port.clone(),
                    event
                        .ready
                        .take()
                        .expect("a prepared relationship owns its complete frame"),
                ));
                events.push(PreparedSelectedRelationshipTraceEvent::Port(event));
            }
            Destination::Module { .. } => unreachable!("the built-in tracer resolves its endpoint"),
        }
    }
    let ports = if payloads.is_empty() {
        None
    } else {
        Some(
            port_table
                .as_mut()
                .ok_or(())?
                .prepare_selected_trace_port_batch(payloads)
                .map_err(|_| ())?,
        )
    };
    header.events = events;
    header.clock_modes = clock_modes;
    header.ports = ports;
    header.work_charged = work_charged;
    Ok(header)
}

#[cfg(feature = "beam")]
pub(crate) fn publish_selected_relationship_trace(
    owner: &mut impl dreamvm_process::ResidentOwner,
    mut port_table: Option<&mut dreamvm_port::PortTable>,
    prepared: PreparedSelectedRelationshipTrace,
) -> std::thread::Result<()> {
    assert!(
        prepared
            .events
            .iter()
            .all(|event| !matches!(event, PreparedSelectedRelationshipTraceEvent::Module(_))),
        "module callbacks settle outside resident ownership"
    );
    let PreparedSelectedRelationshipTraceState {
        events, mut ports, ..
    } = prepared.into_state();
    for event in events {
        match event {
            PreparedSelectedRelationshipTraceEvent::Complete => {}
            PreparedSelectedRelationshipTraceEvent::RoutedPort { .. } => {
                unreachable!("sibling lifecycle frames settle through original postlease head")
            }
            PreparedSelectedRelationshipTraceEvent::Module(_) => {
                unreachable!("module callbacks settle outside resident ownership")
            }
            PreparedSelectedRelationshipTraceEvent::Process(delivery) => {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)?;
            }
            PreparedSelectedRelationshipTraceEvent::Port(event) => {
                let delivered = ports
                    .as_mut()
                    .expect("prepared relationship frames retain their port batch")
                    .commit_next(
                        port_table
                            .as_mut()
                            .expect("a prepared port trace retains its exact table"),
                    )
                    .expect("one relationship frame owns one admitted port seat");
                if delivered {
                    event.finish_after_port_commit()?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "beam")]
impl PreparedSelectedRelationshipTraceEvent {
    fn assert_detached_terminal_field_contract(&self) {
        match self {
            Self::Complete => {}
            Self::Module(event) => {
                let _: &crate::selected_tracer_event::SelectedTracerEvent = event;
            }
            Self::Process(delivery) => {
                let _: &dreamvm_process::PreparedResidentSignalDelivery = delivery;
            }
            Self::Port(event) => {
                let _: &crate::task::PendingSelectedPortTrace = event;
            }
            Self::RoutedPort { sender, frame } => {
                let _: &dreamvm_node_substrate::HostOpSender = sender;
                let _: &Option<
                    dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame,
                > = frame;
            }
        }
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedRelationshipTrace {
    pub(crate) fn assert_detached_terminal_field_contract(&self) {
        let Self { storage } = self;
        let _: &Vec<PreparedSelectedRelationshipTraceState> = storage;
        let _: fn(&PreparedSelectedRelationshipTraceState) =
            PreparedSelectedRelationshipTraceState::assert_detached_terminal_field_contract;
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedRelationshipTraceState {
    fn assert_detached_terminal_field_contract(&self) {
        let Self {
            cursor,
            events,
            ports,
            work_charged,
            clock_modes,
        } = self;
        let _: &usize = cursor;
        let _: &Vec<PreparedSelectedRelationshipTraceEvent> = events;
        let _: &Option<dreamvm_port::PreparedSelectedTracePortBatch> = ports;
        let _: &usize = work_charged;
        let _: &Vec<u32> = clock_modes;
        let _: fn(&PreparedSelectedRelationshipTraceEvent) =
            PreparedSelectedRelationshipTraceEvent::assert_detached_terminal_field_contract;
    }
}
