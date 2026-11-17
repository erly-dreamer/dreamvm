//! Mailbox publication and staged drain: installing selected messages into resident inboxes.

#[cfg(not(feature = "beam"))]
use super::root_authority::NativeSelectedZeroRoots;
use crate::process_kernel::*;

/// Why one root-free terminal plan could not become a heap-independent value.
#[cfg(feature = "beam")]
#[derive(Debug)]
pub(crate) enum RunningOwnedTermBuildFailure {
    BuildPlan,
    RootMap,
    RootInventory,
    Preparation,
    Build,
    Detach,
}

/// Why a selected destination-owned message could not become visible.
///
/// Every failure occurs before the inbox publication terminal. A reservation
/// is cancelled while it is still current, and the destination process keeps
/// its exact Store membership.
#[cfg(feature = "beam")]
#[derive(Debug)]
pub(crate) enum ResidentMailboxPublicationFailure {
    Resident,
    NativeOwner,
    RustHostOwner,
    UnsupportedExecution,
    OutputAllocation,
    /// An earlier visible arrival still owns its receiver trace terminal.
    TracePending,
    Reservation,
    RootInventory,
    RootScratchAllocation,
    ImportPreparation,
    HeapInstallAllocation,
    HeapInstall,
    UnsupportedToken,
}

#[cfg(feature = "beam")]
impl ResidentMailboxPublicationFailure {
    /// Whether the same publication can succeed once the owner makes progress
    /// or memory frees, as opposed to a structural refusal of this owner.
    pub(crate) const fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::OutputAllocation
                | Self::TracePending
                | Self::Reservation
                | Self::RootInventory
                | Self::RootScratchAllocation
                | Self::ImportPreparation
                | Self::HeapInstallAllocation
        )
    }
}

/// Owner-side result of one selected mailbox publication.
#[cfg(feature = "beam")]
#[derive(Debug)]
pub(crate) struct ResidentMailboxPublicationOutcome {
    pub(crate) target: DreamPid,
    pub(crate) retirement_incident: bool,
}

/// Phase-aware result of one selected file-device apply-result publication.
#[cfg(feature = "beam")]
pub(crate) enum SelectedDeviceApplyPublication {
    /// Destination admission or allocation refused before source consumption.
    Retry,
    /// The destination disappeared before any mailbox publication.
    Absent {
        /// Retirement of the temporary immutable roles reported an incident.
        retirement_incident: bool,
    },
    /// A structural prepublication failure consumed the temporary attempt.
    Fatal {
        /// Exact failed publication phase.
        failure: ResidentMailboxPublicationFailure,
        /// Retirement of the temporary immutable roles reported an incident.
        retirement_incident: bool,
    },
    /// The mailbox message became visible exactly once.
    Published {
        /// Committed destination and temporary-role retirement observation.
        outcome: ResidentMailboxPublicationOutcome,
        /// A resident membership failure observed after mailbox publication.
        postcommit_failure: Option<ResidentSeatError>,
    },
}

/// Result of one reservation-held off-VM channel-alias publication.
#[cfg(feature = "beam")]
pub(crate) enum SelectedInboundChannelAliasPublication {
    /// The alias disappeared before its exact route could be reserved.
    Missing,
    /// A precommit capacity gate retained the original distribution front.
    Retry,
    /// The token retired and the one-shot destination was consumed exactly once.
    Installed {
        /// The temporary owner swap retired a contained destructor panic.
        retirement_incident: bool,
    },
    /// A terminal qualification, owner, or callback failure was contained.
    Fatal {
        /// The temporary owner swap reported a contained retirement incident.
        retirement_incident: bool,
        /// First destructor or destination callback panic, when one occurred.
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Whether a folded introspection request may open live owner service.
#[derive(Clone, Copy)]
pub(crate) enum ResidentStagedDrainIntent {
    Service,
    #[cfg(feature = "beam")]
    RequiredInboxPrefix,
    OwnerExit,
    #[cfg(feature = "beam")]
    RetainedLoadBinaryControl,
}

/// Owner-side result of consuming one selected arrival front.
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentStagedDrainOutcome {
    /// The exact resident no longer exists.
    Missing,
    /// No admitted entries remained after the owner-side drain.
    Drained {
        /// At least one committed source retired a contained external owner.
        retirement_incident: bool,
    },
    /// An ordered signal prefix owns service before the arrival suffix.
    ///
    /// The guarded arrival suffix remains untouched. The owner must service
    /// the accepted signal before redriving arrival. An active receive
    /// candidate resumes through the same Service before ordinary folds.
    SignalBoundary {
        /// At least one committed prefix source retired a contained owner.
        retirement_incident: bool,
    },
    /// The exact staged same-owner row belongs to an active queue conversion
    /// prefix and must stay at the FIFO front until its conversion commits.
    #[cfg(feature = "beam")]
    MessageQueueDataConversionRequired,
    /// A rooted native front remains parked without a retry wake.
    Parked,
    /// The process has not activated its execution and retains the full front.
    PendingSpawn,
    /// A one-way source or destination failure requires one contained close.
    Fatal(ResidentRootlessStagedFatalContainment),
}

#[cfg(feature = "beam")]
pub(crate) enum ResidentStagedDrainTransaction {
    Discarded {
        source: StagedEntry,
    },
    Drained {
        retirement_incident: bool,
    },
    SignalBoundary {
        retirement_incident: bool,
    },
    MessageQueueDataConversionRequired,
    Parked,
    OwnedSystemTaskAccepted {
        obsolete_failure: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    NativeSystemTaskRejected {
        retired: dreamvm_process::RetiredSelectedSystemTaskRequest,
    },
    NativeIntrospectRejected {
        retired: dreamvm_process::RetiredSelectedIntrospectRequest,
    },
    Fatal(ResidentRootlessStagedFatalContainment),
}

/// One visible receiver event whose ordered trace cohort is still private.
/// Its process-owned bookmark remains installed until every route commits.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedReceiveTraceBatch {
    pub(crate) bookmark: dreamvm_process::inbox::SelectedInboxMessageBookmark,
    pub(crate) routes: Vec<Option<PendingSelectedReceiveTraceRoute>>,
    pub(crate) next_route: usize,
    pub(crate) port_batch: Option<dreamvm_port::PreparedSelectedTracePortBatch>,
    pub(crate) filters: Option<PendingSelectedReceiveTraceFilters>,
}

#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingSelectedReceiveTraceRoute {
    Process(dreamvm_process::PreparedResidentSignalDelivery),
    Port(crate::task::PendingSelectedPortTrace),
    RoutedPort(crate::task::PendingRoutedPortTrace),
    Custom(crate::selected_tracer_event::SelectedTracerEvent),
}

#[cfg(feature = "beam")]
impl PendingSelectedReceiveTraceBatch {
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        for route in self.routes.into_iter().flatten() {
            let result = match route {
                PendingSelectedReceiveTraceRoute::Custom(event) => event.retire(),
                route => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route))),
            };
            retain_first_panic(result, &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.port_batch))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.filters))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }
}

#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedReceiveTraceService {
    None,
    Completed,
    Pending,
    Fatal(ResidentRootlessStagedFatalContainment),
}

#[cfg(feature = "beam")]
// Move the prepared batch directly into its original publication owner.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedReceiveTracePreparation {
    Pending,
    Ready(PendingSelectedReceiveTraceBatch),
    Fatal,
}

/// Prepare one visible event under its resident heap owner. This works for
/// BEAM, taskless, and RustHost residents without lending a heap word beyond
/// the scope or publishing a trace before the complete cohort is admitted.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the required retirement sink returns detach custody to the outer resident loan owner"
)]
pub(crate) fn prepare_selected_receive_trace_batch(
    state: &ProcessState,
    process: &mut dreamvm_process::Process,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    port_table: Option<&dreamvm_port::PortTable>,
    scheduler_id: Option<u32>,
    filtered: Option<&PendingSelectedReceiveTraceFilters>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> SelectedReceiveTracePreparation {
    use dreamvm_trace::registry::SelectedTraceDestination;

    let Some(holder) = process.selected_receive_trace_holder() else {
        return SelectedReceiveTracePreparation::Pending;
    };
    if holder.batch_prepared && filtered.is_none() {
        return SelectedReceiveTracePreparation::Pending;
    }
    if holder.routes.iter().any(|route| {
        matches!(&route.destination, SelectedTraceDestination::Port(_)) && port_table.is_none()
    }) {
        return SelectedReceiveTracePreparation::Pending;
    }
    if holder.message_source.is_none() {
        let source = match process
            .detach_selected_receive_trace_message(heap_scope, term_lease, retirement)
        {
            Ok(Some(source)) => source,
            Ok(None) => unreachable!("one observed receive holder remains installed"),
            Err(dreamvm_gc::ProcessOwnedTermDetachFailure::Cohort(
                dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                    dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure
                    | dreamvm_term::RegionSetFragmentDetachRejection::Fragment(
                        dreamvm_term::FragmentBuildRejection::ManifestStorage,
                    ),
                ),
            ))
            | Err(dreamvm_gc::ProcessOwnedTermDetachFailure::Cohort(
                dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Publication(
                    dreamvm_term::OwnedTermPublicationRejection::Roots(
                        dreamvm_term::SharedRootPublicationRejection::Storage,
                    ),
                ),
            )) => return SelectedReceiveTracePreparation::Pending,
            Err(failure) => {
                tracing::error!(?failure, "visible receive trace source rejected");
                return SelectedReceiveTracePreparation::Fatal;
            }
        };
        let mut holder = process
            .take_selected_receive_trace_holder()
            .expect("one observed receive holder remains installed");
        holder.message_source = Some(source);
        process.restore_selected_receive_trace_holder(holder);
    }
    let holder = process
        .selected_receive_trace_holder()
        .expect("one copied receive holder remains installed");
    let mut routes = Vec::new();
    if routes.try_reserve_exact(holder.routes.len()).is_err() {
        return SelectedReceiveTracePreparation::Pending;
    }
    if filtered.is_none() && holder.routes.iter().any(|route| route.program.is_some()) {
        let mut timestamps = Vec::new();
        let mut results = Vec::new();
        if timestamps.try_reserve_exact(holder.routes.len()).is_err()
            || results.try_reserve_exact(holder.routes.len()).is_err()
        {
            return SelectedReceiveTracePreparation::Pending;
        }
        for _ in &holder.routes {
            timestamps.push(None);
        }
        let bookmark = holder.bookmark;
        let mut holder = process
            .take_selected_receive_trace_holder()
            .expect("one captured receive holder remains installed");
        holder.batch_prepared = true;
        process.restore_selected_receive_trace_holder(holder);
        return SelectedReceiveTracePreparation::Ready(PendingSelectedReceiveTraceBatch {
            bookmark,
            routes,
            next_route: 0,
            port_batch: None,
            filters: Some(PendingSelectedReceiveTraceFilters {
                next_route: 0,
                timestamps,
                results,
                evaluation: None,
            }),
        });
    }
    if filtered.is_some_and(|filtered| filtered.results.len() != holder.routes.len()) {
        return SelectedReceiveTracePreparation::Fatal;
    }
    for (index, route) in holder.routes.iter().enumerate() {
        if filtered.is_some_and(|filtered| !filtered.results[index].emit) {
            continue;
        }
        let timestamp = filtered.map_or_else(
            || {
                dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(
                    route.flags,
                ))
            },
            |filtered| {
                filtered.timestamps[index]
                    .expect("one emitted receive route retains its post-evaluation timestamp")
            },
        );
        let result = filtered.and_then(|filtered| filtered.results[index].result.clone());
        let message = holder
            .message_source
            .as_ref()
            .expect("one copied receive message remains owned");
        if let SelectedTraceDestination::Module { module, state } = &route.destination
            && module.as_str() != "erl_tracer"
        {
            let Some(scheduler_id) = scheduler_id else {
                return SelectedReceiveTracePreparation::Pending;
            };
            routes.push(Some(PendingSelectedReceiveTraceRoute::Custom(
                crate::selected_tracer_event::SelectedTracerEvent::new(
                    module.clone(),
                    state.clone(),
                    dreamvm_process::ResidentSendTraceRecipe::receive(
                        message.clone(),
                        process.pid.clone(),
                        timestamp,
                    )
                    .with_match_spec_result(result.clone())
                    .into_selected_port_parts(),
                    route.flags,
                    scheduler_id,
                )
                .with_session_id(route.session_id),
            )));
            continue;
        }
        let destination = match selected_builtin_tracer_destination(
            &route.destination,
            Some(&process.pid),
            port_table,
        ) {
            Ok(Some(destination)) => destination,
            Ok(None) => continue,
            Err(()) => return SelectedReceiveTracePreparation::Pending,
        };
        match destination {
            SelectedTraceDestination::Process(tracer) => {
                let delivery_route = match state.prepare_resident_delivery_route(&tracer) {
                    Ok(Some(delivery_route)) => delivery_route,
                    Ok(None) => continue,
                    Err(()) => return SelectedReceiveTracePreparation::Pending,
                };
                match delivery_route.prepare_send_trace(
                    dreamvm_process::ResidentSendTraceRecipe::receive(
                        message.clone(),
                        process.pid.clone(),
                        timestamp,
                    )
                    .with_match_spec_result(result.clone()),
                ) {
                    Ok(delivery) => {
                        routes.push(Some(PendingSelectedReceiveTraceRoute::Process(delivery)))
                    }
                    Err(failure) => {
                        drop(failure.into_recipe());
                        return SelectedReceiveTracePreparation::Pending;
                    }
                }
            }
            SelectedTraceDestination::Port(port) => {
                routes.push(Some(PendingSelectedReceiveTraceRoute::Port(
                    crate::task::PendingSelectedPortTrace::new(
                        port,
                        dreamvm_process::ResidentSendTraceRecipe::receive(
                            message.clone(),
                            process.pid.clone(),
                            timestamp,
                        )
                        .with_match_spec_result(result.clone())
                        .into_selected_port_parts(),
                    ),
                )));
            }
            SelectedTraceDestination::Module { .. } => unreachable!("built-in tracer resolved"),
        }
    }
    let bookmark = holder.bookmark;
    let mut holder = process
        .take_selected_receive_trace_holder()
        .expect("one prepared receive holder remains installed");
    holder.batch_prepared = true;
    process.restore_selected_receive_trace_holder(holder);
    SelectedReceiveTracePreparation::Ready(PendingSelectedReceiveTraceBatch {
        bookmark,
        routes,
        next_route: 0,
        port_batch: None,
        filters: None,
    })
}

#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentRootedStagedDrainStep {
    Published {
        retirement_incident: bool,
        signal_boundary: bool,
    },
    Terminal(ResidentStagedDrainTransaction),
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedTraceProbeStep {
    Ready,
    Advanced,
    Retry,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedSystemTaskService {
    Completed,
    Retry,
    Contained(crate::host_attachment::HostPanic),
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedSystemCodeCheckCompletion {
    pub(crate) reductions: u32,
    pub(crate) publication_incident: Option<crate::host_attachment::HostPanic>,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedIntrospectTargetBuildFailure {
    Retry,
    Fatal,
    Contained(crate::host_attachment::HostPanic),
}

/// Successful live service whose source and reply settle after resident
/// authority has returned to the store.
#[cfg(feature = "beam")]
pub(crate) struct SelectedIntrospectCompletion {
    pub(crate) retirement_incident: bool,
    pub(crate) display_output: Option<Vec<u8>>,
    body: SelectedIntrospectCompletionBody,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "retain the original request and result inline until all target loans restore, before legal promotion allocation"
)]
enum SelectedIntrospectCompletionBody {
    Ready {
        reply: dreamvm_process::PreparedResidentSignalDelivery,
        source: dreamvm_process::SelectedIntrospectSourceRetirement,
    },
    Snapshot {
        request: dreamvm_process::PendingIntrospect,
        result: dreamvm_term::DetachedTerm,
    },
}

#[cfg(feature = "beam")]
impl SelectedIntrospectCompletion {
    pub(crate) fn new(
        reply: dreamvm_process::PreparedResidentSignalDelivery,
        source: dreamvm_process::SelectedIntrospectSourceRetirement,
    ) -> Self {
        Self {
            body: SelectedIntrospectCompletionBody::Ready { reply, source },
            display_output: None,
            retirement_incident: false,
        }
    }

    pub(crate) fn from_result(
        request: dreamvm_process::PendingIntrospect,
        result: dreamvm_term::DetachedTerm,
    ) -> Self {
        if request.reply.is_process_info_message() {
            Self {
                body: SelectedIntrospectCompletionBody::Snapshot { request, result },
                display_output: None,
                retirement_incident: false,
            }
        } else {
            let (reply, source) = request.select_result(result);
            Self::new(reply, source)
        }
    }

    // Promotion preserves the Fragment backing. Its root-capability allocation
    // and any failure retirement run only after all target loans are restored.
    // The original request remains available until that allocation succeeds.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact request and original retirement receipt without allocating"
    )]
    pub(crate) fn promote(
        self,
    ) -> Result<
        Self,
        (
            dreamvm_process::PendingIntrospect,
            dreamvm_term::OwnedTermPublicationRejection,
            bool,
        ),
    > {
        let Self {
            body,
            display_output,
            retirement_incident,
        } = self;
        let body = match body {
            SelectedIntrospectCompletionBody::Ready { reply, source } => {
                SelectedIntrospectCompletionBody::Ready { reply, source }
            }
            SelectedIntrospectCompletionBody::Snapshot {
                mut request,
                result,
            } => {
                let result = match result.into_owned() {
                    Ok(result) => result,
                    Err(rejection) => return Err((request, rejection, retirement_incident)),
                };
                request.reply.select_process_info_message(result);
                let (reply, source) = request.into_selected_reply();
                SelectedIntrospectCompletionBody::Ready { reply, source }
            }
        };
        Ok(Self {
            body,
            display_output,
            retirement_incident,
        })
    }

    pub(crate) fn has_process_info_message(&self) -> bool {
        matches!(&self.body, SelectedIntrospectCompletionBody::Ready { reply, .. } if reply.is_process_info_message())
    }

    pub(crate) fn with_retirement_incident(mut self, incident: bool) -> Self {
        self.retirement_incident |= incident;
        self
    }

    pub(crate) fn with_display_output(mut self, output: Option<Vec<u8>>) -> Self {
        self.display_output = output;
        self
    }
}

pub(crate) struct ResidentStagedProducerClosed;

pub(crate) struct ResidentStagedSourceRetired;

pub(crate) struct ResidentRootlessStagedFatalContainment {
    /// The resident whose staged arrivals were retired; relationship senders
    /// among them are answered on its behalf before the rest is dropped.
    pub(crate) target: Option<DreamPid>,
    pub(crate) _producer_closed: ResidentStagedProducerClosed,
    pub(crate) _source_retired: ResidentStagedSourceRetired,
    pub(crate) retired: Vec<StagedEntry>,
    pub(crate) current_system_task_failure: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    pub(crate) preclose_panic: Option<Box<dyn std::any::Any + Send>>,
    pub(crate) reason: ExitReason,
}

#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ActiveSelectedStagingDrain {
    Drained {
        preclose_panic: Option<Box<dyn std::any::Any + Send>>,
    },
    Parked {
        preclose_panic: Option<Box<dyn std::any::Any + Send>>,
    },
    Fatal(ResidentRootlessStagedFatalContainment),
}

/// Freeze the receiver's session order before one arrival becomes visible.
/// The cold holder reservation is fallible while the guarded source is still
/// recoverable. The returned routes move into ProcessRareState after commit.
#[cfg(feature = "beam")]
pub(crate) fn prepare_selected_receive_trace_routes(
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    process: &mut dreamvm_process::Process,
) -> Result<Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>, ()> {
    if process.flags.sensitive {
        return Ok(Vec::new());
    }
    let routes = match vm {
        Some(vm) => dreamvm_bif_erlang::trace::snapshot_selected_message_routes(
            vm,
            &process.pid,
            dreamvm_trace::registry::SelectedMessageTraceClass::Receive,
        )
        .map_err(|_| ())?,
        None if process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_RECEIVE
            != 0 =>
        {
            return Err(());
        }
        None => Vec::new(),
    };
    if !routes.is_empty() {
        process
            .prepare_selected_receive_trace_holder()
            .map_err(|_| ())?;
    }
    Ok(routes)
}

/// Exiting signal folds discard new message trace edges, as OTP's
/// erts_proc_sig_handle_exit does. Already visible bookmarks settle first
/// through service_selected_receive_trace with the canonical runtime handles.
#[cfg(feature = "beam")]
pub(crate) fn prepare_selected_receive_trace_routes_for_drain(
    intent: ResidentStagedDrainIntent,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    process: &mut dreamvm_process::Process,
) -> Result<Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>, ()> {
    if matches!(intent, ResidentStagedDrainIntent::OwnerExit) {
        Ok(Vec::new())
    } else {
        prepare_selected_receive_trace_routes(vm, process)
    }
}

/// Publish only the newly copied FIFO front under its original stopped owner.
/// An incident-free plain receiver may finish its newly nominated Action
/// after exact empty-suffix quiescence and successful peer disposition. Every
/// postacceptance miss retains the Action for canonical wake and signal folding.
#[cfg(feature = "beam")]
pub(crate) fn publish_same_owner_message_front(
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
    atoms: &dreamvm_atom_table::AtomTable,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    locator: &dreamvm_process::inbox::SameOwnerInboxArrival,
) -> bool {
    if process.has_selected_receive_trace_holder()
        || process.has_pending_signals()
        || process.flags.is_fiber
        || process.trap_wants_mailbox
        || !matches!(
            process.status,
            ProcessStatus::Waiting | ProcessStatus::Runnable
        )
    {
        return false;
    }
    let Some(owner) = process.take_arrival_owner_claim() else {
        return false;
    };
    let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
    let Some(front) = drain.claim_front() else {
        // The canonical empty probe atomically quiets ingress and consumes its
        // claim. Dropping this now-disarmed drain does not seal admission.
        return false;
    };
    if heap.is_encode_fenced() {
        process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
        return false;
    }
    if !front.is_same_owner_arrival(locator) {
        process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
        return false;
    }
    let routes = match prepare_selected_receive_trace_routes(vm, process) {
        Ok(routes) => routes,
        Err(()) => {
            process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
            return false;
        }
    };
    let mut transaction = match process.prepare_running_resident_inbox(heap.nil(), front) {
        dreamvm_process::ResidentStagedFrontPreparation::Prepared(transaction) => transaction,
        dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(
            front,
        )
        | dreamvm_process::ResidentStagedFrontPreparation::Retry(front)
        | dreamvm_process::ResidentStagedFrontPreparation::Fatal(front)
        | dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
            // The original Action retains the front and its normal terminal
            // policy; accepting the send never becomes permission to replay it.
            process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
            return false;
        }
    };
    if transaction.requires_priority_marker_count_storage()
        && process.try_prepare_signal_count_units().is_err()
    {
        process.restore_arrival_owner_claim(transaction.restore_and_take_owner_claim());
        return false;
    }
    #[cfg(feature = "test-observability")]
    if take_test_selected_resident_action_install_retry() {
        process.restore_arrival_owner_claim(transaction.restore_and_take_owner_claim());
        return false;
    }
    let postcommit = match transaction.try_install_same_owner_message(heap, lease, atoms) {
        Ok(postcommit) => postcommit,
        Err(()) => {
            process.restore_arrival_owner_claim(transaction.restore_and_take_owner_claim());
            return false;
        }
    };
    let receive_trace = selected_receive_trace_after_install(&postcommit, routes);
    let (incident, marker_units) = process
        .prepare_scheduler_resident_inbox_postcommit(postcommit)
        .publish();
    process.add_signal_count_units(marker_units);
    if let Some(receive_trace) = receive_trace {
        process.install_selected_receive_trace_holder(receive_trace);
    }
    // Only an incident-free plain receiver may consume an empty suffix here.
    // Other suffixes keep their original claim and Action. A retirement
    // incident cannot replay the accepted arrival.
    if incident {
        tracing::error!(target: "dreamvm_sched::resident_delivery",
            "copied message postcommit retirement contained a panic");
    }
    let owner = transaction.commit_and_take_owner_claim();
    if !incident && !process.has_selected_receive_trace_holder() {
        let mut suffix = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
        if let Some(front) = suffix.claim_front() {
            process.restore_arrival_owner_claim(front.restore_and_take_owner_claim());
        } else {
            // Quiet and claim consumption are atomic under the original ingress
            // lock. Any later arrival follows the original wake channel.
            process.status = ProcessStatus::Runnable;
            return true;
        }
    } else {
        process.restore_arrival_owner_claim(owner);
    }
    false
}

/// Pair the immutable route snapshot with the exact postcommit inbox entry.
#[cfg(feature = "beam")]
pub(crate) fn selected_receive_trace_after_install(
    postcommit: &dreamvm_process::inbox::SchedulerResidentInboxPostcommitPublication,
    routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
) -> Option<dreamvm_process::SelectedPendingReceiveTrace> {
    if routes.is_empty() {
        return None;
    }
    postcommit
        .selected_message_bookmark()
        .zip(postcommit.selected_message_from().cloned())
        .map(
            |(bookmark, from)| dreamvm_process::SelectedPendingReceiveTrace {
                bookmark,
                from,
                routes,
                message_source: None,
                batch_prepared: false,
            },
        )
}

pub(crate) fn contain_failed_resident_staged_front(
    target: &DreamPid,
    retired: Vec<StagedEntry>,
    current_system_task_failure: Option<dreamvm_process::PreparedResidentSignalDelivery>,
) -> ResidentRootlessStagedFatalContainment {
    ResidentRootlessStagedFatalContainment {
        target: Some(target.clone()),
        _producer_closed: ResidentStagedProducerClosed,
        _source_retired: ResidentStagedSourceRetired,
        retired,
        current_system_task_failure,
        preclose_panic: None,
        reason: ExitReason::SystemLimit,
    }
}

/// A fatal containment that retires no staged arrival, so no sender is owed
/// an answer.
#[cfg(feature = "beam")]
pub(crate) fn contain_unstaged_resident_failure() -> ResidentRootlessStagedFatalContainment {
    ResidentRootlessStagedFatalContainment {
        target: None,
        _producer_closed: ResidentStagedProducerClosed,
        _source_retired: ResidentStagedSourceRetired,
        retired: Vec::new(),
        current_system_task_failure: None,
        preclose_panic: None,
        reason: ExitReason::SystemLimit,
    }
}

pub(crate) fn commit_contained_staged_failures(
    owner: &mut impl dreamvm_process::ResidentOwner,
    containment: &mut ResidentRootlessStagedFatalContainment,
) -> std::thread::Result<()> {
    let mut first = containment.preclose_panic.take();
    if let Some(delivery) = containment.current_system_task_failure.take() {
        let result =
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).map(|_| ());
        retain_first_panic(result, &mut first);
    }
    let retired = std::mem::take(&mut containment.retired);
    let retired = match containment.target.as_ref() {
        Some(target) => {
            let (rest, result) =
                dreamvm_process::settle_retired_staged_relationships(owner, target, retired);
            retain_first_panic(result, &mut first);
            rest
        }
        None => retired,
    };
    for entry in retired {
        let entry = match entry.retire_selected_process_suspension_request() {
            Ok((tag, reply)) => {
                if let Some(tag) = tag {
                    retain_first_panic(
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, tag)
                            .map(|_| ()),
                        &mut first,
                    );
                }
                retain_first_panic(
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                        .map(|_| ()),
                    &mut first,
                );
                continue;
            }
            Err(entry) => entry,
        };
        let entry = match entry.retire_selected_process_liveness_request() {
            Ok(retired) => {
                let (delivery, source_drop) = retired.into_parts();
                retain_first_panic(source_drop, &mut first);
                let publication =
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .map(|_| ());
                retain_first_panic(publication, &mut first);
                continue;
            }
            Err(entry) => entry,
        };
        let entry = match entry.retire_selected_introspect_request() {
            Ok(retired) => {
                let (delivery, source_drop) = retired.into_parts();
                retain_first_panic(source_drop, &mut first);
                let publication =
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                        .map(|_| ());
                retain_first_panic(publication, &mut first);
                continue;
            }
            Err(entry) => entry,
        };
        match entry.retire_selected_system_task_request() {
            Ok(retired) => {
                retain_first_panic(
                    commit_retired_system_task_request(owner, retired),
                    &mut first,
                );
            }
            Err(entry) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(entry);
                }));
                retain_first_panic(result, &mut first);
            }
        }
    }
    match first {
        Some(first) => Err(first),
        None => Ok(()),
    }
}

pub(crate) fn commit_retired_system_task_request(
    owner: &mut impl dreamvm_process::ResidentOwner,
    retired: dreamvm_process::RetiredSelectedSystemTaskRequest,
) -> std::thread::Result<()> {
    let (delivery, source_drop) = retired.into_parts();
    let mut first = source_drop.err();
    if let Some(delivery) = delivery {
        let result =
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).map(|_| ());
        retain_first_panic(result, &mut first);
    }
    match first {
        Some(first) => Err(first),
        None => Ok(()),
    }
}

#[cfg(feature = "beam")]
pub(crate) fn commit_retired_introspect_request(
    owner: &mut impl dreamvm_process::ResidentOwner,
    retired: dreamvm_process::RetiredSelectedIntrospectRequest,
) -> std::thread::Result<()> {
    let (delivery, source_drop) = retired.into_parts();
    let mut first = source_drop.err();
    let result =
        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery).map(|_| ());
    retain_first_panic(result, &mut first);
    match first {
        Some(first) => Err(first),
        None => Ok(()),
    }
}

/// Retire one successfully served introspection source and attempt its reply.
///
/// The result and reply carrier are already complete, and the target request
/// has been removed. This terminal runs only after every resident lease and
/// producer lock has been restored. A hostile source destructor cannot skip
/// the reply, and a later publication incident is retired without replacing
/// the chronological first payload.
#[cfg(feature = "beam")]
pub(crate) fn commit_selected_introspect_completion(
    owner: &mut impl dreamvm_process::ResidentOwner,
    completion: SelectedIntrospectCompletion,
) -> std::thread::Result<()> {
    let SelectedIntrospectCompletion {
        body,
        display_output,
        retirement_incident,
    } = completion;
    let SelectedIntrospectCompletionBody::Ready { reply, source } = body else {
        unreachable!("snapshot promotion precedes every reply/source terminal")
    };
    let mut first = None;
    retain_first_panic(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            report_running_resident_stateless_build_retirement(
                retirement_incident,
                "introspect-reply",
            );
        })),
        &mut first,
    );
    retain_first_panic(source.retire(), &mut first);
    if let Some(output) = display_output {
        use std::io::Write;
        // The reply is already admitted. Diagnostic I/O failure does not
        // cancel the selected result or replay the target-owner operation.
        let _ = std::io::stderr().lock().write_all(&output);
    }
    let publication =
        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply).map(|_| ());
    retain_first_panic(publication, &mut first);
    match first {
        Some(first) => Err(first),
        None => Ok(()),
    }
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedMailboxPayload {
    Owned(OwnedTerm),
    OwnedPair(Vec<OwnedTerm>),
    Build(PreparedTermBuildPlan),
    BuildPair(PreparedTermBuildPlan),
    BuildOwned {
        plan: PreparedTermBuildPlan,
        owned: Vec<OwnedTerm>,
    },
}

#[cfg(feature = "beam")]
pub(crate) fn selected_prim_file_filename_warning_plan(
    warning: &dreamvm_error::FilenameWarning,
    group_leader: DreamPid,
    time_us: i64,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let (caller, raw_name) = warning.parts();
    let caller = caller.clone();
    let raw_name = raw_name.to_vec();
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }

        let tag = builder.atom(erly_symbols::Atom::known("tag"))?;
        let warning_msg = builder.atom(erly_symbols::Atom::known("warning_msg"))?;
        let error_logger = builder.singleton_map(tag, warning_msg)?;

        let group_leader = builder.pid(group_leader)?;
        let caller = builder.pid(caller)?;
        let time = builder.small(time_us)?;
        let metadata = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("error_logger"), error_logger),
            (erly_symbols::Atom::known("gl"), group_leader),
            (erly_symbols::Atom::known("pid"), caller),
            (erly_symbols::Atom::known("time"), time),
        ])?;

        let raw_name = builder.binary(OwnedBinaryBytes::from_vec(raw_name))?;
        let nil = builder.nil()?;
        let raw_names = builder.cons(raw_name, nil)?;

        let mut format = builder.nil()?;
        for character in "Non-unicode filename ~p ignored\n".chars().rev() {
            let character = builder.small(i64::from(u32::from(character)))?;
            format = builder.cons(character, format)?;
        }
        let log = builder.atom(erly_symbols::Atom::known("log"))?;
        let warning = builder.atom(erly_symbols::Atom::known("warning"))?;
        let event = builder.tuple(&[log, warning, format, raw_names, metadata])?;
        builder.select_result(event)
    })
}

#[cfg(feature = "beam")]
pub(crate) fn selected_loader_file_error_report(
    error: &dreamvm_error::LoaderFileError,
    registered_name: Option<&erly_symbols::Atom>,
) -> String {
    let (_, target, reason) = error.parts();
    let mut report = format!("File operation error: {reason}. ");
    if !target.is_empty() {
        report.push_str(&format!("Target: {target}. "));
    }
    report.push_str("Function: ");
    report.push_str(error.operation().as_str());
    report.push_str(". ");
    if let Some(name) = registered_name {
        report.push_str(&format!("Process: {}.", name.as_str()));
    }
    report
}

#[cfg(feature = "beam")]
pub(crate) fn selected_loader_file_display_fallback(report: &str) {
    use std::io::Write as _;

    // OTP's display/1 prints a nonempty flat byte list as a quoted string
    // only when every character is printable to erl_printf_term.c. Any other
    // codepoint makes the entire list use decimal element notation.
    let printable = !report.is_empty()
        && report
            .chars()
            .map(u32::from)
            .all(|character| matches!(character, 9 | 10 | 13 | 32..=126 | 160..=255));
    let mut stdout = std::io::BufWriter::new(std::io::stdout().lock());
    let _ = stdout.write_all(b"{erl_prim_loader,file_error}\n");
    if printable {
        let _ = stdout.write_all(b"\"");
        for character in report.chars().map(u32::from) {
            match character {
                10 => {
                    let _ = stdout.write_all(b"\\n");
                }
                34 => {
                    let _ = stdout.write_all(b"\\\"");
                }
                _ => {
                    let _ = stdout.write_all(&[character as u8]);
                }
            }
        }
        let _ = stdout.write_all(b"\"\n");
    } else {
        let _ = stdout.write_all(b"[");
        for (index, character) in report.chars().map(u32::from).enumerate() {
            if index != 0 {
                let _ = stdout.write_all(b",");
            }
            let _ = write!(stdout, "{character}");
        }
        let _ = stdout.write_all(b"]\n");
    }
    let _ = stdout.flush();
}

#[cfg(feature = "beam")]
pub(crate) fn selected_loader_file_error_plan(
    error: &dreamvm_error::LoaderFileError,
    group_leader: DreamPid,
    registered_name: Option<&erly_symbols::Atom>,
    time_us: i64,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let (caller, _, _) = error.parts();
    let caller = caller.clone();
    let report = selected_loader_file_error_report(error, registered_name);
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let error_report = builder.atom(erly_symbols::Atom::known("error_report"))?;
        let std_error = builder.atom(erly_symbols::Atom::known("std_error"))?;
        let error_logger = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("tag"), error_report),
            (erly_symbols::Atom::known("type"), std_error),
        ])?;
        let group_leader = builder.pid(group_leader)?;
        let caller = builder.pid(caller)?;
        let time = builder.small(time_us)?;
        let metadata = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("error_logger"), error_logger),
            (erly_symbols::Atom::known("gl"), group_leader),
            (erly_symbols::Atom::known("pid"), caller),
            (erly_symbols::Atom::known("time"), time),
        ])?;
        let label_module = builder.atom(erly_symbols::Atom::known("erl_prim_loader"))?;
        let label_error = builder.atom(erly_symbols::Atom::known("file_error"))?;
        let label = builder.tuple(&[label_module, label_error])?;
        let mut report_chars = builder.nil()?;
        for character in report.chars().rev() {
            let character = builder.small(i64::from(u32::from(character)))?;
            report_chars = builder.cons(character, report_chars)?;
        }
        let report_map = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("label"), label),
            (erly_symbols::Atom::known("report"), report_chars),
        ])?;
        let log = builder.atom(erly_symbols::Atom::known("log"))?;
        let error = builder.atom(erly_symbols::Atom::known("error"))?;
        let event = builder.tuple(&[log, error, report_map, metadata])?;
        builder.select_result(event)
    })
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedInboundExitRoleBuildFailure {
    Retry,
    Fatal,
}

/// Receiver-qualified target class for one selected inbound exit.
#[cfg(feature = "beam")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SelectedInboundExitTargetKind {
    /// A pid target or a registered name already resolved to one pid.
    Process,
    /// A process alias resolved together with its receiver-side EEP-76 gate.
    Alias { alias: DreamRef, priority: bool },
}

/// Result of one selected inbound pid-targeted `EXIT` or `EXIT2` publication.
pub(crate) enum SelectedInboundExitPublication {
    /// The destination disappeared or the complete signal was published.
    Settled {
        /// A temporary owner swap reported a contained retirement panic.
        retirement_incident: bool,
        /// A postpublication wake or source-retirement panic.
        incident: Option<crate::host_attachment::HostPanic>,
    },
    /// Every semantic source remains in the unchanged distribution FIFO head.
    Retry,
    /// A qualified source failed after a non-repeatable owner transition.
    Fatal {
        /// A temporary owner swap reported a contained retirement panic.
        retirement_incident: bool,
        /// The chronologically first caught retirement panic, when present.
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one selected inbound distribution monitor completion.
pub(crate) enum SelectedInboundMonitorExitPublication {
    /// The relationship was absent or its complete terminal was published.
    Settled {
        /// A temporary owner swap reported a contained retirement panic.
        retirement_incident: bool,
        /// A postpublication wake or off-VM callback panic.
        incident: Option<crate::host_attachment::HostPanic>,
    },
    /// Every semantic source remains in the unchanged distribution FIFO head.
    Retry,
    /// A qualified source failed after a non-repeatable owner transition.
    Fatal {
        /// A temporary owner swap reported a contained retirement incident.
        retirement_incident: bool,
        /// The chronologically first contained panic, when present.
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// Result of one selected inbound distribution relationship publication.
#[cfg(feature = "beam")]
pub(crate) enum SelectedInboundRelationshipPublication {
    /// The signal or its required `noproc` response is durably published.
    Settled {
        /// A postpublication wake incident retained for scheduler containment.
        incident: Option<crate::host_attachment::HostPanic>,
    },
    /// Capacity rejected before any relationship effect became visible.
    Retry,
}

/// Result of one selected initiator-side distributed-spawn reply.
#[cfg(feature = "beam")]
pub(crate) enum SelectedDistSpawnReplyPublication {
    /// The reply state was absent or its relationship and message effects
    /// committed exactly once.
    Settled {
        /// First contained destination or source-retirement panic.
        incident: Option<crate::host_attachment::HostPanic>,
        /// A temporary immutable owner retired a contained payload.
        retirement_incident: bool,
    },
    /// Every process-owned role and the original FIFO event remain unchanged.
    Retry,
    /// A source-qualified terminal failed after replay was no longer lawful.
    Fatal {
        /// First contained destination or source-retirement panic.
        incident: Option<crate::host_attachment::HostPanic>,
        /// A temporary immutable owner retired a contained payload.
        retirement_incident: bool,
    },
}

/// Move-only completion of one installed selected arrival front.
#[cfg(feature = "beam")]
pub(crate) struct InstalledRunningResidentInboxPublication<'roots> {
    postcommit: SchedulerResidentInboxPostcommitPublication,
    retained_zero_roots: Option<crate::root_inventory::RetainedZeroRoots<'roots>>,
    system_task_failure: Option<dreamvm_process::PreparedResidentSignalDelivery>,
}

#[cfg(feature = "beam")]
pub(crate) trait ResidentInboxRootInventory<'roots> {
    fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()>;

    fn admit(
        self,
        admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, crate::root_inventory::RootInventoryAdmissionError>;
}

#[cfg(feature = "beam")]
impl<'roots> ResidentInboxRootInventory<'roots> for RunningInboxRootInventory<'roots> {
    fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        RunningInboxRootInventory::try_reserve_next_inbox_fragment_slot(self)
    }

    fn admit(
        self,
        admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, crate::root_inventory::RootInventoryAdmissionError> {
        RunningInboxRootInventory::admit(self, admission)
    }
}

#[cfg(feature = "beam")]
impl<'roots> ResidentInboxRootInventory<'roots> for RunningRootInventory<'roots> {
    fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        RunningRootInventory::try_reserve_next_inbox_fragment_slot(self)
    }

    fn admit(
        self,
        admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, crate::root_inventory::RootInventoryAdmissionError> {
        RunningRootInventory::admit(self, admission)
    }
}

#[cfg(feature = "beam")]
impl<'roots> ResidentInboxRootInventory<'roots> for RustHostRootInventory<'roots> {
    fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        RustHostRootInventory::try_reserve_next_inbox_fragment_slot(self)
    }

    fn admit(
        self,
        admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, crate::root_inventory::RootInventoryAdmissionError> {
        RustHostRootInventory::admit(self, admission)
    }
}

#[cfg(feature = "beam")]
struct MailboxInstallRootAdmission<'roots, I> {
    inventory: std::cell::Cell<Option<I>>,
    retained_zero_roots: std::cell::Cell<Option<crate::root_inventory::RetainedZeroRoots<'roots>>>,
}

#[cfg(feature = "beam")]
impl<'roots, I> MailboxInstallRootAdmission<'roots, I>
where
    I: ResidentInboxRootInventory<'roots>,
{
    fn new(inventory: I) -> Self {
        Self {
            inventory: std::cell::Cell::new(Some(inventory)),
            retained_zero_roots: std::cell::Cell::new(None),
        }
    }

    fn admit(
        &self,
        admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<dreamvm_gc::Rootset<'roots>, crate::root_inventory::RootInventoryAdmissionError>
    {
        let inventory = self
            .inventory
            .take()
            .expect("one mailbox installation admits its original inventory once");
        let inventory = inventory.admit(admission)?;
        let (roots, retained_zero_roots) = inventory.into_process_region_install_parts();
        self.retained_zero_roots.set(Some(retained_zero_roots));
        Ok(roots)
    }

    fn reserve_fragment_slot(&self) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        let result = if let Some(mut retained_zero_roots) = self.retained_zero_roots.take() {
            let result = retained_zero_roots.try_reserve_next_inbox_fragment_slot();
            self.retained_zero_roots.set(Some(retained_zero_roots));
            result
        } else {
            let mut inventory = self
                .inventory
                .take()
                .expect("Fragment placement retains its Inbox slot reservation authority");
            let result = inventory.try_reserve_next_inbox_fragment_slot();
            self.inventory.set(Some(inventory));
            result
        };
        result.map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
    }

    fn release_inventory(self) {
        drop(self.retained_zero_roots.into_inner());
        drop(self.inventory.into_inner());
    }
}

#[cfg(feature = "beam")]
#[derive(Debug)]
pub(crate) struct InstalledMailboxMessage {
    pub(crate) retirement_incident: bool,
    pub(crate) fragment_words: u32,
    pub(crate) fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    // Keep source admission alive through the actual Inbox append.
    pub(crate) _literal_area_admission_custody: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
}

#[cfg(feature = "beam")]
impl InstalledMailboxMessage {
    fn from_owned_import(commit: dreamvm_gc::ProcessRegionOwnedTermCohortInstallCommit) -> Self {
        Self {
            retirement_incident: commit.retirement_incident,
            fragment_words: u32::try_from(commit.fragment_words).unwrap_or(u32::MAX),
            fragment_span: commit.fragment_span,
            _literal_area_admission_custody:
                dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                    commit.literal_area_admissions,
                ),
        }
    }

    fn from_built_result(
        fragment_words: usize,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        retirement_incident: bool,
        literal_area_admission_custody: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
    ) -> Self {
        Self {
            retirement_incident,
            fragment_words: u32::try_from(fragment_words).unwrap_or(u32::MAX),
            fragment_span,
            _literal_area_admission_custody: literal_area_admission_custody,
        }
    }
}

#[cfg(feature = "beam")]
impl InstalledRunningResidentInboxPublication<'_> {
    /// Release the completed heap transaction before its infallible process
    /// publication terminal.
    pub(crate) fn into_postcommit_parts(
        self,
    ) -> (
        SchedulerResidentInboxPostcommitPublication,
        Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ) {
        let Self {
            postcommit,
            retained_zero_roots,
            system_task_failure,
        } = self;
        drop(retained_zero_roots);
        (postcommit, system_task_failure)
    }
}

pub(crate) fn retire_obsolete_system_task_failure(
    failure: Option<dreamvm_process::PreparedResidentSignalDelivery>,
) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(failure)))
}

/// Install one prepared arrival front under exact roots.
///
/// The prepared variant owns all message, recipe, and identity-specific
/// validation. Holder code supplies only its complete inventory. The heap
/// moving install retains every admitted root proof through its last fallible
/// step. A nonmoving fit preserves prior coordinates without admission. The
/// withdrawn resident then binds and publishes the infallible postcommit
/// carrier after those borrows are released.
#[cfg(feature = "beam")]
#[allow(
    clippy::result_large_err,
    reason = "refusal retains the exact heap install failure and preprepared system-task signal inline"
)]
pub(crate) fn install_running_resident_inbox_publication<'roots, I>(
    publication: PrevalidatedResidentStagedPublication,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    atom_table: &AtomTable,
    inventory: I,
) -> Result<
    InstalledRunningResidentInboxPublication<'roots>,
    (
        ResidentInboxPublicationInstallFailure<crate::root_inventory::RootInventoryAdmissionError>,
        Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ),
>
where
    I: ResidentInboxRootInventory<'roots>,
{
    let (publication, system_task_failure) = publication.into_selected_system_task_install_parts();
    let retained_zero_roots = std::cell::Cell::new(None);
    let inventory_cell = std::cell::Cell::new(Some(inventory));
    let admit = |admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>| {
        let inventory = inventory_cell
            .take()
            .expect("one resident inbox installation admits roots at most once");
        let inventory = inventory.admit(admission)?;
        let (roots, zero_roots) = inventory.into_process_region_install_parts();
        retained_zero_roots.set(Some(zero_roots));
        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
    };
    let reserve_fragment_slot = || {
        let result = if let Some(mut zero_roots) = retained_zero_roots.take() {
            let result = zero_roots.try_reserve_next_inbox_fragment_slot();
            retained_zero_roots.set(Some(zero_roots));
            result
        } else {
            let mut inventory = inventory_cell
                .take()
                .expect("Fragment placement retains an inbox reservation authority");
            let result = inventory.try_reserve_next_inbox_fragment_slot();
            inventory_cell.set(Some(inventory));
            result
        };
        result.map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
    };
    macro_rules! install {
        ($publication:expr $(, $incoming:expr)?) => {
            $publication.install_for_scheduler_terminal(
                heap_scope,
                term_lease,
                $($incoming,)?
                atom_table,
                admit,
            )
        };
    }
    macro_rules! install_message {
        ($publication:expr, $incoming:expr) => {
            $publication.install_for_scheduler_terminal_with_fragment_slot(
                heap_scope,
                term_lease,
                $incoming,
                atom_table,
                admit,
                reserve_fragment_slot,
            )
        };
    }
    let installed = match publication {
        PrevalidatedResidentStagedPublication::Message(publication) => {
            install_message!(publication, incoming_message_allocation)
        }
        PrevalidatedResidentStagedPublication::Signal(publication) => publication
            .install_for_scheduler_terminal_with_fragment_slot(
                heap_scope,
                term_lease,
                atom_table,
                admit,
                reserve_fragment_slot,
            ),
        PrevalidatedResidentStagedPublication::Identity(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SystemTaskReply(publication) => {
            install!(publication)
        }
        PrevalidatedResidentStagedPublication::CallTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SendTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SeqTraceSend(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::ExitTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SeqTraceReceive(publication) => {
            install!(publication)
        }
        PrevalidatedResidentStagedPublication::SystemTaskRequest { .. } => {
            unreachable!("the selected request fallback separates before installation")
        }
    };
    drop(inventory_cell);
    let retained_zero_roots = retained_zero_roots.take();
    let postcommit = match installed {
        Ok(postcommit) => postcommit,
        Err(failure) => return Err((failure, system_task_failure)),
    };
    Ok(InstalledRunningResidentInboxPublication {
        postcommit,
        retained_zero_roots,
        system_task_failure,
    })
}

#[cfg(not(feature = "beam"))]
fn admit_native_inbox_install_roots<'roots, 'owner>(
    process_cell: &std::cell::Cell<Option<&'roots mut dreamvm_process::Process>>,
    retained_zero_roots: &std::cell::Cell<Option<NativeSelectedZeroRoots<'roots, 'owner>>>,
    state: ProcessStateRootAuthorities,
    store: NativeSelectedResidentStoreRootAuthority<'roots>,
    holder: NativeSelectedHolderRootAuthority<'owner>,
    admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
) -> Result<dreamvm_gc::Rootset<'roots>, ()> {
    let process = process_cell
        .take()
        .expect("one native inbox installation admits roots at most once");
    let (mut roots, zero, refresh) = admit_native_selected_process_roots(
        process,
        state,
        store,
        holder,
        admission,
        NativeSelectedRootOrder::ProcessVisit,
    )
    .map_err(|_| ())?;
    roots.retain_post_rewrite(refresh);
    retained_zero_roots.set(Some(zero));
    Ok(roots)
}

/// Install one native-only selected arrival against the exact process word
/// census and its retained Store, state, and execution-owner proofs.
#[cfg(not(feature = "beam"))]
#[allow(
    clippy::result_large_err,
    clippy::type_complexity,
    clippy::too_many_arguments,
    reason = "the exact process, store and holder root proofs stay separate; refusal returns the original publication and prepared failure signal without allocating"
)]
pub(crate) fn install_native_selected_resident_inbox_publication<'roots, 'owner>(
    publication: PrevalidatedResidentStagedPublication,
    process: &'roots mut dreamvm_process::Process,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    atom_table: &AtomTable,
    state: ProcessStateRootAuthorities,
    store: NativeSelectedResidentStoreRootAuthority<'roots>,
    holder: NativeSelectedHolderRootAuthority<'owner>,
) -> Result<
    (
        SchedulerResidentInboxPostcommitPublication,
        Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ),
    (
        ResidentInboxPublicationInstallFailure<()>,
        Option<dreamvm_process::PreparedResidentSignalDelivery>,
    ),
> {
    let incoming_message_allocation = matches!(
        &publication,
        PrevalidatedResidentStagedPublication::Message(_)
    )
    .then(|| {
        heap_scope.incoming_message_allocation(!process.effective_message_queue_data_off_heap(), 0)
    })
    .flatten();
    let (publication, system_task_failure) = publication.into_selected_system_task_install_parts();
    let retained_zero_roots =
        std::cell::Cell::<Option<NativeSelectedZeroRoots<'roots, 'owner>>>::new(None);
    let process_cell = std::cell::Cell::new(Some(process));
    let reserve_fragment_slot = || {
        let result = if let Some(mut zero_roots) = retained_zero_roots.take() {
            let result = zero_roots.try_reserve_next_inbox_fragment_slot();
            retained_zero_roots.set(Some(zero_roots));
            result
        } else {
            let process = process_cell
                .take()
                .expect("Fragment placement retains an inbox reservation authority");
            let result = process.try_reserve_next_inbox_fragment_slot();
            process_cell.set(Some(process));
            result
        };
        result.map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
    };
    macro_rules! admit {
        () => {
            |admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>| {
                admit_native_inbox_install_roots(
                    &process_cell,
                    &retained_zero_roots,
                    state,
                    store,
                    holder,
                    admission,
                )
            }
        };
    }
    macro_rules! install {
        ($publication:expr $(, $incoming:expr)?) => {
            $publication.install_for_scheduler_terminal(
                heap_scope,
                term_lease,
                $($incoming,)?
                atom_table,
                admit!(),
            )
        };
    }
    macro_rules! install_message {
        ($publication:expr, $incoming:expr) => {
            $publication.install_for_scheduler_terminal_with_fragment_slot(
                heap_scope,
                term_lease,
                $incoming,
                atom_table,
                admit!(),
                reserve_fragment_slot,
            )
        };
    }
    let installed = match publication {
        PrevalidatedResidentStagedPublication::Message(publication) => {
            install_message!(publication, incoming_message_allocation)
        }
        PrevalidatedResidentStagedPublication::Signal(publication) => publication
            .install_for_scheduler_terminal_with_fragment_slot(
                heap_scope,
                term_lease,
                atom_table,
                admit!(),
                reserve_fragment_slot,
            ),
        PrevalidatedResidentStagedPublication::Identity(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SystemTaskReply(publication) => {
            install!(publication)
        }
        PrevalidatedResidentStagedPublication::CallTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SendTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SeqTraceSend(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::ExitTrace(publication) => install!(publication),
        PrevalidatedResidentStagedPublication::SeqTraceReceive(publication) => {
            install!(publication)
        }
        PrevalidatedResidentStagedPublication::SystemTaskRequest { .. } => {
            unreachable!("the selected system task fallback separates before installation")
        }
    };
    let retained_zero_roots = retained_zero_roots.take();
    let postcommit = match installed {
        Ok(postcommit) => postcommit,
        Err(failure) => return Err((failure, system_task_failure)),
    };
    if let Some(zero_roots) = &retained_zero_roots {
        zero_roots.retain();
    }
    #[allow(
        clippy::drop_non_drop,
        reason = "release the exact inventory proof borrow before returning the committed publication"
    )]
    drop(retained_zero_roots);
    Ok((postcommit, system_task_failure))
}

pub(crate) fn recover_running_resident_inbox_front<InventoryError>(
    failure: ResidentInboxPublicationInstallFailure<InventoryError>,
) -> Result<StagedEntry, ()> {
    match failure {
        ResidentInboxPublicationInstallFailure::RetryMessage { message, .. } => {
            Ok(StagedEntry::ResidentMessage(message))
        }
        ResidentInboxPublicationInstallFailure::RetrySignal { recipe, .. } => {
            Ok(StagedEntry::Signal(Box::new(
                dreamvm_process::StagedSignal::from_resident_recipe_for_scheduler(recipe),
            )))
        }
        ResidentInboxPublicationInstallFailure::RetrySystemTaskReply { recipe, .. } => {
            Ok(StagedEntry::ResidentSystemTaskReply(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::RetryCallTrace { recipe, .. } => {
            Ok(StagedEntry::ResidentCallTrace(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::RetrySendTrace { recipe, .. } => {
            Ok(StagedEntry::ResidentSendTrace(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::RetrySeqTraceSend { recipe, .. } => {
            Ok(StagedEntry::ResidentSeqTraceSend(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::RetryExitTrace { recipe, .. } => {
            Ok(StagedEntry::ResidentExitTrace(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive { recipe, .. } => {
            Ok(StagedEntry::ResidentSeqTraceReceive(Box::new(recipe)))
        }
        ResidentInboxPublicationInstallFailure::MessagePreparation
        | ResidentInboxPublicationInstallFailure::SignalPreparation
        | ResidentInboxPublicationInstallFailure::SystemTaskReplyPreparation
        | ResidentInboxPublicationInstallFailure::CallTracePreparation
        | ResidentInboxPublicationInstallFailure::SendTracePreparation
        | ResidentInboxPublicationInstallFailure::SeqTraceSendPreparation
        | ResidentInboxPublicationInstallFailure::ExitTracePreparation
        | ResidentInboxPublicationInstallFailure::SeqTraceReceivePreparation
        | ResidentInboxPublicationInstallFailure::Install(_) => Err(()),
    }
}

/// Import one immutable message owner under an already reserved destination.
///
/// `scope` is the complete destination inventory for the resident lifecycle.
/// The output word remains private until the caller consumes its opaque inbox
/// reservation after this function returns.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the transaction keeps destination admission, source owner, and publication outputs explicit"
)]
pub(crate) fn install_selected_owned_mailbox_message<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    message: OwnedTerm,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as PreparationFailure;

    let root_admission = MailboxInstallRootAdmission::new(inventory);
    let prepared = heap_scope.prepare_same_vm_owned_term_import_batch_install(
        term_lease,
        vec![message],
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        output,
        |admission| root_admission.admit(admission),
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::OwnedTerm(_)
            | PreparationFailure::OutputArity { .. }
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(ResidentMailboxPublicationFailure::ImportPreparation),
    };
    let commit = prepared
        .with_incoming_message_allocation(incoming_message_allocation)
        .install_import_batch_with_fragment_slot_and_ref_events(
            || root_admission.reserve_fragment_slot(),
            ref_events,
        )
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    root_admission.release_inventory();
    Ok(InstalledMailboxMessage::from_owned_import(commit))
}

/// Import one owned message and its sequence-token label atomically.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the atomic payload-label transaction keeps both source and output roles explicit"
)]
pub(crate) fn install_selected_owned_mailbox_pair<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    owned: Vec<OwnedTerm>,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as PreparationFailure;

    if owned.len() != 2 || output.len() != 2 {
        return Err(ResidentMailboxPublicationFailure::ImportPreparation);
    }
    let root_admission = MailboxInstallRootAdmission::new(inventory);
    let prepared = heap_scope.prepare_same_vm_owned_term_import_batch_install(
        term_lease,
        owned,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        output,
        |admission| root_admission.admit(admission),
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::OwnedTerm(_)
            | PreparationFailure::OutputArity { .. }
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(ResidentMailboxPublicationFailure::ImportPreparation),
    };
    let commit = prepared
        .with_incoming_message_allocation(incoming_message_allocation)
        .install_import_batch_with_fragment_slot_and_ref_events(
            || root_admission.reserve_fragment_slot(),
            ref_events,
        )
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    root_admission.release_inventory();
    Ok(InstalledMailboxMessage::from_owned_import(commit))
}

/// Build one native message recipe under the destination's complete roots.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the transaction keeps destination admission, build plan, and publication outputs explicit"
)]
pub(crate) fn install_selected_built_mailbox_message<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    plan: PreparedTermBuildPlan,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    let (plan, _owned) = plan
        .prepare_incoming_message_copy(&[])
        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;

    let root_map =
        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .map_err(|_| ResidentMailboxPublicationFailure::RootInventory)?;
    let root_admission = MailboxInstallRootAdmission::new(inventory);
    let prepared = heap_scope.prepare_term_build(
        term_lease,
        plan,
        root_map,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| root_admission.admit(admission),
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(PreparationFailure::Plan(_)) => {
            return Err(ResidentMailboxPublicationFailure::ImportPreparation);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::Pins(_)
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(ResidentMailboxPublicationFailure::HeapInstall),
    };
    let mut reserve_fragment_slot = || root_admission.reserve_fragment_slot();
    let commit = prepared
        .with_incoming_message_allocation(incoming_message_allocation)
        .build_message_with_fragment_slot_and_ref_events(&mut reserve_fragment_slot, ref_events)
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    let fragment_words = built.fragment_words();
    let (fragment_span, literal_area_admission_custody) =
        built.publish_into_with_fragment_span(&mut output[0]);
    root_admission.release_inventory();
    Ok(InstalledMailboxMessage::from_built_result(
        fragment_words,
        fragment_span,
        retirement_incident,
        literal_area_admission_custody,
    ))
}

/// Build and atomically unpack one inbound payload and trace-token label.
///
/// The direct heap transaction has one private tuple result. Both children
/// enter fixed destination slots before the caller publishes its mailbox
/// reservation, so no payload can become visible without its exact label.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the atomic payload-label build keeps the complete destination and output roles explicit"
)]
pub(crate) fn install_selected_built_mailbox_pair<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    plan: PreparedTermBuildPlan,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    let (plan, _owned) = plan
        .prepare_incoming_message_copy(&[])
        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;

    let output: &mut [ExecutionWord; 2] = output
        .try_into()
        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;
    let root_map =
        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .map_err(|_| ResidentMailboxPublicationFailure::RootInventory)?;
    let root_admission = MailboxInstallRootAdmission::new(inventory);
    let prepared = heap_scope.prepare_term_build(
        term_lease,
        plan,
        root_map,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| root_admission.admit(admission),
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(PreparationFailure::Plan(_)) => {
            return Err(ResidentMailboxPublicationFailure::ImportPreparation);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::Pins(_)
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(ResidentMailboxPublicationFailure::HeapInstall),
    };
    let mut reserve_fragment_slot = || root_admission.reserve_fragment_slot();
    let commit = prepared
        .with_incoming_message_allocation(incoming_message_allocation)
        .build_message_pair_with_fragment_slot_and_ref_events(
            &mut reserve_fragment_slot,
            ref_events,
        )
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    let (fragment_words, fragment_span, literal_area_admission_custody) = heap_scope
        .unpack_built_tuple_into_with_fragment_span(built, output)
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    root_admission.release_inventory();
    Ok(InstalledMailboxMessage::from_built_result(
        fragment_words,
        fragment_span,
        retirement_incident,
        literal_area_admission_custody,
    ))
}

/// Import owned source roles and build one mailbox value in a single install.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "complete inventory, source recipe and original incoming fit stay explicit at the sole mailbox installation"
)]
pub(crate) fn install_selected_owned_built_mailbox_message<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    owned: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

    let (plan, owned) = plan
        .prepare_incoming_message_copy(&owned)
        .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?;

    let root_admission = MailboxInstallRootAdmission::new(inventory);
    let prepared = heap_scope.prepare_same_vm_owned_term_term_build(
        term_lease,
        owned,
        plan,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| root_admission.admit(admission),
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(PreparationFailure::Build(_)) => {
            return Err(ResidentMailboxPublicationFailure::ImportPreparation);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(ResidentMailboxPublicationFailure::HeapInstall),
    };
    let mut reserve_fragment_slot = || root_admission.reserve_fragment_slot();
    let commit = prepared
        .with_incoming_message_allocation(incoming_message_allocation)
        .install_message_with_fragment_slot_and_ref_events(&mut reserve_fragment_slot, ref_events)
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    let fragment_words = built.fragment_words();
    let (fragment_span, literal_area_admission_custody) =
        built.publish_into_with_fragment_span(&mut output[0]);
    root_admission.release_inventory();
    Ok(InstalledMailboxMessage::from_built_result(
        fragment_words,
        fragment_span,
        retirement_incident,
        literal_area_admission_custody,
    ))
}

/// Install one mailbox payload under any complete selected resident inventory.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the selected payload dispatcher passes the same explicit destination and publication boundary to each variant"
)]
pub(crate) fn install_selected_mailbox_payload<'roots, I>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    inventory: I,
    atom_table: &AtomTable,
    payload: SelectedMailboxPayload,
    output: &mut [ExecutionWord],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
) -> Result<InstalledMailboxMessage, ResidentMailboxPublicationFailure>
where
    I: ResidentInboxRootInventory<'roots>,
{
    match payload {
        SelectedMailboxPayload::Owned(message) => install_selected_owned_mailbox_message(
            heap_scope,
            term_lease,
            incoming_message_allocation,
            inventory,
            atom_table,
            message,
            output,
            ref_events,
        ),
        SelectedMailboxPayload::OwnedPair(owned) => install_selected_owned_mailbox_pair(
            heap_scope,
            term_lease,
            incoming_message_allocation,
            inventory,
            atom_table,
            owned,
            output,
            ref_events,
        ),
        SelectedMailboxPayload::Build(plan) => install_selected_built_mailbox_message(
            heap_scope,
            term_lease,
            incoming_message_allocation,
            inventory,
            atom_table,
            plan,
            output,
            ref_events,
        ),
        SelectedMailboxPayload::BuildPair(plan) => install_selected_built_mailbox_pair(
            heap_scope,
            term_lease,
            incoming_message_allocation,
            inventory,
            atom_table,
            plan,
            output,
            ref_events,
        ),
        SelectedMailboxPayload::BuildOwned { plan, owned } => {
            install_selected_owned_built_mailbox_message(
                heap_scope,
                term_lease,
                incoming_message_allocation,
                inventory,
                atom_table,
                owned,
                plan,
                output,
                ref_events,
            )
        }
    }
}

/// Install one file-device apply-result attempt while its source stays
/// recoverable until complete destination-root admission.
#[cfg(feature = "beam")]
pub(crate) enum SelectedDeviceApplyInstallFailure {
    Retry {
        failure: ResidentMailboxPublicationFailure,
    },
    Fatal {
        failure: ResidentMailboxPublicationFailure,
        retirement_incident: bool,
    },
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the device transaction retains its guarded source, reservation, destination admission, and publication output explicitly"
)]
pub(crate) fn install_selected_device_apply_mailbox_message<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    inventory: RunningRootInventory<'roots>,
    atom_table: &AtomTable,
    owned: &mut Option<Vec<OwnedTerm>>,
    plan: &mut Option<PreparedTermBuildPlan>,
    reservation: &mut dreamvm_process::InboxMessageInsertionReservation,
    output: &mut [ExecutionWord],
    #[cfg(test)] inject_root_scratch_failure: bool,
) -> Result<bool, SelectedDeviceApplyInstallFailure> {
    use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

    #[cfg(test)]
    if inject_root_scratch_failure {
        return Err(SelectedDeviceApplyInstallFailure::Retry {
            failure: ResidentMailboxPublicationFailure::RootScratchAllocation,
        });
    }
    let mut retained_zero_roots = None;
    let installer = heap_scope.prepare_guarded_owned_term_term_build(
        term_lease,
        owned,
        plan,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| {
            let inventory = inventory.admit(admission)?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
        },
    );
    let installer = match installer {
        Ok(installer) => installer,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(SelectedDeviceApplyInstallFailure::Fatal {
                failure: ResidentMailboxPublicationFailure::RootInventory,
                retirement_incident: false,
            });
        }
        Err(PreparationFailure::Build(_)) => {
            return Err(SelectedDeviceApplyInstallFailure::Fatal {
                failure: ResidentMailboxPublicationFailure::ImportPreparation,
                retirement_incident: false,
            });
        }
        Err(
            PreparationFailure::RootScratchAllocationFailure | PreparationFailure::EncodeFenced,
        ) => {
            return Err(SelectedDeviceApplyInstallFailure::Retry {
                failure: ResidentMailboxPublicationFailure::RootScratchAllocation,
            });
        }
        Err(PreparationFailure::TermDomain(_)) => {
            return Err(SelectedDeviceApplyInstallFailure::Fatal {
                failure: ResidentMailboxPublicationFailure::HeapInstall,
                retirement_incident: false,
            });
        }
    };
    let retained_zero_roots =
        retained_zero_roots.expect("a prepared device result admitted every destination root");
    let commit = match installer.install_recoverable() {
        Ok(commit) => commit,
        Err(failure) => {
            *owned = Some(failure.owned);
            *plan = Some(failure.plan);
            if !failure.failure.retirement_incident
                && matches!(
                    failure.failure.rejection,
                    dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure
                )
            {
                return Err(SelectedDeviceApplyInstallFailure::Retry {
                    failure: ResidentMailboxPublicationFailure::HeapInstallAllocation,
                });
            }
            return Err(SelectedDeviceApplyInstallFailure::Fatal {
                failure: ResidentMailboxPublicationFailure::HeapInstall,
                retirement_incident: failure.failure.retirement_incident,
            });
        }
    };
    let (mut built, _objects, _words, retirement_incident) = commit.into_parts();
    let literal_area_admissions = built.take_literal_area_admission_custody();
    built.publish_into(&mut output[0]);
    reservation.retain_literal_area_admissions(literal_area_admissions);
    drop(retained_zero_roots);
    Ok(retirement_incident)
}
