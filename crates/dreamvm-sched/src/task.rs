//! Scheduler-owned execution state for one BEAM process.
//!
//! [`Task`] combines interpreter state with the immutable code generation and
//! scheduling metadata needed to run a process. The resident store co-owns it
//! with the process lifecycle record, so heap, mailbox, links, monitors, flags,
//! and status are not duplicated here. `dreamvm-sched` is the layer that
//! composes those records because the process and interpreter crates do not
//! depend on each other.

use std::sync::Arc;

use dreamvm_code_server::ActivatedExecutionModule;

use dreamvm_interp::{
    ListDeconstructionRequest, ModuleInfoMaterializationRequest, OperandMaterializationRequest,
    PutRecordMaterializationRequest, ResidentNifInitRequest, ResidentPersistentTermRequest,
    ResidentReceiveRemovalRequest, ResidentStatelessBifRequest, RuntimeDebuggerSendRequest,
    SelectValMaterializationRequest, SelectedCallTraceEmissionRequest, SelectedSendRequest,
    SelectedTracePatternSourceRequest, TupleElementProjectionRequest,
    UpdateRecordMaterializationRequest, WritableConstructionSettlementRequest,
    WritableInitializationRequest,
};
use dreamvm_interp::ProcessImpl;
use dreamvm_term::Pid;

use dreamvm_term::{PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceRejection};

/// Typed scheduler destination retained by one hidden on-load coordinator.
pub(crate) enum OnLoadCoordinatorDestination {
    CodeService {
        operation: crate::code_service::OperationId,
    },
    Autoload {
        module: erly_symbols::Atom,
        intent: crate::autoload::FlightId,
    },
}

/// Sole fallibly admitted storage for one resident materialization purpose.
/// Empty storage persists while a purpose is loaned to postlease work.
#[derive(Default)]
pub(crate) struct ResidentMaterializationSeat(Vec<Option<PendingResidentMaterialization>>);

#[cfg(all(test, feature = "beam"))]
std::thread_local! {
    static REJECT_NEXT_MATERIALIZATION_SEAT_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, feature = "beam"))]
pub(crate) fn reject_next_materialization_seat_allocation_for_test() {
    REJECT_NEXT_MATERIALIZATION_SEAT_ALLOCATION.with(|reject| reject.set(true));
}

impl ResidentMaterializationSeat {
    pub(crate) fn try_admit(&mut self) -> Result<(), std::collections::TryReserveError> {
        if self.0.is_empty() {
            #[cfg(all(test, feature = "beam"))]
            if REJECT_NEXT_MATERIALIZATION_SEAT_ALLOCATION.with(|reject| reject.replace(false)) {
                // Use the allocator API's typed capacity refusal without allocating.
                self.0.try_reserve_exact(usize::MAX)?;
            }
            self.0.try_reserve_exact(1)?;
            self.0.push(None);
        }
        Ok(())
    }

    pub(crate) fn is_some(&self) -> bool {
        self.as_ref().is_some()
    }
    pub(crate) fn is_none(&self) -> bool {
        self.as_ref().is_none()
    }
    pub(crate) fn as_ref(&self) -> Option<&PendingResidentMaterialization> {
        self.0.first().and_then(Option::as_ref)
    }
    pub(crate) fn as_mut(&mut self) -> Option<&mut PendingResidentMaterialization> {
        self.0.first_mut().and_then(Option::as_mut)
    }
    pub(crate) fn take(&mut self) -> Option<PendingResidentMaterialization> {
        self.0.first_mut().and_then(Option::take)
    }
    pub(crate) fn replace(
        &mut self,
        value: PendingResidentMaterialization,
    ) -> Option<PendingResidentMaterialization> {
        self.0
            .first_mut()
            .expect("materialization effects require admitted storage")
            .replace(value)
    }
    pub(crate) fn set(&mut self, value: Option<PendingResidentMaterialization>) {
        *self
            .0
            .first_mut()
            .expect("materialization effects require admitted storage") = value;
    }
    pub(crate) fn withdraw(&mut self) -> Self {
        std::mem::take(self)
    }
    pub(crate) fn release_empty(&mut self) {
        assert!(
            self.is_none(),
            "only an empty materialization seat can be released"
        );
        self.0 = Vec::new();
    }
}

/// Exact prepublication request retained while a runnable resident reparks.
// Advancing or retaining a prepared effect uses its preadmitted cold seat.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentMaterialization {
    Operand(OperandMaterializationRequest),
    ListDeconstruction(ListDeconstructionRequest),
    TupleElement(TupleElementProjectionRequest),
    UpdateRecord(UpdateRecordMaterializationRequest),
    PersistentTerm(ResidentPersistentTermRequest),
    NifInit(ResidentNifInitRequest),
    Ets(dreamvm_interp::ResidentEtsRequest),
    SelectVal(SelectValMaterializationRequest),
    PutRecord(PutRecordMaterializationRequest),
    ModuleInfo(ModuleInfoMaterializationRequest),
    StatelessBif(ResidentStatelessBifRequest),
    SchedulerOnline(crate::offline_evacuation::PendingSchedulerOnline),
    WritableConstruction(WritableConstructionSettlementRequest),
    WritableConstructionException(WritableConstructionSettlementRequest),
    WritableInitialization(WritableInitializationRequest),
    DistSpawn(PendingResidentDistSpawn),
    LocalSpawn(PendingResidentLocalSpawn),
    NativeSpawn(crate::selected_native_spawn::PendingResidentNativeSpawn),
    ClassicBirth(PendingResidentClassicBirth),
    PrimitivePortConnect(crate::primitive_port_connect::PendingResidentPrimitivePortConnect),
    ClassicDatagram(crate::classic_datagram::PendingResidentClassicDatagram),
    PortHome(crate::port_home_operation::PendingResidentPortHome),
    TracePatternSource(SelectedTracePatternSourceRequest),
    CallTrace(PendingResidentCallTrace),
    NameRegistry(PendingResidentNameRegistry),
    RootlessTrace(crate::process_kernel::PendingSelectedRootlessTrace),
    FailedNativeBuild(PendingNativeBuildRetirement),
    FiberEval(PendingResidentFiberEval),
    FiberResolver(PendingResidentFiberResolver),
    FiberExit(PendingResidentFiberExit),
    FiberTimerArm(PendingResidentFiberTimerArm),
    FiberGenCall(PendingResidentFiberGenCall),
    FiberMultiCall(PendingResidentFiberMultiCall),
    MailboxAwaitStart(PendingResidentMailboxAwaitSeed),
    CallbackResume(dreamvm_error::TrapFuture),
    Send(PendingResidentSend),
    InetControl(PendingResidentInetControl),
    ReceiveRemoval(PendingResidentReceiveRemoval),
    ExceptionFrom(PendingResidentExceptionFromSequence),
}

impl PendingResidentMaterialization {
    pub(crate) fn has_pending_process_trace_prefix(&self) -> bool {
        match self {
            Self::CallTrace(_) | Self::ExceptionFrom(_) => true,
            Self::Send(pending) => match pending {
                PendingResidentSend::Prepared { ordinary, .. }
                | PendingResidentSend::RetiringNoProcess { ordinary, .. } => ordinary
                    .iter()
                    .any(|event| !matches!(event, PendingResidentOrdinarySendTrace::Dropped)),
                PendingResidentSend::BeamPreparing { ordinary, .. }
                | PendingResidentSend::RuntimeDebuggerPreparing { ordinary, .. }
                | PendingResidentSend::NativePreparing { ordinary, .. } => ordinary
                    .iter()
                    .any(|event| !matches!(event, PendingResidentOrdinarySendTrace::Dropped)),
                PendingResidentSend::SourcesPrepared { preflight, .. } => preflight
                    .ordinary
                    .iter()
                    .any(|event| !matches!(event, PendingResidentOrdinarySendTrace::Dropped)),
                PendingResidentSend::Retired(_)
                | PendingResidentSend::ClassicDatagram(_)
                | PendingResidentSend::BeamUnprepared { .. }
                | PendingResidentSend::RuntimeDebuggerUnprepared { .. }
                | PendingResidentSend::NativeUnprepared { .. } => false,
            },
            _ => false,
        }
    }

    pub(crate) fn accepted_port_trace_receipts_pending(&mut self) -> bool {
        match self {
            Self::CallTrace(pending) => pending
                .routed_port
                .as_mut()
                .is_some_and(PendingRoutedPortTrace::accepted_pending),
            Self::ExceptionFrom(pending) => match pending.current.as_mut() {
                Some(PendingResidentExceptionFromEvent::RoutedPort(routed)) => {
                    routed.accepted_pending()
                }
                _ => false,
            },
            Self::NameRegistry(pending) => {
                pending
                    .events
                    .iter_mut()
                    .flatten()
                    .any(|event| match event {
                        PendingResidentNameRegistryTrace::RoutedPort(routed) => {
                            routed.accepted_pending()
                        }
                        _ => false,
                    })
            }
            Self::Send(
                PendingResidentSend::Prepared { ordinary, .. }
                | PendingResidentSend::RetiringNoProcess { ordinary, .. },
            ) => ordinary.iter_mut().any(|event| match event {
                PendingResidentOrdinarySendTrace::RoutedPort(routed) => routed.accepted_pending(),
                _ => false,
            }),
            _ => false,
        }
    }

    /// Original admitted publication only, never a new lifecycle admission.
    pub(crate) fn needs_trace_lifecycle_progress(&self) -> bool {
        match self {
            Self::LocalSpawn(pending) => !matches!(
                pending.phase,
                PendingResidentLocalSpawnPhase::LifecycleAdmission { .. }
                    | PendingResidentLocalSpawnPhase::QuotaRefused
                    | PendingResidentLocalSpawnPhase::Ready
            ),
            Self::ClassicBirth(pending) => matches!(
                &pending.phase,
                PendingResidentClassicBirthPhase::Running {
                    lifecycle: Some(_),
                    ..
                } | PendingResidentClassicBirthPhase::Completed {
                    lifecycle: Some(_),
                    ..
                } | PendingResidentClassicBirthPhase::Published {
                    lifecycle: Some(_),
                    ..
                }
            ),
            Self::RootlessTrace(pending) => pending.needs_trace_lifecycle_progress(),
            _ => false,
        }
    }
}

/// Cleanup-only phase of the original native build transaction.
/// All sources are canonical owned roles or destination-neutral recipes;
/// no resident execution word is retained here. Retrying exception preparation
/// must select the terminal again without advancing the failed producer.
#[allow(clippy::large_enum_variant)]
pub(crate) struct PendingNativeBuildRetirement {
    pub(crate) source: Option<PendingNativeResidentSendSource>,
    pub(crate) purpose: PendingNativeBuildPurpose,
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingNativeBuildPurpose {
    Eval {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        deadline_ms: u64,
        remaining: Vec<dreamvm_nif::EncodeRecipe>,
        arguments: Vec<dreamvm_term::OwnedTerm>,
    },
    ResolverName {
        module: erly_symbols::Atom,
    },
    Exit {
        destination: PendingResidentFiberExitDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
    },
    Timer {
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        timer_ref: dreamvm_term::Ref,
        kind: dreamvm_timer::DeliveryKind,
        final_payload: bool,
    },
    GenCall {
        target: PendingResidentFiberGenCallTarget,
        reply_ref: dreamvm_term::Ref,
        deadline_abs: Option<u64>,
    },
    MultiCall(PendingResidentFiberMultiCallScatter),
    Send {
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
        completion: PendingResidentSendCompletion,
    },
}

impl PendingNativeBuildRetirement {
    fn retire_source(
        source: PendingNativeResidentSendSource,
        retain: &mut impl FnMut(std::thread::Result<()>),
    ) {
        let (owned, plan) = match source {
            PendingNativeResidentSendSource::Encode(recipe) => recipe.into_parts(),
            PendingNativeResidentSendSource::Build { owned, plan } => (owned, plan),
            PendingNativeResidentSendSource::Owned(owner) => {
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(owner),
                )));
                return;
            }
        };
        for owner in owned {
            retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(owner),
            )));
        }
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(plan),
        )));
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        };
        if let Some(source) = self.source {
            Self::retire_source(source, &mut retain);
        }
        match self.purpose {
            PendingNativeBuildPurpose::Send {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                completion,
            } => {
                for event in ordinary {
                    let result = match event {
                        PendingResidentOrdinarySendTrace::ModuleEvent(event)
                        | PendingResidentOrdinarySendTrace::PreparedModuleEvent(event)
                        | PendingResidentOrdinarySendTrace::CallbackReady(event) => event.retire(),
                        other => {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(other)))
                        }
                    };
                    retain(result);
                }
                // Keep invariant-panic cleanup of one owned role independent
                // from the remaining cohort's retirement.
                match destination {
                    PendingResidentSendDestination::LocalPid {
                        route,
                        priority,
                        roots,
                    } => {
                        for owner in roots {
                            retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                || drop(owner),
                            )));
                        }
                        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || drop((route, priority)),
                        )));
                    }
                    PendingResidentSendDestination::LocalAlias {
                        alias,
                        route,
                        priority,
                        roots,
                    } => {
                        for owner in roots {
                            retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                || drop(owner),
                            )));
                        }
                        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || drop((alias, route, priority)),
                        )));
                    }
                    destination => retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || drop(destination),
                    ))),
                }
                for route in routes {
                    retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || drop(route),
                    )));
                }
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(completion),
                )));
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop((trace_target, seq_trace_receiver, operation)),
                )));
            }
            PendingNativeBuildPurpose::Eval {
                module,
                function,
                deadline_ms,
                remaining,
                arguments,
            } => {
                for recipe in remaining {
                    Self::retire_source(
                        PendingNativeResidentSendSource::Encode(recipe),
                        &mut retain,
                    );
                }
                for owner in arguments {
                    retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || drop(owner),
                    )));
                }
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop((module, function, deadline_ms)),
                )));
            }
            PendingNativeBuildPurpose::ResolverName { module } => retain(std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(|| drop(module)),
            )),
            PendingNativeBuildPurpose::Exit {
                destination,
                trace_target,
            } => retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop((destination, trace_target)),
            ))),
            PendingNativeBuildPurpose::Timer {
                destination,
                deadline,
                timer_ref,
                kind,
                final_payload,
            } => retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop((destination, deadline, timer_ref, kind, final_payload)),
            ))),
            PendingNativeBuildPurpose::GenCall {
                target,
                reply_ref,
                deadline_abs,
            } => retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop((target, reply_ref, deadline_abs)),
            ))),
            PendingNativeBuildPurpose::MultiCall(scatter) => retain(std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(|| drop(scatter)),
            )),
        }
        first.map_or(Ok(()), Err)
    }
}

/// One scalar selected BEAM-fiber process relationship operation.
///
/// The holder deliberately lives beside, rather than inside, resident term
/// materialization. Pids and references are VM identities rather than process
/// heap roots, while the dedicated field still blocks every later fiber poll
/// until the relationship transaction either commits or selects containment.
pub(crate) enum PendingResidentFiberRelationship {
    Link {
        target: dreamvm_term::Pid,
    },
    Unlink {
        target: dreamvm_term::Pid,
        id: Option<u64>,
    },
    Monitor {
        target: dreamvm_term::Pid,
        reference: dreamvm_term::Ref,
    },
    Demonitor {
        reference: dreamvm_term::Ref,
    },
}

/// Allocation-neutral holder for one completed selected distributed spawn.
///
/// The lexical continuation has already detached every semantic role. This
/// holder keeps those exact owners alive while the scheduler reserves the
/// outbound FIFO seat and the requester's reply-state entry as one transaction.
pub(crate) struct PendingResidentDistSpawn {
    publication: Option<dreamvm_process::SelectedDistSpawnPublication>,
}

impl PendingResidentDistSpawn {
    pub(crate) fn new(publication: dreamvm_process::SelectedDistSpawnPublication) -> Self {
        Self {
            publication: Some(publication),
        }
    }

    pub(crate) fn into_inner(mut self) -> dreamvm_process::SelectedDistSpawnPublication {
        self.publication
            .take()
            .expect("a pending distributed spawn retains its exact publication")
    }
}

impl Drop for PendingResidentDistSpawn {
    fn drop(&mut self) {
        drop(self.publication.take());
    }
}

/// One bounded selected native-fiber Eval argument transaction.
///
/// Recipes remain destination-neutral until the running fiber's complete root
/// inventory admits one process-heap build. Completed arguments are canonical
/// owners in caller order. The scheduler moves them into a private child only
/// after the fiber RunLease and every owner borrow have ended.
pub(crate) struct PendingResidentFiberEval {
    module: Option<erly_symbols::Atom>,
    function: Option<erly_symbols::Atom>,
    deadline_ms: u64,
    remaining: Option<Vec<dreamvm_nif::EncodeRecipe>>,
    current: Option<PendingNativeResidentSendSource>,
    arguments: Option<Vec<dreamvm_term::OwnedTerm>>,
}

impl PendingResidentFiberEval {
    pub(crate) fn new(
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        deadline_ms: u64,
        mut recipes: Vec<dreamvm_nif::EncodeRecipe>,
    ) -> Result<Self, Vec<dreamvm_nif::EncodeRecipe>> {
        let argument_count = recipes.len();
        let mut arguments = Vec::new();
        if arguments.try_reserve_exact(argument_count).is_err()
            || arguments.capacity() != argument_count
        {
            return Err(recipes);
        }
        recipes.reverse();
        Ok(Self {
            module: Some(module),
            function: Some(function),
            deadline_ms,
            remaining: Some(recipes),
            current: None,
            arguments: Some(arguments),
        })
    }

    pub(crate) fn from_parts(
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        deadline_ms: u64,
        remaining: Vec<dreamvm_nif::EncodeRecipe>,
        current: Option<PendingNativeResidentSendSource>,
        arguments: Vec<dreamvm_term::OwnedTerm>,
    ) -> Self {
        Self {
            module: Some(module),
            function: Some(function),
            deadline_ms,
            remaining: Some(remaining),
            current,
            arguments: Some(arguments),
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        erly_symbols::Atom,
        erly_symbols::Atom,
        u64,
        Vec<dreamvm_nif::EncodeRecipe>,
        Option<PendingNativeResidentSendSource>,
        Vec<dreamvm_term::OwnedTerm>,
    ) {
        (
            self.module
                .take()
                .expect("a pending Eval retains its exact module"),
            self.function
                .take()
                .expect("a pending Eval retains its exact function"),
            self.deadline_ms,
            self.remaining
                .take()
                .expect("a pending Eval retains its remaining recipes"),
            self.current.take(),
            self.arguments
                .take()
                .expect("a pending Eval retains its built arguments"),
        )
    }
}

impl Drop for PendingResidentFiberEval {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.remaining.take());
            drop(self.current.take());
            drop(self.arguments.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Rootless postlease handoff for one fully encoded Eval request.
pub(crate) struct PreparedResidentFiberEval {
    pub(crate) module: erly_symbols::Atom,
    pub(crate) function: erly_symbols::Atom,
    pub(crate) deadline_ms: u64,
    pub(crate) arguments: Vec<dreamvm_term::OwnedTerm>,
}

/// One bounded name preparation for a process-owned registry callback.
pub(crate) struct PendingResidentFiberResolver {
    module: Option<erly_symbols::Atom>,
    name: Option<PendingNativeResidentSendSource>,
}

impl PendingResidentFiberResolver {
    pub(crate) fn new(module: erly_symbols::Atom, name: dreamvm_nif::EncodeRecipe) -> Self {
        Self::from_parts(module, PendingNativeResidentSendSource::Encode(name))
    }

    pub(crate) fn from_parts(
        module: erly_symbols::Atom,
        name: PendingNativeResidentSendSource,
    ) -> Self {
        Self {
            module: Some(module),
            name: Some(name),
        }
    }

    pub(crate) fn into_parts(mut self) -> (erly_symbols::Atom, PendingNativeResidentSendSource) {
        (
            self.module.take().expect("one resolver module"),
            self.name.take().expect("one resolver name"),
        )
    }
}

impl Drop for PendingResidentFiberResolver {
    fn drop(&mut self) {
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.name.take())))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Rootless handoff for a name completed under the original root inventory.
pub(crate) struct PreparedResidentFiberResolver {
    pub(crate) module: erly_symbols::Atom,
    pub(crate) name: dreamvm_term::OwnedTerm,
}

/// Move-only selected native-fiber `exit/2` transaction.
///
/// The unprepared state retains the exact semantic recipe. Source preparation
/// advances the sender's sequential token only after a stable local route or
/// remote queue admission exists. The prepared state contains only
/// allocation-complete destination carriers, so publication can order the
/// sequential SEND event before the exit signal without reopening the source.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentFiberExit {
    Unprepared {
        target: Pid,
        source: PendingNativeResidentSendSource,
    },
    SourcesPrepared {
        destination: PendingResidentFiberExitDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        sources: dreamvm_process::ResidentSendSources,
    },
    Prepared {
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentFiberExitPayload,
    },
}

impl PendingResidentFiberExit {
    pub(crate) fn new(target: Pid, recipe: dreamvm_nif::EncodeRecipe) -> Self {
        Self::Unprepared {
            target,
            source: PendingNativeResidentSendSource::Encode(recipe),
        }
    }
}

/// Stable selected exit destination reserved before source construction.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentFiberExitDestination {
    Local {
        target: Pid,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        roots: Vec<dreamvm_term::OwnedTerm>,
    },
    Remote {
        admission: dreamvm_process::PreparedOwnedDistExitAdmission,
    },
}

/// Allocation-complete payload half of one selected fiber exit.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentFiberExitPayload {
    LocalRecipe {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        recipe: dreamvm_process::ResidentSignalPublicationRecipe,
    },
    LocalReady(dreamvm_process::PreparedResidentSignalDelivery),
    Remote {
        admission: dreamvm_process::PreparedOwnedDistExitAdmission,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    },
}

#[cfg(feature = "beam")]
use crate::selected_timer_arm::{
    PendingNativeResidentSendSourceFlight, PendingResidentFiberTimerArmFlight,
};
pub(crate) use crate::selected_timer_arm::{
    PendingResidentFiberTimerArm, PendingResidentFiberTimerSource,
};

/// Move-only selected BEAM-fiber receive state.
///
/// The waiting form retains only scalar protocol metadata. The prepared form
/// owns the process-issued rootless removal proof plus immutable message and
/// receive-trace sources. The ready form is the sole postcommit handoff to the
/// next fiber poll. No form contains a process word or resident borrow.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentFiberReceive {
    Waiting {
        refs: Vec<dreamvm_term::Ref>,
        select_any: bool,
        deadline_abs: Option<u64>,
        purpose: PendingResidentFiberReceivePurpose,
    },
    Prepared {
        refs: Vec<dreamvm_term::Ref>,
        select_any: bool,
        deadline_abs: Option<u64>,
        removal: dreamvm_process::PreparedResidentFiberReceiveRemoval,
        message: PendingFiberReceiveMessage,
        trace: Option<PendingResidentReceiveTrace>,
        watched_index: usize,
        kind: dreamvm_process::ResidentFiberReceiveMatchKind,
        purpose: PendingResidentFiberReceivePurpose,
    },
    Ready {
        resume: PendingFiberReceiveResume,
    },
}

/// Scalar receive semantics retained beside one selected fiber wait.
pub(crate) enum PendingResidentFiberReceivePurpose {
    Message,
    GenCall {
        reply_ref: dreamvm_term::Ref,
        server: dreamvm_process::FiberCallTarget,
        monitor: PendingResidentFiberMonitorAdmission,
        reply_path: Box<[dreamvm_term::OwnedTermRolePath]>,
        down_path: Box<[dreamvm_term::OwnedTermRolePath]>,
    },
    GenCallReady {
        reply_ref: dreamvm_term::Ref,
        server: dreamvm_process::FiberCallTarget,
        monitor: PendingResidentFiberMonitorAdmission,
    },
    MultiCall {
        monitors: PendingResidentFiberMultiCallMonitors,
        outcomes: PendingResidentFiberMultiCallOutcomes,
    },
    MultiCallReady {
        monitors: PendingResidentFiberMultiCallMonitors,
        outcomes: PendingResidentFiberMultiCallOutcomes,
        watched_index: usize,
    },
}

/// Preallocated target-half authority for one selected fiber monitor.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentFiberMonitorAdmission {
    Resident,
    Routed {
        monitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        demonitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    Distributed {
        monitor: Option<dreamvm_process::PreparedSelectedDistMonitorAdmission>,
        demonitor: Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>,
    },
}

/// Exact issuing call retained until mailbox send prepublication.
pub(crate) enum PendingResidentMailboxAwaitCall {
    Process(dreamvm_interp::ResidentProcessBifCall),
    Stateless(dreamvm_interp::PreparedResidentStatelessBifTarget),
}

/// Rootless, once-minted selected mailbox-await seed retained before request
/// send admission. Retries keep the same alias, monitor, timeout identity,
/// lexical call, and recipe, so no visible protocol identity can be reminted.
pub(crate) struct PendingResidentMailboxAwaitSeed {
    call: Option<PendingResidentMailboxAwaitCall>,
    target: Option<Pid>,
    timeout_ms: Option<u64>,
    recipe: Option<Box<dyn dreamvm_error::MailboxResumeRecipe + Send>>,
    reply_alias: dreamvm_term::Ref,
    monitor_ref: dreamvm_term::Ref,
    timeout_ref: Option<dreamvm_term::Ref>,
    timeout_deadline: Option<u64>,
}

impl PendingResidentMailboxAwaitSeed {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        call: PendingResidentMailboxAwaitCall,
        target: Pid,
        timeout_ms: Option<u64>,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
        reply_alias: dreamvm_term::Ref,
        monitor_ref: dreamvm_term::Ref,
        timeout_ref: Option<dreamvm_term::Ref>,
        timeout_deadline: Option<u64>,
    ) -> Self {
        Self {
            call: Some(call),
            target: Some(target),
            timeout_ms,
            recipe: Some(recipe),
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
        }
    }

    // Consume the complete ordered await protocol in one move-only handoff.
    #[allow(clippy::type_complexity)]
    pub(crate) fn into_parts(
        mut self,
    ) -> (
        PendingResidentMailboxAwaitCall,
        Pid,
        Option<u64>,
        Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
        dreamvm_term::Ref,
        dreamvm_term::Ref,
        Option<dreamvm_term::Ref>,
        Option<u64>,
    ) {
        (
            self.call
                .take()
                .expect("one mailbox await retains its lexical call"),
            self.target
                .take()
                .expect("one mailbox await retains its target"),
            self.timeout_ms,
            self.recipe
                .take()
                .expect("one mailbox await retains its recipe"),
            self.reply_alias.clone(),
            self.monitor_ref.clone(),
            self.timeout_ref.take(),
            self.timeout_deadline,
        )
    }
}

impl Drop for PendingResidentMailboxAwaitSeed {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.recipe.take());
            drop(self.call.take());
            drop(self.target.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Monitor publication retained by one selected BEAM mailbox-await start.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentMailboxAwaitMonitor {
    Resident {
        noproc: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    Routed {
        monitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        demonitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        noproc: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    Distributed {
        monitor: Option<dreamvm_process::PreparedSelectedDistMonitorAdmission>,
        demonitor: Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>,
    },
}

/// One fully admitted selected native mailbox-await start transaction.
///
/// Every field is rootless. The process holder, alias, monitor, timer, direct
/// BIF continuation, and request send remain invisible until the common send
/// terminal reaches its allocation-free prepublication boundary.
pub(crate) struct PendingResidentMailboxAwaitStart {
    pub(crate) call: Option<PendingResidentMailboxAwaitCall>,
    pub(crate) admission: Option<dreamvm_process::SelectedMailboxAwaitAdmission>,
    pub(crate) alias: Option<dreamvm_process::SelectedProcessAliasReservation>,
    pub(crate) monitor: PendingResidentMailboxAwaitMonitor,
    pub(crate) target: Pid,
    pub(crate) reply_alias: dreamvm_term::Ref,
    pub(crate) monitor_ref: dreamvm_term::Ref,
    pub(crate) timeout_ref: Option<dreamvm_term::Ref>,
    pub(crate) timeout_deadline: Option<u64>,
    pub(crate) generation: Option<core::num::NonZeroU64>,
}

/// One preallocated monitor and reply projection in a selected multi-call wait.
pub(crate) struct PendingResidentFiberMultiCallMonitor {
    pub(crate) outcome_index: usize,
    pub(crate) reply_ref: dreamvm_term::Ref,
    pub(crate) server: dreamvm_process::FiberCallTarget,
    pub(crate) monitor: PendingResidentFiberMonitorAdmission,
    pub(crate) reply_path: Box<[dreamvm_term::OwnedTermRolePath]>,
    pub(crate) down_path: Box<[dreamvm_term::OwnedTermRolePath]>,
}

/// Contained monitor admissions retained across one selected gather.
pub(crate) struct PendingResidentFiberMultiCallMonitors(
    Option<Vec<PendingResidentFiberMultiCallMonitor>>,
);

impl PendingResidentFiberMultiCallMonitors {
    pub(crate) fn new(monitors: Vec<PendingResidentFiberMultiCallMonitor>) -> Self {
        Self(Some(monitors))
    }
}

impl std::ops::Deref for PendingResidentFiberMultiCallMonitors {
    type Target = Vec<PendingResidentFiberMultiCallMonitor>;

    fn deref(&self) -> &Self::Target {
        self.0
            .as_ref()
            .expect("a selected multi-call monitor holder remains installed")
    }
}

impl std::ops::DerefMut for PendingResidentFiberMultiCallMonitors {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
            .as_mut()
            .expect("a selected multi-call monitor holder remains installed")
    }
}

impl Drop for PendingResidentFiberMultiCallMonitors {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.0.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Contained, pre-reserved result slots retained across one selected gather.
pub(crate) struct PendingResidentFiberMultiCallOutcomes(
    Option<
        Vec<(
            dreamvm_term::Pid,
            dreamvm_fiber::channel::MultiCallCompletion,
        )>,
    >,
);

impl PendingResidentFiberMultiCallOutcomes {
    pub(crate) fn new(
        outcomes: Vec<(
            dreamvm_term::Pid,
            dreamvm_fiber::channel::MultiCallCompletion,
        )>,
    ) -> Self {
        Self(Some(outcomes))
    }

    pub(crate) fn into_inner(
        mut self,
    ) -> Vec<(
        dreamvm_term::Pid,
        dreamvm_fiber::channel::MultiCallCompletion,
    )> {
        self.0
            .take()
            .expect("a selected multi-call retains its exact result slots")
    }
}

impl std::ops::Deref for PendingResidentFiberMultiCallOutcomes {
    type Target = Vec<(
        dreamvm_term::Pid,
        dreamvm_fiber::channel::MultiCallCompletion,
    )>;

    fn deref(&self) -> &Self::Target {
        self.0
            .as_ref()
            .expect("a selected multi-call result holder remains installed")
    }
}

impl std::ops::DerefMut for PendingResidentFiberMultiCallOutcomes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
            .as_mut()
            .expect("a selected multi-call result holder remains installed")
    }
}

impl Drop for PendingResidentFiberMultiCallOutcomes {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.0.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

impl PendingResidentFiberMultiCallMonitor {
    // Return the monitor and demonitor role paths as one matched pair.
    #[allow(clippy::type_complexity)]
    pub(crate) fn try_paths() -> Result<
        (
            Box<[dreamvm_term::OwnedTermRolePath]>,
            Box<[dreamvm_term::OwnedTermRolePath]>,
        ),
        (),
    > {
        fn one(
            path: dreamvm_term::OwnedTermRolePath,
        ) -> Result<Box<[dreamvm_term::OwnedTermRolePath]>, ()> {
            let mut paths = Vec::new();
            paths.try_reserve_exact(1).map_err(|_| ())?;
            if paths.capacity() != 1 {
                return Err(());
            }
            paths.push(path);
            Ok(paths.into_boxed_slice())
        }

        Ok((
            one(dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(1)
                .map_err(|_| ())?)?,
            one(dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(4)
                .map_err(|_| ())?)?,
        ))
    }
}

/// Move-only selected multi-call scatter retained across per-target sends.
pub(crate) enum PendingResidentFiberMultiCall {
    Unprepared(PendingResidentFiberMultiCallUnprepared),
    Scatter(PendingResidentFiberMultiCallScatter),
}

/// Contained application ingress before the scatter workspace is admitted.
pub(crate) struct PendingResidentFiberMultiCallUnprepared {
    servers: Option<Vec<dreamvm_messaging::Dest>>,
    request: Option<PendingNativeResidentSendSource>,
    deadline_abs: Option<u64>,
}

impl PendingResidentFiberMultiCallUnprepared {
    pub(crate) fn new(
        servers: Vec<dreamvm_messaging::Dest>,
        request: PendingNativeResidentSendSource,
        deadline_abs: Option<u64>,
    ) -> Self {
        Self {
            servers: Some(servers),
            request: Some(request),
            deadline_abs,
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        Vec<dreamvm_messaging::Dest>,
        PendingNativeResidentSendSource,
        Option<u64>,
    ) {
        (
            self.servers
                .take()
                .expect("an unprepared multi-call retains its exact destinations"),
            self.request
                .take()
                .expect("an unprepared multi-call retains its exact request"),
            self.deadline_abs,
        )
    }
}

impl Drop for PendingResidentFiberMultiCallUnprepared {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.request.take());
            drop(self.servers.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Allocation-complete scatter workspace shared by every target send.
pub(crate) struct PendingResidentFiberMultiCallScatter {
    pub(crate) request: PendingResidentFiberMultiCallRequest,
    pub(crate) reply_refs: Vec<dreamvm_term::Ref>,
    pub(crate) refs: Vec<dreamvm_term::Ref>,
    pub(crate) monitors: PendingResidentFiberMultiCallMonitors,
    pub(crate) outcomes: PendingResidentFiberMultiCallOutcomes,
    pub(crate) next_index: usize,
    pub(crate) deadline_abs: Option<u64>,
    pub(crate) timer_armed: bool,
}

/// Contained canonical request source shared by every scatter target.
pub(crate) struct PendingResidentFiberMultiCallRequest(Option<PendingNativeResidentSendSource>);

impl PendingResidentFiberMultiCallRequest {
    pub(crate) fn new(request: PendingNativeResidentSendSource) -> Self {
        Self(Some(request))
    }

    pub(crate) fn take(&mut self) -> Option<PendingNativeResidentSendSource> {
        self.0.take()
    }

    pub(crate) fn restore(&mut self, request: PendingNativeResidentSendSource) {
        assert!(self.0.replace(request).is_none());
    }

    pub(crate) fn as_ref(&self) -> Option<&PendingNativeResidentSendSource> {
        self.0.as_ref()
    }
}

impl Drop for PendingResidentFiberMultiCallRequest {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.0.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

impl PendingResidentFiberMultiCall {
    pub(crate) fn new(
        servers: Vec<dreamvm_messaging::Dest>,
        request: dreamvm_nif::EncodeRecipe,
        deadline_abs: Option<u64>,
    ) -> Self {
        Self::Unprepared(PendingResidentFiberMultiCallUnprepared::new(
            servers,
            PendingNativeResidentSendSource::Encode(request),
            deadline_abs,
        ))
    }
}

impl PendingResidentFiberReceive {
    pub(crate) fn waiting_message(refs: Vec<dreamvm_term::Ref>, deadline_abs: Option<u64>) -> Self {
        Self::Waiting {
            refs,
            select_any: false,
            deadline_abs,
            purpose: PendingResidentFiberReceivePurpose::Message,
        }
    }

    pub(crate) fn waiting_any(deadline_abs: Option<u64>) -> Self {
        Self::Waiting {
            refs: Vec::new(),
            select_any: true,
            deadline_abs,
            purpose: PendingResidentFiberReceivePurpose::Message,
        }
    }

    pub(crate) fn try_waiting_gen_call(
        reply_ref: dreamvm_term::Ref,
        server: dreamvm_process::FiberCallTarget,
        deadline_abs: Option<u64>,
        monitor: PendingResidentFiberMonitorAdmission,
    ) -> Result<Self, ()> {
        fn one_path(
            path: dreamvm_term::OwnedTermRolePath,
        ) -> Result<Box<[dreamvm_term::OwnedTermRolePath]>, ()> {
            let mut paths = Vec::new();
            paths.try_reserve_exact(1).map_err(|_| ())?;
            if paths.capacity() != 1 {
                return Err(());
            }
            paths.push(path);
            Ok(paths.into_boxed_slice())
        }

        let mut refs = Vec::new();
        refs.try_reserve_exact(1).map_err(|_| ())?;
        if refs.capacity() != 1 {
            return Err(());
        }
        refs.push(reply_ref.clone());
        let reply_path = one_path(
            dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(1)
                .map_err(|_| ())?,
        )?;
        let down_path = one_path(
            dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(4)
                .map_err(|_| ())?,
        )?;
        Ok(Self::Waiting {
            refs,
            select_any: false,
            deadline_abs,
            purpose: PendingResidentFiberReceivePurpose::GenCall {
                reply_ref,
                server,
                monitor,
                reply_path,
                down_path,
            },
        })
    }
}

/// Contained immutable application message held behind receive publication.
pub(crate) struct PendingFiberReceiveMessage(Option<dreamvm_term::OwnedTerm>);

impl PendingFiberReceiveMessage {
    pub(crate) fn new(message: dreamvm_term::OwnedTerm) -> Self {
        Self(Some(message))
    }

    pub(crate) fn into_inner(mut self) -> dreamvm_term::OwnedTerm {
        self.0
            .take()
            .expect("a pending fiber receive retains its exact message")
    }
}

impl Drop for PendingFiberReceiveMessage {
    fn drop(&mut self) {
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.0.take())))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// Contained postcommit payload installed for exactly one later fiber poll.
pub(crate) struct PendingFiberReceiveResume(Option<dreamvm_fiber::Resume>);

impl PendingFiberReceiveResume {
    pub(crate) fn new(resume: dreamvm_fiber::Resume) -> Self {
        Self(Some(resume))
    }

    pub(crate) fn into_inner(mut self) -> dreamvm_fiber::Resume {
        self.0
            .take()
            .expect("a ready fiber receive retains its exact resume payload")
    }
}

impl Drop for PendingFiberReceiveResume {
    fn drop(&mut self) {
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.0.take())))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// A selected fiber gen-call target before any monitor or timer is visible.
pub(crate) enum PendingResidentFiberGenCallTarget {
    Pid(Pid),
    Missing,
    Unsupported,
    RemoteName {
        name: erly_symbols::Atom,
        node: erly_symbols::NodeName,
    },
}

/// Source progression for one selected fiber gen-call envelope.
pub(crate) enum PendingResidentFiberGenCallSource {
    Request(PendingNativeResidentSendSource),
    Envelope(dreamvm_nif::EncodeRecipe),
}

/// Move-only pre-send gen-call transaction.
///
/// Request construction and envelope sealing may retry before the monitor,
/// deadline, or common send becomes visible. The holder contains every owned
/// source and retires it under containment if process exit destroys the Task.
pub(crate) struct PendingResidentFiberGenCall {
    target: Option<PendingResidentFiberGenCallTarget>,
    source: Option<PendingResidentFiberGenCallSource>,
    reply_ref: Option<dreamvm_term::Ref>,
    deadline_abs: Option<u64>,
}

impl PendingResidentFiberGenCall {
    pub(crate) fn new(
        target: PendingResidentFiberGenCallTarget,
        request: dreamvm_nif::EncodeRecipe,
        reply_ref: dreamvm_term::Ref,
        deadline_abs: Option<u64>,
    ) -> Self {
        Self {
            target: Some(target),
            source: Some(PendingResidentFiberGenCallSource::Request(
                PendingNativeResidentSendSource::Encode(request),
            )),
            reply_ref: Some(reply_ref),
            deadline_abs,
        }
    }

    pub(crate) fn from_parts(
        target: PendingResidentFiberGenCallTarget,
        source: PendingResidentFiberGenCallSource,
        reply_ref: dreamvm_term::Ref,
        deadline_abs: Option<u64>,
    ) -> Self {
        Self {
            target: Some(target),
            source: Some(source),
            reply_ref: Some(reply_ref),
            deadline_abs,
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        PendingResidentFiberGenCallTarget,
        PendingResidentFiberGenCallSource,
        dreamvm_term::Ref,
        Option<u64>,
    ) {
        let source = self
            .source
            .take()
            .expect("a pending fiber gen-call retains its exact source");
        let target = self
            .target
            .take()
            .expect("a pending fiber gen-call retains its exact target");
        let reply_ref = self
            .reply_ref
            .take()
            .expect("a pending fiber gen-call retains its exact reference");
        (target, source, reply_ref, self.deadline_abs)
    }
}

impl Drop for PendingResidentFiberGenCall {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.source.take());
            drop(self.target.take());
            drop(self.reply_ref.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// One selected `exception_from` event retained across route preparation.
///
/// The unprepared form owns the exact call-entry mark and one immutable clone
/// of the exception value. The prepared form has consumed both into the
/// destination-neutral process recipe. Neither form retains a process word,
/// resident owner, registry borrow, or destination route.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentExceptionFromEvent {
    Unprepared {
        mark: dreamvm_bif_erlang::trace::SelectedExceptionFromTraceMark,
        value: dreamvm_term::OwnedTerm,
    },
    Prepared {
        expected_generation: Option<u64>,
        tracer: dreamvm_trace::registry::SelectedTraceDestination,
        recipe: dreamvm_process::ResidentCallTraceRecipe,
        flags: u32,
    },
    RoutedPort(PendingRoutedPortTrace),
    PortEncoding {
        expected_generation: Option<u64>,
        event: PendingSelectedPortTrace,
    },
    CustomRecipe {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
        flags: u32,
    },
    ModuleEvent(Box<crate::selected_tracer_event::SelectedTracerEvent>),
    CallbackInFlight,
    Completed,
}

/// Ordered selected `exception_from` work retained ahead of continuation.
///
/// The interpreter has already consumed the unwind request and detached one
/// immutable exception value. This holder advances one pre-armed call-entry
/// mark at a time. A route refusal retains the exact current recipe; an
/// earlier published event is never reconstructed or replayed.
pub(crate) struct PendingResidentExceptionFromSequence {
    tracee: Pid,
    class: dreamvm_error::Class,
    value: dreamvm_term::OwnedTerm,
    marks: std::vec::IntoIter<dreamvm_interp::ResidentExceptionFromMark>,
    current: Option<PendingResidentExceptionFromEvent>,
    continuation: PendingResidentExceptionContinuation,
    first_incident: Option<crate::host_attachment::HostPanic>,
}

/// Continuation held behind one selected exception trace sequence.
pub(crate) enum PendingResidentExceptionContinuation {
    Caught,
    Uncaught {
        flags: dreamvm_error::ExceptionFlags,
        stacktrace: dreamvm_term::OwnedTerm,
        exit_reason: dreamvm_term::OwnedTerm,
    },
}

/// Completed sequence returned to the run loop exactly once.
pub(crate) struct CompletedResidentExceptionFromSequence {
    pub(crate) tracee: Pid,
    pub(crate) class: dreamvm_error::Class,
    pub(crate) value: dreamvm_term::OwnedTerm,
    pub(crate) continuation: PendingResidentExceptionContinuation,
    pub(crate) first_incident: Option<crate::host_attachment::HostPanic>,
}

impl PendingResidentExceptionFromSequence {
    pub(crate) fn caught(
        tracee: Pid,
        terminal: dreamvm_interp::ResidentCaughtExceptionFromTerminal,
    ) -> Self {
        let (class, value, marks) = terminal.into_parts();
        debug_assert!(!marks.is_empty());
        Self {
            tracee,
            class,
            value,
            marks: marks.into_vec().into_iter(),
            current: None,
            continuation: PendingResidentExceptionContinuation::Caught,
            first_incident: None,
        }
    }

    pub(crate) fn uncaught(
        tracee: Pid,
        terminal: dreamvm_interp::ResidentExceptionUncaughtTerminal,
    ) -> Self {
        let (class, flags, value, stacktrace, exit_reason, marks) = terminal.into_parts();
        debug_assert!(!marks.is_empty());
        Self {
            tracee,
            class,
            value,
            marks: marks.into_vec().into_iter(),
            current: None,
            continuation: PendingResidentExceptionContinuation::Uncaught {
                flags,
                stacktrace,
                exit_reason,
            },
            first_incident: None,
        }
    }

    pub(crate) fn take_event(&mut self) -> Option<PendingResidentExceptionFromEvent> {
        self.current.take().or_else(|| {
            self.marks
                .next()
                .map(|mark| PendingResidentExceptionFromEvent::Unprepared {
                    mark: mark.into_provider_mark(),
                    value: self.value.clone(),
                })
        })
    }

    pub(crate) fn take_custom_trace_event(
        &mut self,
        scheduler_id: u32,
    ) -> Option<Box<crate::selected_tracer_event::SelectedTracerEvent>> {
        let event = match self.current.take()? {
            PendingResidentExceptionFromEvent::CustomRecipe {
                module,
                state,
                parts,
                flags,
            } => Box::new(
                crate::selected_tracer_event::SelectedTracerEvent::new(
                    module,
                    state,
                    parts,
                    flags,
                    scheduler_id,
                )
                .with_session_id(dreamvm_trace::registry::SESSION_DEFAULT),
            ),
            PendingResidentExceptionFromEvent::ModuleEvent(event) => event,
            state => {
                self.current = Some(state);
                return None;
            }
        };
        self.current = Some(PendingResidentExceptionFromEvent::CallbackInFlight);
        Some(event)
    }

    pub(crate) fn restore_custom_trace_event(
        &mut self,
        event: Box<crate::selected_tracer_event::SelectedTracerEvent>,
    ) {
        assert!(matches!(
            self.current,
            Some(PendingResidentExceptionFromEvent::CallbackInFlight)
        ));
        self.current = Some(PendingResidentExceptionFromEvent::ModuleEvent(event));
    }

    pub(crate) fn complete_custom_trace_event(&mut self) {
        assert!(matches!(
            self.current,
            Some(PendingResidentExceptionFromEvent::CallbackInFlight)
        ));
        self.current = Some(PendingResidentExceptionFromEvent::Completed);
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.first_incident.take();
        let retirement =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match self.current.take() {
                Some(PendingResidentExceptionFromEvent::ModuleEvent(event)) => event.retire(),
                other => {
                    drop(other);
                    Ok(())
                }
            }))
            .unwrap_or_else(Err);
        if let Err(incident) = retirement {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn tracee(&self) -> &Pid {
        &self.tracee
    }

    pub(crate) fn class(&self) -> dreamvm_error::Class {
        self.class
    }

    pub(crate) fn restore_event(&mut self, event: PendingResidentExceptionFromEvent) {
        assert!(self.current.replace(event).is_none());
    }

    pub(crate) fn retain_incident(&mut self, incident: crate::host_attachment::HostPanic) {
        if self.first_incident.is_none() {
            self.first_incident = Some(incident);
        } else {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    pub(crate) fn finish(self) -> CompletedResidentExceptionFromSequence {
        assert!(self.current.is_none());
        assert!(self.marks.len() == 0);
        CompletedResidentExceptionFromSequence {
            tracee: self.tracee,
            class: self.class,
            value: self.value,
            continuation: self.continuation,
            first_incident: self.first_incident,
        }
    }
}

/// One selected send retained until every destination batch is prepared.
///
/// No publication occurs while any event or payload remains in a recipe
/// state. Once every destination accepts its allocation-complete batch, the
/// scheduler commits ordinary trace, sequential trace, and payload in one
/// uninterrupted terminal pass.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentSend {
    ClassicDatagram(crate::classic_datagram::PendingResidentClassicDatagramSend),
    BeamUnprepared {
        request: SelectedSendRequest,
    },
    BeamPreparing {
        request: SelectedSendRequest,
        destination: PendingResidentSendDestination,
        trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
        additional_trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
    },
    RuntimeDebuggerUnprepared {
        request: RuntimeDebuggerSendRequest,
    },
    RuntimeDebuggerPreparing {
        request: RuntimeDebuggerSendRequest,
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
    },
    NativeUnprepared {
        target: PendingResidentSendTarget,
        source: PendingNativeResidentSendSource,
        completion: PendingResidentSendCompletion,
    },
    NativePreparing {
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
        source: PendingNativeResidentSendSource,
        completion: PendingResidentSendCompletion,
    },
    SourcesPrepared {
        preflight: PendingResidentSendPreflight,
        sources: dreamvm_process::ResidentSendSources,
        retirement_incident: bool,
    },
    RetiringNoProcess {
        completion: PendingNativeFiberSendContinuation,
        admission: Option<crate::process_kernel::PreparedSelectedSendAdmission>,
        ordinary: PreparedResidentSendTraces,
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentSendPayload,
    },
    Retired(PendingResidentSendOutcome),
    Prepared {
        admission: Option<crate::process_kernel::PreparedSelectedSendAdmission>,
        completion: PendingResidentSendCompletion,
        ordinary: PreparedResidentSendTraces,
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentSendPayload,
    },
}

pub(crate) struct SelectedSendTraceEventDisposition {
    pub(crate) index: usize,
    pub(crate) callback: bool,
    pub(crate) complete: bool,
    pub(crate) work: usize,
}

impl PendingResidentSend {
    /// Take an exact custom slot for argument preparation before any trace effect.
    pub(crate) fn take_custom_trace_event_at(
        &mut self,
        index: usize,
        scheduler_id: u32,
    ) -> Option<crate::selected_tracer_event::SelectedTracerEvent> {
        let Self::Prepared { ordinary, .. } = self else {
            return None;
        };
        let entry = ordinary.get_mut(index)?;
        if !matches!(
            entry,
            PendingResidentOrdinarySendTrace::CustomRecipe { .. }
                | PendingResidentOrdinarySendTrace::ModuleEvent(_)
                | PendingResidentOrdinarySendTrace::PreparedModuleEvent(_)
                | PendingResidentOrdinarySendTrace::CallbackReady(_)
        ) {
            return None;
        }
        let event =
            match std::mem::replace(entry, PendingResidentOrdinarySendTrace::CallbackInFlight) {
                PendingResidentOrdinarySendTrace::CustomRecipe {
                    module,
                    state,
                    parts,
                    flags,
                } => crate::selected_tracer_event::SelectedTracerEvent::new(
                    module,
                    state,
                    parts,
                    flags,
                    scheduler_id,
                )
                .with_session_id(dreamvm_trace::registry::SESSION_DEFAULT),
                PendingResidentOrdinarySendTrace::ModuleEvent(event)
                | PendingResidentOrdinarySendTrace::PreparedModuleEvent(event)
                | PendingResidentOrdinarySendTrace::CallbackReady(event) => event,
                _ => unreachable!("the exact custom slot is qualified before extraction"),
            };
        Some(event)
    }

    /// Restore that exact event before any original payload continuation runs.
    pub(crate) fn restore_custom_trace_event(
        &mut self,
        index: usize,
        event: PendingResidentOrdinarySendTrace,
    ) {
        let Self::Prepared { ordinary, .. } = self else {
            panic!("custom callback retains its prepared send");
        };
        assert!(
            matches!(
                ordinary.get(index),
                Some(PendingResidentOrdinarySendTrace::CallbackInFlight)
            ),
            "the exact ordered trace slot owns one callback loan"
        );
        ordinary[index] = event;
    }
}

impl PendingResidentSend {
    /// Retain one source-free Rustler NIF message and its synchronous result
    /// until the caller-owner send terminal commits or rejects it.
    pub(crate) fn rustler_nif(
        target: Pid,
        recipe: dreamvm_nif::EncodeRecipe,
        reply: std::sync::mpsc::Sender<bool>,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::Pid(target),
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::RustlerNif {
                reply: PendingRustlerNifReply(Some(reply)),
                admitted: false,
            },
        }
    }

    /// Retain one init callback effect until its owner commits it.
    pub(crate) fn nif_init(
        target: Pid,
        source: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
        request: ResidentNifInitRequest,
        code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, ResidentNifInitRequest> {
        let recipe =
            match dreamvm_nif::EncodeSource::from_owned(source).seal_in(identity_domain) {
                Ok(recipe) => recipe,
                Err(_) => return Err(request),
            };
        Ok(Self::NativeUnprepared {
            target: PendingResidentSendTarget::Pid(target),
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NifInit {
                request: Some(request),
                code_server,
            },
        })
    }

    /// Reject one Rustler send before it enters the running-owner terminal.
    pub(crate) fn reject_rustler_nif(mut self) {
        match &mut self {
            Self::NativeUnprepared { completion, .. }
            | Self::NativePreparing { completion, .. }
            | Self::Prepared { completion, .. } => completion.reject_rustler_nif(),
            Self::SourcesPrepared { preflight, .. } => {
                preflight.completion.reject_rustler_nif();
            }
            Self::ClassicDatagram(_)
            | Self::RetiringNoProcess { .. }
            | Self::Retired(_)
            | Self::BeamUnprepared { .. }
            | Self::BeamPreparing { .. }
            | Self::RuntimeDebuggerUnprepared { .. }
            | Self::RuntimeDebuggerPreparing { .. } => {}
        }
    }

    pub(crate) fn native(
        target: dreamvm_messaging::runtime::ReplyTarget,
        recipe: dreamvm_nif::EncodeRecipe,
    ) -> Self {
        Self::NativeUnprepared {
            target: target.into(),
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(
                PendingNativeFiberSendContinuation::EffectDone,
            ),
        }
    }

    pub(crate) fn inet_control_owned(
        target: Pid,
        message: dreamvm_term::OwnedTerm,
        completion: PendingResidentInetControl,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::Pid(target),
            source: PendingNativeResidentSendSource::Owned(message),
            completion: PendingResidentSendCompletion::InetControl(Box::new([completion])),
        }
    }

    pub(crate) fn native_with_completion(
        target: Pid,
        recipe: dreamvm_nif::EncodeRecipe,
        completion: PendingNativeFiberSendContinuation,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::Pid(target),
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(completion),
        }
    }

    pub(crate) fn mailbox_await(
        target: Pid,
        reply_ref: dreamvm_term::Ref,
        recipe: dreamvm_nif::EncodeRecipe,
        completion: PendingResidentMailboxAwaitStart,
        remote: bool,
        disconnected: bool,
    ) -> Self {
        Self::NativeUnprepared {
            target: if disconnected {
                PendingResidentSendTarget::DisconnectedRemotePidGenCall { target }
            } else if remote {
                PendingResidentSendTarget::RemotePidGenCall { target, reply_ref }
            } else {
                PendingResidentSendTarget::Pid(target)
            },
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::MailboxAwait(
                PendingResidentMailboxAwaitStartBox::new(completion),
            ),
        }
    }

    pub(crate) fn native_registered(
        name: erly_symbols::Atom,
        target: Pid,
        recipe: dreamvm_nif::EncodeRecipe,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::Registered { name, target },
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(
                PendingNativeFiberSendContinuation::EffectDone,
            ),
        }
    }

    pub(crate) fn native_remote_registered(
        name: erly_symbols::Atom,
        node: erly_symbols::NodeName,
        recipe: dreamvm_nif::EncodeRecipe,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::RemoteRegistered {
                name: dreamvm_term::AtomIndex::pack(name, 0, 0),
                node: dreamvm_term::AtomIndex::pack(node.into(), 0, 0),
                reply_ref: None,
            },
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(
                PendingNativeFiberSendContinuation::EffectDone,
            ),
        }
    }

    pub(crate) fn native_remote_pid_with_completion(
        target: Pid,
        recipe: dreamvm_nif::EncodeRecipe,
        completion: PendingNativeFiberSendContinuation,
    ) -> Self {
        let reply_ref = match &completion {
            PendingNativeFiberSendContinuation::MultiCall { current, .. } => {
                current.reply_ref.clone()
            }
            PendingNativeFiberSendContinuation::GenCall {
                park: dreamvm_process::FiberPark::GenCall { reply_ref, .. },
                ..
            } => reply_ref.clone(),
            _ => unreachable!("a remote gen-call send retains its exact reply reference"),
        };
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::RemotePidGenCall { target, reply_ref },
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(completion),
        }
    }
    pub(crate) fn native_remote_registered_with_completion(
        name: dreamvm_term::AtomIndex,
        node: dreamvm_term::AtomIndex,
        reply_ref: dreamvm_term::Ref,
        recipe: dreamvm_nif::EncodeRecipe,
        completion: PendingNativeFiberSendContinuation,
    ) -> Self {
        Self::NativeUnprepared {
            target: PendingResidentSendTarget::RemoteRegistered {
                name,
                node,
                reply_ref: Some(reply_ref),
            },
            source: PendingNativeResidentSendSource::Encode(recipe),
            completion: PendingResidentSendCompletion::NativeFiber(completion),
        }
    }

    /// Continue one Rust-host send after its exact inventory built all source
    /// roles under the frozen destination preflight.
    pub(crate) fn rust_host_prepared(
        preflight: PendingResidentSendPreflight,
        sources: dreamvm_process::ResidentSendSources,
        retirement_incident: bool,
    ) -> Self {
        Self::SourcesPrepared {
            preflight,
            sources,
            retirement_incident,
        }
    }

    /// Retire custom callback cohorts explicitly after the owner lease ends.
    pub(crate) fn retire_with_incident(self) -> Option<crate::host_attachment::HostPanic> {
        let mut first = None;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        };
        match self {
            Self::ClassicDatagram(pending) => return pending.retire_after_lease().err(),
            Self::RetiringNoProcess {
                completion,
                admission,
                ordinary,
                seq_trace,
                payload,
            } => {
                return Self::Prepared {
                    completion: PendingResidentSendCompletion::NativeFiber(completion),
                    admission,
                    ordinary,
                    seq_trace,
                    payload,
                }
                .retire_with_incident();
            }
            Self::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            } => {
                for event in ordinary {
                    let result = event.retire();
                    retain(result);
                }
                retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        drop((admission, completion, seq_trace, payload));
                    },
                )));
            }
            other => retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(other),
            ))),
        }
        first
    }
}

/// Source-free selected send preflight retained across an owner-local build.
pub(crate) struct PendingResidentSendPreflight {
    pub(crate) completion: PendingResidentSendCompletion,
    pub(crate) destination: PendingResidentSendDestination,
    pub(crate) trace_target: dreamvm_process::ResidentSendTraceTarget,
    pub(crate) seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
    pub(crate) operation: dreamvm_process::ResidentSendTraceOperation,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    pub(crate) ordinary: Vec<PendingResidentOrdinarySendTrace>,
}

impl PendingResidentSendPreflight {
    /// Exact number of immutable ordinary-trace payload roles the source
    /// inventory must prepare beside the delivery payload.
    pub(crate) fn ordinary_trace_count(&self) -> usize {
        self.routes.len()
    }
}

/// Identity-only selected destination retained before source construction.
pub(crate) enum PendingResidentSendTarget {
    Pid(Pid),
    RemotePidGenCall {
        target: Pid,
        reply_ref: dreamvm_term::Ref,
    },
    DisconnectedRemotePidGenCall {
        target: Pid,
    },
    Alias(dreamvm_term::Ref),
    Registered {
        name: erly_symbols::Atom,
        target: Pid,
    },
    LocalRegistered {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
        target: Option<Pid>,
    },
    RemoteRegistered {
        name: dreamvm_term::AtomIndex,
        node: dreamvm_term::AtomIndex,
        reply_ref: Option<dreamvm_term::Ref>,
    },
    MissingRegistered {
        name: erly_symbols::Atom,
    },
    InvalidTraceable {},
    Port {
        port: dreamvm_term::Port,
        authored: dreamvm_process::ResidentSendTraceTarget,
        operation: dreamvm_port::ResidentPortBang,
    },
}

impl From<dreamvm_interp::SelectedSendTarget> for PendingResidentSendTarget {
    fn from(target: dreamvm_interp::SelectedSendTarget) -> Self {
        match target {
            dreamvm_interp::SelectedSendTarget::Pid(pid) => Self::Pid(pid),
            dreamvm_interp::SelectedSendTarget::Alias(alias) => Self::Alias(alias),
            dreamvm_interp::SelectedSendTarget::Registered { name, target } => {
                Self::Registered { name, target }
            }
            dreamvm_interp::SelectedSendTarget::LocalRegistered { name, node, target } => {
                Self::LocalRegistered { name, node, target }
            }
            dreamvm_interp::SelectedSendTarget::RemoteRegistered { name, node } => {
                Self::RemoteRegistered {
                    name: dreamvm_term::AtomIndex::pack(name, 0, 0),
                    node: dreamvm_term::AtomIndex::pack(node, 0, 0),
                    reply_ref: None,
                }
            }
            dreamvm_interp::SelectedSendTarget::MissingRegistered { name } => {
                Self::MissingRegistered { name }
            }
            dreamvm_interp::SelectedSendTarget::InvalidTraceable { .. } => {
                Self::InvalidTraceable {}
            }
            dreamvm_interp::SelectedSendTarget::Port {
                port,
                authored,
                operation,
            } => Self::Port {
                port,
                authored,
                operation,
            },
        }
    }
}

impl From<dreamvm_messaging::runtime::ReplyTarget> for PendingResidentSendTarget {
    fn from(target: dreamvm_messaging::runtime::ReplyTarget) -> Self {
        match target {
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid) => Self::Pid(pid),
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias) => Self::Alias(alias),
        }
    }
}

impl PendingResidentSendTarget {
    pub(crate) fn ordinary_trace_target(&self) -> dreamvm_process::ResidentSendTraceTarget {
        match self {
            Self::Pid(pid) => dreamvm_process::ResidentSendTraceTarget::Pid(pid.clone()),
            Self::RemotePidGenCall { target, .. } => {
                dreamvm_process::ResidentSendTraceTarget::Pid(target.clone())
            }
            Self::DisconnectedRemotePidGenCall { target } => {
                dreamvm_process::ResidentSendTraceTarget::Pid(target.clone())
            }
            Self::Alias(alias) => dreamvm_process::ResidentSendTraceTarget::Alias(alias.clone()),
            Self::Registered { name, .. } => {
                dreamvm_process::ResidentSendTraceTarget::Registered(name.clone())
            }
            Self::LocalRegistered { name, node, .. } => {
                dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode {
                    name: name.clone(),
                    node: node.clone(),
                }
            }
            Self::RemoteRegistered { name, node, .. } => {
                dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode {
                    name: name.atom().clone(),
                    node: node.atom().clone(),
                }
            }
            Self::MissingRegistered { name } => {
                dreamvm_process::ResidentSendTraceTarget::Registered(name.clone())
            }
            Self::InvalidTraceable { .. } => {
                unreachable!("an invalid authored target is detached from its X0 root")
            }
            Self::Port { authored, .. } => authored.clone(),
        }
    }

    pub(crate) fn seq_trace_receiver(
        &self,
    ) -> Option<dreamvm_process::ResidentSeqTraceSendReceiver> {
        match self {
            Self::Pid(pid) | Self::RemotePidGenCall { target: pid, .. } => Some(
                dreamvm_process::ResidentSeqTraceSendReceiver::Pid(pid.clone()),
            ),
            Self::DisconnectedRemotePidGenCall { .. } => None,
            Self::Alias(alias) => Some(dreamvm_process::ResidentSeqTraceSendReceiver::Alias(
                alias.clone(),
            )),
            Self::Registered { target, .. } => Some(
                dreamvm_process::ResidentSeqTraceSendReceiver::Pid(target.clone()),
            ),
            Self::LocalRegistered { target, .. } => target
                .as_ref()
                .map(|target| dreamvm_process::ResidentSeqTraceSendReceiver::Pid(target.clone())),
            Self::RemoteRegistered { name, node, .. } => Some(
                dreamvm_process::ResidentSeqTraceSendReceiver::RegisteredAtNode {
                    name: name.atom().clone(),
                    node: node.atom().clone(),
                },
            ),
            Self::MissingRegistered { .. } => None,
            Self::InvalidTraceable { .. } => None,
            Self::Port { port, .. } => Some(dreamvm_process::ResidentSeqTraceSendReceiver::Port(
                port.clone(),
            )),
        }
    }
}

/// Allocation-complete selected destination frozen before source ownership
/// changes.
pub(crate) enum PendingResidentSendDestination {
    LocalPid {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        priority: bool,
        roots: Vec<dreamvm_term::OwnedTerm>,
    },
    LocalAlias {
        alias: dreamvm_term::Ref,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        priority: bool,
        roots: Vec<dreamvm_term::OwnedTerm>,
    },
    ChannelAlias {
        reservation: dreamvm_process::SelectedChannelAliasReservation,
    },
    DeferredCallerAlias {
        alias: dreamvm_term::Ref,
        generation: dreamvm_process::DirectoryGeneration,
    },
    Remote {
        admission: dreamvm_process::PreparedOwnedDistSendAdmission,
    },
    Port {
        port: dreamvm_term::Port,
        home: Option<usize>,
        operation: dreamvm_port::ResidentPortBang,
        policy: dreamvm_interp::SelectedSendPolicy,
    },
    Dead,
}

impl PendingResidentSendDestination {
    pub(crate) fn bind_payload(
        self,
        sender: Pid,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    ) -> PendingResidentSendPayload {
        match self {
            Self::LocalPid {
                route,
                priority,
                roots,
            } => PendingResidentSendPayload::LocalMessage {
                route,
                message: payload.into_local_message_with_storage(
                    priority,
                    dreamvm_resources::SelectedMessageFrom::Process(sender),
                    roots,
                ),
            },
            Self::LocalAlias {
                alias,
                route,
                priority,
                roots,
            } => PendingResidentSendPayload::AliasSignal {
                route,
                recipe: payload.into_alias_signal_with_storage(
                    alias,
                    dreamvm_resources::SelectedMessageFrom::Process(sender),
                    priority,
                    roots,
                ),
            },
            Self::ChannelAlias { reservation } => PendingResidentSendPayload::ChannelAlias {
                reservation,
                payload,
            },
            Self::DeferredCallerAlias { alias, generation } => {
                PendingResidentSendPayload::DeferredCallerAlias {
                    alias,
                    generation,
                    payload,
                }
            }
            Self::Remote { admission } => PendingResidentSendPayload::Remote { admission, payload },
            Self::Port { .. } => {
                unreachable!("a port send binds its projected data and return roles together")
            }
            Self::Dead => {
                drop(payload);
                PendingResidentSendPayload::Dropped
            }
        }
    }

    pub(crate) fn bind_port_payload(
        self,
        command_data: Option<dreamvm_term::OwnedTerm>,
        return_message: Option<dreamvm_term::OwnedTerm>,
    ) -> PendingResidentSendPayload {
        match self {
            Self::Port {
                port,
                home,
                operation,
                policy,
            } => PendingResidentSendPayload::Port {
                port,
                home,
                operation,
                policy,
                command_data,
                return_message,
            },
            destination => {
                drop((destination, command_data, return_message));
                unreachable!("only a port destination binds projected port roles")
            }
        }
    }

    #[must_use]
    pub(crate) fn is_port(&self) -> bool {
        matches!(self, Self::Port { .. })
    }
}

pub(crate) use crate::selected_timer_arm::PendingNativeResidentSendSource;

// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentSendCompletion {
    Beam(SelectedSendRequest),
    RuntimeDebugger(RuntimeDebuggerSendRequest),
    NativeFiber(PendingNativeFiberSendContinuation),
    RustHost,
    RustlerNif {
        reply: PendingRustlerNifReply,
        admitted: bool,
    },
    NifInit {
        request: Option<ResidentNifInitRequest>,
        code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    },
    InetControl(Box<[PendingResidentInetControl; 1]>),
    MailboxAwait(PendingResidentMailboxAwaitStartBox),
}

impl PendingResidentSendCompletion {
    pub(crate) fn take_nif_init(
        &mut self,
    ) -> Option<(
        ResidentNifInitRequest,
        std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    )> {
        let Self::NifInit {
            request,
            code_server,
        } = self
        else {
            return None;
        };
        request
            .take()
            .map(|request| (request, std::sync::Arc::clone(code_server)))
    }

    pub(crate) fn set_rustler_nif_admitted(&mut self, admitted: bool) {
        if let Self::RustlerNif {
            admitted: current, ..
        } = self
        {
            *current = admitted;
        }
    }

    pub(crate) fn reject_rustler_nif(&mut self) {
        if let Self::RustlerNif { reply, .. } = self {
            reply.complete(false);
        }
    }

    pub(crate) fn complete_rustler_nif(&mut self) -> bool {
        let Self::RustlerNif { reply, admitted } = self else {
            return false;
        };
        reply.complete(*admitted);
        true
    }
}

pub(crate) struct PendingRustlerNifReply(Option<std::sync::mpsc::Sender<bool>>);

impl PendingRustlerNifReply {
    fn complete(&mut self, delivered: bool) {
        if let Some(reply) = self.0.take() {
            let _ = reply.send(delivered);
        }
    }
}

impl Drop for PendingRustlerNifReply {
    fn drop(&mut self) {
        self.complete(false);
    }
}

/// Move-only continuation selected before one native-fiber send starts.
///
/// The completion travels with the exact send source through destination,
/// source-build, trace, and payload retries. Only the committed payload
/// terminal may consume it.
pub(crate) enum PendingNativeFiberSendContinuation {
    EffectDone,
    GenCall {
        wait: PendingResidentFiberReceive,
        park: dreamvm_process::FiberPark,
    },
    MultiCall {
        scatter: PendingResidentFiberMultiCallScatter,
        current: PendingResidentFiberMultiCallMonitor,
    },
}

/// Body-order continuation selected after one send terminal commits.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentSendOutcome {
    BeamContinue,
    MailboxAwaitStarted,
    /// The send committed, but current-target ingress remains owner work.
    BeamYield,
    RuntimeDebuggerContinue,
    NativeFiber(PendingNativeFiberSendSuccess),
    RustHostComplete,
    RustlerNifComplete,
    NifInitContinue(ResidentNifInitRequest),
    InetControl(Box<[PendingResidentInetControl; 1]>),
}

/// One selected classic-inet transfer retained by its old-owner task.
///
/// The final trap future is the same owner installed when provider quiescence
/// started. It moves into this holder while the scheduler forwards the exact
/// mailbox prefix, then returns to the process trap slot after the target
/// grant is published.
pub(crate) struct PendingResidentInetControl {
    pub(crate) new_owner: Pid,
    pub(crate) source: Box<dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource>,
    pub(crate) final_trap: dreamvm_process::TrapFuture,
    pub(crate) ack: dreamvm_resources::inet_control::SelectedInetControlAck,
    pub(crate) saw_tcp_closed: bool,
    pub(crate) forward: Option<PendingResidentInetControlForward>,
}

impl PendingResidentInetControl {
    pub(crate) fn new(
        new_owner: Pid,
        source: Box<dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource>,
        final_trap: dreamvm_process::TrapFuture,
        ack: dreamvm_resources::inet_control::SelectedInetControlAck,
    ) -> Self {
        Self {
            new_owner,
            source,
            final_trap,
            ack,
            saw_tcp_closed: false,
            forward: None,
        }
    }
}

/// One inet mailbox source retained between receive-trace publication retries.
pub(crate) struct PendingResidentInetControlForward {
    pub(crate) removal: dreamvm_process::PreparedResidentInetControlForward,
    pub(crate) message: dreamvm_term::OwnedTerm,
    pub(crate) trace: Option<PendingResidentReceiveTrace>,
}

/// Postcommit native-fiber outcome installed exactly once by the scheduler.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingNativeFiberSendSuccess {
    DistPending {
        receipt: dreamvm_term::Ref,
    },
    EffectDone,
    Deliver(dreamvm_process::FiberDeliver),
    ContinueMultiCall(PendingResidentFiberMultiCall),
    Wait {
        wait: PendingResidentFiberReceive,
        park: dreamvm_process::FiberPark,
    },
}

// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentOrdinarySendTrace {
    Filter {
        route: dreamvm_trace::registry::SelectedMessageTraceRoute,
        recipe: dreamvm_process::ResidentSendTraceRecipe,
        evaluation: Option<crate::selected_message_trace::PendingMessageTraceEvaluation>,
    },
    Recipe {
        tracer: dreamvm_trace::registry::SelectedTraceDestination,
        recipe: dreamvm_process::ResidentSendTraceRecipe,
        flags: u32,
    },
    CustomRecipe {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
        flags: u32,
    },
    ModuleEvent(crate::selected_tracer_event::SelectedTracerEvent),
    PreparedModuleEvent(crate::selected_tracer_event::SelectedTracerEvent),
    CallbackReady(crate::selected_tracer_event::SelectedTracerEvent),
    CallbackInFlight,
    Ready(dreamvm_process::PreparedResidentSignalDelivery),
    RoutedPort(PendingRoutedPortTrace),
    Port(PendingSelectedPortTrace),
    PortBatch {
        batch: dreamvm_port::PreparedSelectedTracePortBatch,
        event: PendingSelectedPortTrace,
    },
    PortBatched(PendingSelectedPortTrace),
    Dropped,
}

/// Ordinary traces retained by the prepared-send phase. The cursor belongs to
/// this move-only owner so retries and owner transfers preserve progress with
/// the trace sources themselves.
#[derive(Default)]
pub(crate) struct PreparedResidentSendTraces {
    events: Vec<PendingResidentOrdinarySendTrace>,
    next_to_advance: usize,
}

impl PreparedResidentSendTraces {
    pub(crate) fn next_to_advance(&self) -> usize {
        self.next_to_advance
    }

    pub(crate) fn advance_after_ready(&mut self, index: usize) {
        debug_assert_eq!(
            index, self.next_to_advance,
            "prepared send trace progress advances in route order"
        );
        self.next_to_advance = index + 1;
    }
}

impl From<Vec<PendingResidentOrdinarySendTrace>> for PreparedResidentSendTraces {
    fn from(events: Vec<PendingResidentOrdinarySendTrace>) -> Self {
        Self {
            events,
            next_to_advance: 0,
        }
    }
}

impl std::ops::Deref for PreparedResidentSendTraces {
    type Target = Vec<PendingResidentOrdinarySendTrace>;

    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl std::ops::DerefMut for PreparedResidentSendTraces {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.events
    }
}

impl IntoIterator for PreparedResidentSendTraces {
    type Item = PendingResidentOrdinarySendTrace;
    type IntoIter = std::vec::IntoIter<PendingResidentOrdinarySendTrace>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.into_iter()
    }
}

/// Wrap a newly prepared trace list at the boundary where it first becomes a
/// prepared send owner.
pub(crate) fn prepared_resident_send_traces_from_fresh(
    events: Vec<PendingResidentOrdinarySendTrace>,
) -> PreparedResidentSendTraces {
    events.into()
}

impl PendingResidentOrdinarySendTrace {
    pub(crate) fn from_recipe(
        route: dreamvm_trace::registry::SelectedMessageTraceRoute,
        recipe: dreamvm_process::ResidentSendTraceRecipe,
    ) -> Self {
        if route.program.is_some() {
            Self::Filter {
                route,
                recipe,
                evaluation: None,
            }
        } else {
            Self::Recipe {
                tracer: route.destination,
                recipe,
                flags: route.flags,
            }
        }
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::ModuleEvent(event)
            | Self::PreparedModuleEvent(event)
            | Self::CallbackReady(event) => event.retire(),
            Self::Port(event) | Self::PortBatched(event) => event.retire_with_disposition(false),
            Self::PortBatch { batch, event } => {
                let mut first = batch.retire().err();
                if let Err(incident) = event.retire_with_disposition(false) {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                first.map_or(Ok(()), Err)
            }
            other => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(other))),
        }
    }
}

/// One name operation retains admitted trace arguments before mutation, then
/// settles its exact trace sequence before advancing the caller return.
pub(crate) struct PendingResidentNameRegistry {
    /// An uncommitted operation waits for complete custom argument admission.
    pub(crate) operation: Option<dreamvm_process::name_registry::SelectedNameRegistryOperation>,
    pub(crate) port_home: Option<PendingResidentPortNameHome>,
    pub(crate) expected_target: Option<dreamvm_process::RegName>,
    pub(crate) documents_ready: bool,
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) failure: Option<dreamvm_process::name_registry::SelectedNameRegistryRejection>,
    /// Snapshot sources held only for guard-free retirement, never re-adjudication.
    pub(crate) retired_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) result: dreamvm_term::AtomIndex,
    pub(crate) events: Vec<Option<PendingResidentNameRegistryTrace>>,
    pub(crate) next: usize,
    pub(crate) port_batch: Option<dreamvm_port::PreparedSelectedTracePortBatch>,
}

pub(crate) struct PendingResidentPortNameHome {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) home: usize,
    pub(crate) phase: PortNamePhase,
}
pub(crate) enum PortNamePhase {
    Admission(dreamvm_node_substrate::selected_port_home::SelectedPortNameRequest),
    Running,
    Completed(dreamvm_node_substrate::selected_port_home::SelectedPortNameCompletion),
}
impl PendingResidentPortNameHome {
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        match self.phase {
            PortNamePhase::Admission(request) => request.retire(),
            PortNamePhase::Completed(result) => result.retire(),
            PortNamePhase::Running => Ok(()),
        }
    }
}

impl PendingResidentNameRegistry {
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self
            .port_home
            .take()
            .and_then(|source| source.retire().err());
        for slot in &mut self.events {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match slot.take() {
                    Some(
                        PendingResidentNameRegistryTrace::ModuleEvent(event)
                        | PendingResidentNameRegistryTrace::PreparedModuleEvent(event),
                    ) => event.retire(),
                    other => {
                        drop(other);
                        Ok(())
                    }
                }))
                .unwrap_or_else(Err);
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn take_custom_trace_event_at(
        &mut self,
        index: usize,
        scheduler_id: u32,
    ) -> Option<crate::selected_tracer_event::SelectedTracerEvent> {
        let slot = self.events.get_mut(index)?;
        if !matches!(
            slot,
            Some(
                PendingResidentNameRegistryTrace::CustomRecipe { .. }
                    | PendingResidentNameRegistryTrace::ModuleEvent(_)
                    | PendingResidentNameRegistryTrace::PreparedModuleEvent(_)
            )
        ) {
            return None;
        }
        let event = match slot.take().expect("one frozen name event") {
            PendingResidentNameRegistryTrace::CustomRecipe {
                module,
                state,
                parts,
                flags,
            } => crate::selected_tracer_event::SelectedTracerEvent::new(
                module,
                state,
                parts,
                flags,
                scheduler_id,
            )
            .with_session_id(dreamvm_trace::registry::SESSION_DEFAULT),
            PendingResidentNameRegistryTrace::ModuleEvent(event)
            | PendingResidentNameRegistryTrace::PreparedModuleEvent(event) => event,
            _ => unreachable!("custom name event is qualified before extraction"),
        };
        *slot = Some(PendingResidentNameRegistryTrace::CallbackInFlight);
        Some(event)
    }
}

// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentNameRegistryTrace {
    CustomRecipe {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
        flags: u32,
    },
    ModuleEvent(crate::selected_tracer_event::SelectedTracerEvent),
    PreparedModuleEvent(crate::selected_tracer_event::SelectedTracerEvent),
    Completed,
    CallbackInFlight,
    Process(dreamvm_process::PreparedResidentSignalDelivery),
    Port(PendingSelectedPortTrace),
    RoutedPort(PendingRoutedPortTrace),
}

/// One same-IP selected call trace with an optional bounded IP port encoder.
pub(crate) struct PendingResidentCallTrace {
    pub(crate) request: SelectedCallTraceEmissionRequest,
    pub(crate) port: Option<PendingSelectedPortTrace>,
    pub(crate) routed_port: Option<PendingRoutedPortTrace>,
    pub(crate) provider_generation: Option<u64>,
    pub(crate) custom: Option<PendingResidentCustomCallTrace>,
}

impl PendingResidentCallTrace {
    pub(crate) fn new(request: SelectedCallTraceEmissionRequest) -> Self {
        Self {
            request,
            port: None,
            routed_port: None,
            provider_generation: None,
            custom: None,
        }
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match self.custom.take() {
                Some(PendingResidentCustomCallTrace::Event(event)) => event.retire(),
                Some(PendingResidentCustomCallTrace::MetaEmission(emission)) => emission.retire(),
                other => {
                    drop(other);
                    Ok(())
                }
            }))
            .unwrap_or_else(Err)
            .err();
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn take_custom_trace_event(
        &mut self,
        scheduler_id: u32,
    ) -> Option<SelectedCallTraceCallback> {
        let event = match self.custom.take()? {
            PendingResidentCustomCallTrace::Recipe {
                module,
                state,
                parts,
                flags,
            } => {
                let event = crate::selected_tracer_event::SelectedTracerEvent::new(
                    module,
                    state,
                    parts,
                    flags,
                    scheduler_id,
                )
                .with_session_id(self.request.session_id());
                let event = if let Some(row) = self.request.meta_probe_row() {
                    event.into_meta_probe(row)
                } else {
                    event
                };
                Box::new(event)
            }
            PendingResidentCustomCallTrace::Event(event) => event,
            PendingResidentCustomCallTrace::MetaEmission(emission) => {
                self.custom = Some(PendingResidentCustomCallTrace::CallbackInFlight);
                return Some(SelectedCallTraceCallback::MetaEmission(emission));
            }
            state => {
                self.custom = Some(state);
                return None;
            }
        };
        self.custom = Some(PendingResidentCustomCallTrace::CallbackInFlight);
        Some(SelectedCallTraceCallback::Event(event))
    }

    pub(crate) fn restore_custom_trace_event(&mut self, event: SelectedCallTraceCallback) {
        assert!(matches!(
            self.custom,
            Some(PendingResidentCustomCallTrace::CallbackInFlight)
        ));
        self.custom = Some(match event {
            SelectedCallTraceCallback::Event(event) => PendingResidentCustomCallTrace::Event(event),
            SelectedCallTraceCallback::MetaEmission(emission) => {
                PendingResidentCustomCallTrace::MetaEmission(emission)
            }
        });
    }

    pub(crate) fn complete_custom_trace_event(&mut self) {
        assert!(matches!(
            self.custom,
            Some(PendingResidentCustomCallTrace::CallbackInFlight)
        ));
        self.custom = Some(PendingResidentCustomCallTrace::Completed);
    }
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentCustomCallTrace {
    Recipe {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
        flags: u32,
    },
    Event(Box<crate::selected_tracer_event::SelectedTracerEvent>),
    MetaEmission(PendingResidentMetaCallEmission),
    CallbackInFlight,
    Completed,
}

/// The existing call callback loan, including its accepted meta cohort.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedCallTraceCallback {
    Event(Box<crate::selected_tracer_event::SelectedTracerEvent>),
    MetaEmission(PendingResidentMetaCallEmission),
}

impl SelectedCallTraceCallback {
    pub(crate) fn advance(
        &mut self,
        context: &crate::selected_tracer_event::SelectedTracerEventContext,
        environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        budget: usize,
    ) -> std::thread::Result<
        Result<
            crate::selected_tracer_event::SelectedTracerEventProgress,
            crate::selected_tracer_event::SelectedTracerEventFailure,
        >,
    > {
        match self {
            Self::Event(event) => event.advance(context, environment, budget),
            Self::MetaEmission(emission) => emission.advance(environment, budget),
        }
    }

    pub(crate) fn meta_probe_decision(
        &self,
    ) -> Option<crate::selected_tracer_event::SelectedMetaTraceProbeDecision> {
        match self {
            Self::Event(event) => event.meta_probe_decision(),
            Self::MetaEmission(_) => None,
        }
    }

    pub(crate) fn into_meta_owner(
        self,
    ) -> Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner> {
        match self {
            Self::Event(event) => event,
            Self::MetaEmission(_) => {
                unreachable!("only an accepted probe transfers its callback owner")
            }
        }
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Event(event) => event.retire(),
            Self::MetaEmission(emission) => emission.retire(),
        }
    }
}

/// Final arguments prepared after PAM for the one previously accepted cohort.
pub(crate) struct PendingResidentMetaCallEmission {
    owner: Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>,
    documents: crate::selected_tracer_event_document::SelectedTracerEventDocumentSession,
    completed: bool,
    result: Option<dreamvm_bif_traits::NifCallOutcome>,
}

impl PendingResidentMetaCallEmission {
    pub(crate) fn new(
        owner: Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>,
        state: dreamvm_term::OwnedTerm,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
        flags: u32,
        scheduler_id: u32,
    ) -> Self {
        Self {
            owner,
            documents:
                crate::selected_tracer_event_document::SelectedTracerEventDocumentSession::new(
                    state,
                    parts,
                    flags,
                    scheduler_id,
                ),
            completed: false,
            result: None,
        }
    }

    fn advance(
        &mut self,
        environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        budget: usize,
    ) -> std::thread::Result<
        Result<
            crate::selected_tracer_event::SelectedTracerEventProgress,
            crate::selected_tracer_event::SelectedTracerEventFailure,
        >,
    > {
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        if self.completed {
            return Ok(Ok(Progress::Complete { work: 0 }));
        }
        let work = match self.documents.resume(budget.max(1)) {
            Ok(crate::selected_tracer_event_document::SelectedTracerEventDocumentProgress::Pending { work }) => return Ok(Ok(Progress::Pending { work })),
            Ok(crate::selected_tracer_event_document::SelectedTracerEventDocumentProgress::Ready { work }) => work,
            Err(_) => return Ok(Err(crate::selected_tracer_event::SelectedTracerEventFailure::Document)),
        };
        let (_, arguments) = self
            .documents
            .arguments()
            .expect("complete meta emission documents");
        // Publication retry never re-enters a callback whose effect has begun.
        self.completed = true;
        match self.owner.emit_trace(environment, arguments)? {
            Ok(result) => self.result = Some(result),
            Err(_) => {
                return Ok(Err(
                    crate::selected_tracer_event::SelectedTracerEventFailure::Document,
                ));
            }
        }
        Ok(Ok(Progress::Complete {
            work: work.saturating_add(1),
        }))
    }

    fn retire(self) -> std::thread::Result<()> {
        let Self {
            owner,
            documents,
            completed: _,
            result,
        } = self;
        let mut first = None;
        for outcome in [
            owner.retire(),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(documents))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result))),
        ] {
            if let Err(incident) = outcome {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// One original remote Port frame and its driver-disposition receipt.
pub(crate) struct PendingRoutedPortTrace {
    pub(crate) sender: dreamvm_node_substrate::HostOpSender,
    pub(crate) frame: Option<dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame>,
    pub(crate) completion: std::sync::mpsc::Receiver<bool>,
    pub(crate) disposition: Option<bool>,
}

impl PendingRoutedPortTrace {
    fn poll_disposition(&mut self) -> bool {
        if self.disposition.is_some() {
            return true;
        }
        match self.completion.try_recv() {
            Ok(delivered) => {
                self.disposition = Some(delivered);
                true
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.disposition = Some(false);
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
        }
    }

    fn accepted_pending(&mut self) -> bool {
        self.frame.is_none() && !self.poll_disposition()
    }

    pub(crate) fn advance(&mut self, table: &dreamvm_port::PortTable) -> bool {
        if let Some(mut frame) = self.frame.take() {
            if let Some(parts) = frame.parts.as_mut()
                && let Some((original_length, suffix, length)) =
                    crate::process_kernel::complete_unpublished_call_port_clock(parts)
            {
                let payload = frame.payload.as_mut().expect("original encoded frame");
                let prefix = payload.len() - original_length;
                assert!(
                    prefix + length <= payload.capacity(),
                    "clock capacity precedes publication"
                );
                payload.truncate(prefix);
                payload.extend_from_slice(&suffix[..length]);
            }
            let queued = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.sender
                    .send_recovering(dreamvm_node_substrate::HostOp::SelectedPortTraceFrame(
                        frame,
                    ))
            }));
            match queued {
                Ok(Ok(())) => {}
                Ok(Err(rejected)) => {
                    let dreamvm_node_substrate::HostOp::SelectedPortTraceFrame(frame) =
                        rejected.into_op()
                    else {
                        unreachable!("same original trace frame refused");
                    };
                    if table
                        .selected_port_home(&frame.port)
                        .ok()
                        .flatten()
                        .is_some()
                    {
                        self.frame = Some(frame);
                        return false;
                    }
                    if let Err(incident) = frame.retire(false) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                Err(incident) => crate::host_attachment::retire_panic_contained(incident),
            }
        }
        self.poll_disposition()
    }
}

/// One source-free IP port event retained while its detached roles encode and
/// its complete ETF frame is copied in bounded slices. The original parts
/// remain owned here until queue admission commits or the event retires.
pub(crate) struct PendingSelectedPortTrace {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) parts: dreamvm_process::inbox::ResidentTracePortParts,
    pub(crate) first: Option<dreamvm_etf::SelectedOwnedEtfTerm>,
    pub(crate) second: Option<dreamvm_etf::SelectedOwnedEtfTerm>,
    pub(crate) third: Option<dreamvm_etf::SelectedOwnedEtfTerm>,
    pub(crate) encoding: Option<dreamvm_etf::SelectedOwnedEtfEncodeSession>,
    pub(crate) flatten: Option<PendingSelectedPortTraceFlatten>,
    pub(crate) ready: Option<Vec<u8>>,
}

pub(crate) struct PendingSelectedPortTraceFlatten {
    pub(crate) segments: Vec<SelectedPortTraceWireSegment>,
    pub(crate) segment_index: usize,
    pub(crate) segment_offset: usize,
    pub(crate) output: Vec<u8>,
}

pub(crate) enum SelectedPortTraceWireSegment {
    Encoded(dreamvm_etf::EncodedEtfChunk),
    FirstOwned(usize),
    SecondOwned(usize),
    ThirdOwned(usize),
}

impl PendingSelectedPortTrace {
    pub(crate) fn new(
        port: dreamvm_term::Port,
        parts: dreamvm_process::inbox::ResidentTracePortParts,
    ) -> Self {
        Self {
            port,
            parts,
            first: None,
            second: None,
            third: None,
            encoding: None,
            flatten: None,
            ready: None,
        }
    }

    pub(crate) fn role(&self, index: usize) -> Option<&dreamvm_term::OwnedTerm> {
        use dreamvm_process::inbox::{ResidentTracePortParts, ResidentTracePortTarget};
        match (&self.parts, index) {
            (
                ResidentTracePortParts::Call {
                    arguments, result, ..
                },
                0,
            ) => arguments.as_ref().or(result.as_ref()),
            (
                ResidentTracePortParts::Call {
                    arguments: Some(_),
                    result,
                    ..
                },
                1,
            ) => result.as_ref(),
            (
                ResidentTracePortParts::Relationship {
                    target: dreamvm_process::inbox::ResidentRelationshipTraceTarget::Owned(target),
                    ..
                },
                0,
            ) => Some(target),
            (ResidentTracePortParts::Spawn { arguments, .. }, 0) => Some(arguments),
            (ResidentTracePortParts::Exit { reason, .. }, 0)
            | (ResidentTracePortParts::PortClosed { reason, .. }, 0) => Some(reason),
            (ResidentTracePortParts::Receive { message, .. }, 0)
            | (ResidentTracePortParts::PortReceive { message, .. }, 0)
            | (ResidentTracePortParts::PortSendMessage { message, .. }, 0) => Some(message),
            (ResidentTracePortParts::ReturnFrom { value, .. }, 0)
            | (ResidentTracePortParts::ExceptionFrom { value, .. }, 0) => Some(value),
            (ResidentTracePortParts::Send { message, .. }, 0) => Some(message),
            (
                ResidentTracePortParts::Send {
                    target: ResidentTracePortTarget::Owned(target),
                    ..
                },
                1,
            ) => Some(target),
            (
                ResidentTracePortParts::Receive {
                    match_spec_result, ..
                },
                1,
            )
            | (
                ResidentTracePortParts::Send {
                    target: ResidentTracePortTarget::Rootless(_),
                    match_spec_result,
                    ..
                },
                1,
            )
            | (
                ResidentTracePortParts::Send {
                    target: ResidentTracePortTarget::Owned(_),
                    match_spec_result,
                    ..
                },
                2,
            ) => match_spec_result.as_ref(),
            _ => None,
        }
    }

    /// Publish deferred same-VM MagicRef recovery only after the port queue
    /// owns the complete frame, then retire every exact detached source.
    pub(crate) fn finish_after_port_commit(self) -> std::thread::Result<()> {
        self.retire_with_disposition(true)
    }

    /// Retire each original encoding owner independently after the resident loan.
    /// Only an actual accepted driver frame publishes its deferred identity saves.
    pub(crate) fn retire_with_disposition(self, delivered: bool) -> std::thread::Result<()> {
        let Self {
            first,
            second,
            third,
            parts,
            encoding,
            flatten,
            ready,
            port,
        } = self;
        let mut first_incident = None;
        let mut keep = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first_incident.is_none() {
                    first_incident = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        };
        for encoded in [first, second, third].into_iter().flatten() {
            let (source, chunks, saves) = encoded.into_parts();
            for save in saves {
                keep(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if delivered {
                            save.publish().map_err(|_| {
                                Box::new("selected IP trace MagicRef save rejected")
                                    as Box<dyn std::any::Any + Send>
                            })
                        } else {
                            drop(save);
                            Ok(())
                        }
                    }))
                    .unwrap_or_else(Err),
                );
            }
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(source),
            )));
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(chunks),
            )));
        }
        keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(parts),
        )));
        keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(encoding),
        )));
        keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(flatten),
        )));
        keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop((ready, port)),
        )));
        first_incident.map_or(Ok(()), Err)
    }

    /// Advance at most one detached role or one bounded byte-copy window.
    /// Complete a relationship event before any caller or target mutation.
    /// Valid authored graphs have no traversal cap. Every capacity refusal
    /// remains on the unpublished side of the relationship transaction.
    pub(crate) fn prepare_relationship_before_publication(&mut self) -> Result<usize, ()> {
        use dreamvm_etf::SelectedOwnedEtfEncodeProgress as Progress;
        debug_assert!(matches!(
            self.parts,
            dreamvm_process::inbox::ResidentTracePortParts::Relationship { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::Spawn { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::Schedule { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::GarbageCollection { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortProcessEvent { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortNameEvent { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortSchedule { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortSendConnected { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortSendClosed { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortOpen { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortClosed { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortSendMessage { .. }
                | dreamvm_process::inbox::ResidentTracePortParts::PortReceive { .. }
        ));
        let mut charged = 0usize;
        if let Some(source) = self.role(0) {
            let mut session = dreamvm_etf::SelectedOwnedEtfEncodeSession::new(source.clone());
            loop {
                match session.resume(4_096) {
                    Progress::Pending {
                        session: next,
                        work_charged,
                    } => {
                        charged = charged.saturating_add(work_charged);
                        session = next;
                    }
                    Progress::NeedCapacity {
                        session: mut next,
                        work_charged,
                        required,
                    } => {
                        charged = charged.saturating_add(work_charged);
                        next.reserve_work_capacity(required).map_err(|_| ())?;
                        session = next;
                    }
                    Progress::Ready {
                        encoded,
                        work_charged,
                    } => {
                        charged = charged.saturating_add(work_charged);
                        self.first = Some(encoded);
                        break;
                    }
                    Progress::Failed { .. } => return Err(()),
                }
            }
        }
        match self.advance(usize::MAX) {
            SelectedPortTraceAdvance::Ready { work_charged } => {
                Ok(charged.saturating_add(work_charged))
            }
            SelectedPortTraceAdvance::Pending { .. } | SelectedPortTraceAdvance::Fatal { .. } => {
                Err(())
            }
        }
    }

    /// Advance at most one detached role or one bounded byte-copy window.
    pub(crate) fn advance(&mut self, work_budget: usize) -> SelectedPortTraceAdvance {
        use dreamvm_etf::SelectedOwnedEtfEncodeProgress as Progress;

        if self.ready.is_some() {
            return SelectedPortTraceAdvance::Ready { work_charged: 0 };
        }
        for index in 0..3 {
            if self.role(index).is_none()
                || match index {
                    0 => self.first.is_some(),
                    1 => self.second.is_some(),
                    _ => self.third.is_some(),
                }
            {
                continue;
            }
            let session = self.encoding.take().unwrap_or_else(|| {
                dreamvm_etf::SelectedOwnedEtfEncodeSession::new(
                    self.role(index)
                        .expect("one selected port trace role remains retained")
                        .clone(),
                )
            });
            return match session.resume(work_budget.max(1)) {
                Progress::Pending {
                    session,
                    work_charged,
                } => {
                    self.encoding = Some(session);
                    SelectedPortTraceAdvance::Pending {
                        work_charged,
                        disposition: SelectedPortTracePending::Work,
                    }
                }
                Progress::NeedCapacity {
                    mut session,
                    work_charged,
                    required,
                } => {
                    let disposition = if session.reserve_work_capacity(required).is_ok() {
                        SelectedPortTracePending::Work
                    } else {
                        SelectedPortTracePending::ResourceRefusal
                    };
                    self.encoding = Some(session);
                    SelectedPortTraceAdvance::Pending {
                        work_charged,
                        disposition,
                    }
                }
                Progress::Ready {
                    encoded,
                    work_charged,
                } => {
                    match index {
                        0 => self.first = Some(encoded),
                        1 => self.second = Some(encoded),
                        _ => self.third = Some(encoded),
                    }
                    SelectedPortTraceAdvance::Pending {
                        work_charged,
                        disposition: SelectedPortTracePending::Work,
                    }
                }
                Progress::Failed {
                    source,
                    error,
                    work_charged,
                } => {
                    drop(source);
                    SelectedPortTraceAdvance::Fatal {
                        error: dreamvm_etf::SelectedEtfEncodeFailure::Etf(error),
                        work_charged,
                    }
                }
            };
        }
        if self.flatten.is_none() {
            match self.prepare_flatten() {
                Ok(flatten) => self.flatten = Some(flatten),
                Err(dreamvm_etf::SelectedEtfEncodeFailure::Capacity) => {
                    return SelectedPortTraceAdvance::Pending {
                        work_charged: 0,
                        disposition: SelectedPortTracePending::ResourceRefusal,
                    };
                }
                Err(error) => {
                    return SelectedPortTraceAdvance::Fatal {
                        error,
                        work_charged: 0,
                    };
                }
            }
        }
        let flatten = self
            .flatten
            .as_mut()
            .expect("one prepared port trace has a flatten cursor");
        let mut work_charged = 0;
        while work_charged < work_budget.max(1) && flatten.segment_index < flatten.segments.len() {
            let segment = &flatten.segments[flatten.segment_index];
            let bytes: &[u8] = match segment {
                SelectedPortTraceWireSegment::Encoded(bytes) => bytes.as_ref(),
                SelectedPortTraceWireSegment::FirstOwned(index) => self
                    .first
                    .as_ref()
                    .expect("one referenced first role is encoded")
                    .chunks()[*index]
                    .as_ref(),
                SelectedPortTraceWireSegment::SecondOwned(index) => self
                    .second
                    .as_ref()
                    .expect("one referenced second role is encoded")
                    .chunks()[*index]
                    .as_ref(),
                SelectedPortTraceWireSegment::ThirdOwned(index) => self
                    .third
                    .as_ref()
                    .expect("one referenced third role is encoded")
                    .chunks()[*index]
                    .as_ref(),
            };
            let remaining = bytes.len() - flatten.segment_offset;
            let count = remaining.min(work_budget.max(1) - work_charged);
            flatten
                .output
                .extend_from_slice(&bytes[flatten.segment_offset..flatten.segment_offset + count]);
            flatten.segment_offset += count;
            work_charged += count;
            if flatten.segment_offset == bytes.len() {
                flatten.segment_index += 1;
                flatten.segment_offset = 0;
            }
        }
        if flatten.segment_index == flatten.segments.len() {
            self.ready = Some(std::mem::take(&mut flatten.output));
            self.flatten = None;
            SelectedPortTraceAdvance::Ready { work_charged }
        } else {
            SelectedPortTraceAdvance::Pending {
                work_charged,
                disposition: SelectedPortTracePending::Work,
            }
        }
    }

    fn prepare_flatten(
        &self,
    ) -> Result<PendingSelectedPortTraceFlatten, dreamvm_etf::SelectedEtfEncodeFailure> {
        use dreamvm_etf::SelectedEtfEncodeEvent as Event;
        use dreamvm_process::inbox::{ResidentTracePortParts as Parts, ResidentTracePortTarget};
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let mut segments = Vec::new();
        let (tracee, timestamp, arity, operation) = match &self.parts {
            Parts::PortProcessEvent {
                tracee,
                timestamp,
                operation,
                ..
            }
            | Parts::PortNameEvent {
                tracee,
                timestamp,
                operation,
                ..
            }
            | Parts::PortSchedule {
                tracee,
                timestamp,
                operation,
                ..
            } => (
                Event::Port(tracee.clone()),
                *timestamp,
                4,
                operation.as_str(),
            ),
            Parts::PortSendMessage {
                tracee,
                timestamp,
                recipient_exists,
                ..
            } => (
                Event::Port(tracee.clone()),
                *timestamp,
                5,
                if *recipient_exists {
                    "send"
                } else {
                    "send_to_non_existing_process"
                },
            ),
            Parts::PortSendConnected {
                tracee, timestamp, ..
            }
            | Parts::PortSendClosed {
                tracee, timestamp, ..
            } => (Event::Port(tracee.clone()), *timestamp, 5, "send"),
            Parts::PortOpen {
                tracee, timestamp, ..
            } => (Event::Port(tracee.clone()), *timestamp, 5, "open"),
            Parts::PortClosed {
                tracee, timestamp, ..
            } => (Event::Port(tracee.clone()), *timestamp, 4, "closed"),
            Parts::PortReceive {
                tracee, timestamp, ..
            } => (Event::Port(tracee.clone()), *timestamp, 4, "receive"),
            Parts::GarbageCollection {
                tracee,
                timestamp,
                operation,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                4,
                operation.atom_name(),
            ),
            Parts::Schedule {
                tracee,
                timestamp,
                operation,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                4,
                operation.atom_name(),
            ),
            Parts::Spawn {
                tracee,
                timestamp,
                spawned,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                5,
                if *spawned { "spawned" } else { "spawn" },
            ),
            Parts::Relationship {
                tracee,
                timestamp,
                operation,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                4,
                operation.atom_name(),
            ),
            Parts::Name {
                tracee,
                timestamp,
                registered,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                4,
                if *registered {
                    "register"
                } else {
                    "unregister"
                },
            ),
            Parts::Exit {
                tracee, timestamp, ..
            } => (Event::Pid(tracee.clone()), *timestamp, 4, "exit"),
            Parts::Receive {
                tracee,
                timestamp,
                match_spec_result,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                4 + usize::from(match_spec_result.is_some()),
                "receive",
            ),
            Parts::Call {
                tracee,
                timestamp,
                result,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                if result.is_some() { 5 } else { 4 },
                "call",
            ),
            Parts::ReturnFrom {
                tracee, timestamp, ..
            } => (Event::Pid(tracee.clone()), *timestamp, 5, "return_from"),
            Parts::ReturnTo {
                tracee, timestamp, ..
            } => (Event::Pid(tracee.clone()), *timestamp, 4, "return_to"),
            Parts::ExceptionFrom {
                tracee, timestamp, ..
            } => (Event::Pid(tracee.clone()), *timestamp, 5, "exception_from"),
            Parts::Send {
                tracee,
                timestamp,
                operation,
                match_spec_result,
                ..
            } => (
                Event::Pid(tracee.clone()),
                *timestamp,
                5 + usize::from(match_spec_result.is_some()),
                match operation {
                    dreamvm_process::ResidentSendTraceOperation::Send => "send",
                    dreamvm_process::ResidentSendTraceOperation::SendToNonExistingProcess => {
                        "send_to_non_existing_process"
                    }
                    dreamvm_process::ResidentSendTraceOperation::Receive => {
                        unreachable!("a receive event has its own port parts")
                    }
                },
            ),
        };
        let has_timestamp = !matches!(timestamp, TraceTimestampSnapshot::None);
        push_port_trace_header(&mut segments, &[131])?;
        let scheduler_id = match &self.parts {
            Parts::Schedule { scheduler_id, .. } => *scheduler_id,
            _ => None,
        };
        push_port_trace_tuple(
            &mut segments,
            arity + usize::from(has_timestamp) + usize::from(scheduler_id.is_some()),
        )?;
        push_port_trace_scalar(
            &mut segments,
            Event::Atom(erly_symbols::Atom::known(if has_timestamp {
                "trace_ts"
            } else {
                "trace"
            })),
        )?;
        push_port_trace_scalar(&mut segments, tracee)?;
        push_port_trace_scalar(
            &mut segments,
            Event::Atom(erly_symbols::Atom::known(operation)),
        )?;
        match &self.parts {
            Parts::GarbageCollection {
                operation, info, ..
            } => {
                let fields = operation.fields(*info);
                push_port_trace_header(&mut segments, &[108, 0, 0, 0, fields.len() as u8])?;
                for (key, value) in fields {
                    push_port_trace_tuple(&mut segments, 2)?;
                    push_port_trace_scalar(
                        &mut segments,
                        Event::Atom(erly_symbols::Atom::known(key)),
                    )?;
                    push_port_trace_unsigned(&mut segments, value as u64)?;
                }
                push_port_trace_scalar(&mut segments, Event::Nil)?;
            }
            Parts::Schedule { mfa, .. } => match mfa {
                Some((module, function, arity)) => {
                    push_port_trace_tuple(&mut segments, 3)?;
                    push_port_trace_scalar(&mut segments, Event::Atom(module.clone()))?;
                    push_port_trace_scalar(&mut segments, Event::Atom(function.clone()))?;
                    push_port_trace_scalar(&mut segments, Event::Small(i64::from(*arity)))?;
                }
                None => push_port_trace_scalar(&mut segments, Event::Small(0))?,
            },
            Parts::Call {
                module,
                function,
                arity,
                arguments,
                ..
            } => {
                push_port_trace_tuple(&mut segments, 3)?;
                push_port_trace_scalar(&mut segments, Event::Atom(module.clone()))?;
                push_port_trace_scalar(&mut segments, Event::Atom(function.clone()))?;
                if arguments.is_some() {
                    push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
                } else {
                    push_port_trace_scalar(&mut segments, Event::Small(i64::from(*arity)))?;
                }
            }
            Parts::ReturnFrom {
                module,
                function,
                arity,
                ..
            }
            | Parts::ReturnTo {
                module,
                function,
                arity,
                ..
            }
            | Parts::ExceptionFrom {
                module,
                function,
                arity,
                ..
            } => {
                push_port_trace_tuple(&mut segments, 3)?;
                push_port_trace_scalar(&mut segments, Event::Atom(module.clone()))?;
                push_port_trace_scalar(&mut segments, Event::Atom(function.clone()))?;
                push_port_trace_scalar(&mut segments, Event::Small(i64::from(*arity)))?;
            }
            Parts::PortProcessEvent { .. }
            | Parts::PortNameEvent { .. }
            | Parts::PortSchedule { .. }
            | Parts::PortSendConnected { .. }
            | Parts::PortSendClosed { .. }
            | Parts::PortOpen { .. }
            | Parts::PortClosed { .. }
            | Parts::PortSendMessage { .. }
            | Parts::PortReceive { .. }
            | Parts::Spawn { .. }
            | Parts::Relationship { .. }
            | Parts::Name { .. }
            | Parts::Exit { .. }
            | Parts::Receive { .. }
            | Parts::Send { .. } => {}
        }
        match &self.parts {
            Parts::PortProcessEvent { peer, .. } => {
                push_port_trace_scalar(&mut segments, Event::Pid(peer.clone()))?
            }
            Parts::PortSchedule { location, .. } => {
                let location = match location {
                    dreamvm_process::inbox::ResidentPortScheduleWhere::Operation(operation) => {
                        Event::Atom(operation.clone())
                    }
                    dreamvm_process::inbox::ResidentPortScheduleWhere::Queued => Event::Small(0),
                };
                push_port_trace_scalar(&mut segments, location)?;
            }
            Parts::PortNameEvent { name, .. } => {
                push_port_trace_scalar(&mut segments, Event::Atom(name.clone()))?
            }
            Parts::PortSendMessage { receiver, .. } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
                push_port_trace_scalar(&mut segments, Event::Pid(receiver.clone()))?;
            }
            Parts::PortSendConnected {
                tracee, receiver, ..
            } => {
                push_port_trace_tuple(&mut segments, 2)?;
                push_port_trace_scalar(&mut segments, Event::Port(tracee.clone()))?;
                push_port_trace_scalar(
                    &mut segments,
                    Event::Atom(erly_symbols::Atom::known("connected")),
                )?;
                push_port_trace_scalar(&mut segments, Event::Pid(receiver.clone()))?;
            }
            Parts::PortSendClosed { receiver, .. } => {
                push_port_trace_scalar(
                    &mut segments,
                    Event::Atom(erly_symbols::Atom::known("closed")),
                )?;
                push_port_trace_scalar(&mut segments, Event::Pid(receiver.clone()))?;
            }
            Parts::PortOpen {
                owner, driver_name, ..
            } => {
                push_port_trace_scalar(&mut segments, Event::Pid(owner.clone()))?;
                push_port_trace_scalar(&mut segments, Event::Atom(driver_name.clone()))?;
            }
            Parts::PortClosed { .. } | Parts::PortReceive { .. } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
            }
            Parts::Spawn {
                child,
                module,
                function,
                ..
            } => {
                push_port_trace_scalar(&mut segments, Event::Pid(child.clone()))?;
                push_port_trace_tuple(&mut segments, 3)?;
                push_port_trace_scalar(&mut segments, Event::Atom(module.clone()))?;
                push_port_trace_scalar(&mut segments, Event::Atom(function.clone()))?;
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
            }
            Parts::Schedule { .. } | Parts::GarbageCollection { .. } => {}
            Parts::Relationship { target, .. } => match target {
                dreamvm_process::inbox::ResidentRelationshipTraceTarget::Pid(pid) => {
                    push_port_trace_scalar(&mut segments, Event::Pid(pid.clone()))?;
                }
                dreamvm_process::inbox::ResidentRelationshipTraceTarget::Owned(_) => {
                    push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
                }
            },
            Parts::Name { name, .. } => {
                push_port_trace_scalar(&mut segments, Event::Atom(name.clone()))?;
            }
            Parts::Call {
                arguments, result, ..
            } => {
                if result.is_some() {
                    let (encoded, second) = if arguments.is_some() {
                        (self.second.as_ref(), 1)
                    } else {
                        (self.first.as_ref(), 0)
                    };
                    push_port_trace_owned(&mut segments, encoded, second)?;
                }
            }
            Parts::Exit { .. } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
            }
            Parts::Receive {
                match_spec_result, ..
            } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
                if match_spec_result.is_some() {
                    push_port_trace_owned(&mut segments, self.second.as_ref(), 1)?;
                }
            }
            Parts::ReturnFrom { .. } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
            }
            Parts::ReturnTo { .. } => {}
            Parts::ExceptionFrom { class, .. } => {
                push_port_trace_tuple(&mut segments, 2)?;
                push_port_trace_scalar(
                    &mut segments,
                    Event::Atom(erly_symbols::Atom::known(class.as_str())),
                )?;
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
            }
            Parts::Send {
                target,
                match_spec_result,
                ..
            } => {
                push_port_trace_owned(&mut segments, self.first.as_ref(), 0)?;
                match target {
                    ResidentTracePortTarget::Owned(_) => {
                        push_port_trace_owned(&mut segments, self.second.as_ref(), 1)?;
                    }
                    ResidentTracePortTarget::Rootless(target) => match target {
                        dreamvm_process::ResidentSendTraceTarget::Pid(pid) => {
                            push_port_trace_scalar(&mut segments, Event::Pid(pid.clone()))?
                        }
                        dreamvm_process::ResidentSendTraceTarget::Alias(reference) => {
                            push_port_trace_scalar(
                                &mut segments,
                                Event::Reference(reference.clone()),
                            )?
                        }
                        dreamvm_process::ResidentSendTraceTarget::Port(port) => {
                            push_port_trace_scalar(&mut segments, Event::Port(port.clone()))?
                        }
                        dreamvm_process::ResidentSendTraceTarget::Registered(atom) => {
                            push_port_trace_scalar(&mut segments, Event::Atom(atom.clone()))?
                        }
                        dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode {
                            name,
                            node,
                        } => {
                            push_port_trace_tuple(&mut segments, 2)?;
                            push_port_trace_scalar(&mut segments, Event::Atom(name.clone()))?;
                            push_port_trace_scalar(&mut segments, Event::Atom(node.clone()))?;
                        }
                    },
                }
                if match_spec_result.is_some() {
                    let (encoded, role) = match target {
                        ResidentTracePortTarget::Owned(_) => (self.third.as_ref(), 2),
                        ResidentTracePortTarget::Rootless(_) => (self.second.as_ref(), 1),
                    };
                    push_port_trace_owned(&mut segments, encoded, role)?;
                }
            }
        }
        if let Some(id) = scheduler_id {
            push_port_trace_scalar(&mut segments, Event::Small(i64::from(id)))?;
        }
        match timestamp {
            TraceTimestampSnapshot::None => {}
            TraceTimestampSnapshot::Now {
                mega_seconds,
                seconds,
                microseconds,
            } => {
                push_port_trace_tuple(&mut segments, 3)?;
                for value in [mega_seconds, seconds, microseconds] {
                    push_port_trace_scalar(&mut segments, Event::Small(value))?;
                }
            }
            TraceTimestampSnapshot::Monotonic(value) => {
                push_port_trace_scalar(&mut segments, Event::Small(value))?;
            }
            TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                push_port_trace_tuple(&mut segments, 2)?;
                push_port_trace_scalar(&mut segments, Event::Small(time))?;
                push_port_trace_scalar(&mut segments, Event::Small(unique))?;
            }
        }
        let mut total = 0usize;
        for segment in &segments {
            let length = match segment {
                SelectedPortTraceWireSegment::Encoded(bytes) => bytes.len(),
                SelectedPortTraceWireSegment::FirstOwned(index) => self
                    .first
                    .as_ref()
                    .expect("one first owned role was encoded")
                    .chunks()[*index]
                    .len(),
                SelectedPortTraceWireSegment::SecondOwned(index) => self
                    .second
                    .as_ref()
                    .expect("one second owned role was encoded")
                    .chunks()[*index]
                    .len(),
                SelectedPortTraceWireSegment::ThirdOwned(index) => self
                    .third
                    .as_ref()
                    .expect("one third owned role was encoded")
                    .chunks()[*index]
                    .len(),
            };
            total = total
                .checked_add(length)
                .ok_or(dreamvm_etf::SelectedEtfEncodeFailure::WireLimit)?;
        }
        if total > u32::MAX as usize {
            return Err(dreamvm_etf::SelectedEtfEncodeFailure::WireLimit);
        }
        let mut output = Vec::new();
        // Clock completion uses the same output admission. The extra capacity
        // is never part of the provisional or emitted wire length.
        let clock_capacity = match &self.parts {
            dreamvm_process::inbox::ResidentTracePortParts::Call { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::ReturnFrom { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::ReturnTo { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::ExceptionFrom { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::PortSchedule { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::PortSendMessage {
                timestamp, ..
            }
            | dreamvm_process::inbox::ResidentTracePortParts::PortSendConnected {
                timestamp, ..
            }
            | dreamvm_process::inbox::ResidentTracePortParts::PortSendClosed {
                timestamp, ..
            }
            | dreamvm_process::inbox::ResidentTracePortParts::PortProcessEvent {
                timestamp, ..
            }
            | dreamvm_process::inbox::ResidentTracePortParts::PortNameEvent { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::PortOpen { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::PortClosed { timestamp, .. }
            | dreamvm_process::inbox::ResidentTracePortParts::PortReceive { timestamp, .. }
                if !matches!(timestamp, TraceTimestampSnapshot::None) =>
            {
                35
            }
            _ => 0,
        };
        let capacity = total
            .checked_add(clock_capacity)
            .ok_or(dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
        output
            .try_reserve_exact(capacity)
            .map_err(|_| dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
        Ok(PendingSelectedPortTraceFlatten {
            segments,
            segment_index: 0,
            segment_offset: 0,
            output,
        })
    }
}

pub(crate) enum SelectedPortTracePending {
    /// Bounded encoding or flattening work advanced the retained event.
    Work,
    /// Storage admission refused before any event publication.
    ResourceRefusal,
}

pub(crate) enum SelectedPortTraceAdvance {
    Pending {
        work_charged: usize,
        disposition: SelectedPortTracePending,
    },
    Ready {
        work_charged: usize,
    },
    Fatal {
        error: dreamvm_etf::SelectedEtfEncodeFailure,
        work_charged: usize,
    },
}

fn push_port_trace_header(
    segments: &mut Vec<SelectedPortTraceWireSegment>,
    bytes: &[u8],
) -> Result<(), dreamvm_etf::SelectedEtfEncodeFailure> {
    let mut chunk = Vec::new();
    chunk
        .try_reserve_exact(bytes.len())
        .map_err(|_| dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
    chunk.extend_from_slice(bytes);
    segments
        .try_reserve(1)
        .map_err(|_| dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
    segments.push(SelectedPortTraceWireSegment::Encoded(
        chunk.into_boxed_slice().into(),
    ));
    Ok(())
}

fn push_port_trace_tuple(
    segments: &mut Vec<SelectedPortTraceWireSegment>,
    arity: usize,
) -> Result<(), dreamvm_etf::SelectedEtfEncodeFailure> {
    let arity = u8::try_from(arity).expect("selected trace tuple arity is at most six");
    push_port_trace_header(segments, &[104, arity])
}

fn push_port_trace_unsigned(
    segments: &mut Vec<SelectedPortTraceWireSegment>,
    value: u64,
) -> Result<(), dreamvm_etf::SelectedEtfEncodeFailure> {
    use dreamvm_etf::{
        SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Progress,
    };
    if let Ok(value) = i64::try_from(value) {
        return push_port_trace_scalar(segments, Event::Small(value));
    }
    let mut stream = dreamvm_etf::SelectedEtfEncodeStream::new(
        dreamvm_etf::SelectedEtfEncodeOptions::otp_default(),
        32,
    );
    stream.push(Event::BeginBigInt {
        sign: dreamvm_term::FragmentBigIntSign::Positive,
        limb_count: 1,
    })?;
    stream.push(Event::BigIntLimb(value))?;
    stream.push(Event::EndBigInt)?;
    let mut finish = stream.finish()?;
    let encoded = loop {
        match finish.resume(32) {
            Progress::Pending { session, .. } => finish = session,
            Progress::Ready { encoded, .. } => break encoded,
            Progress::Failed { error, .. } => return Err(error),
        }
    };
    let (chunks, _deferred_magic) = encoded.into_parts();
    let mut version = true;
    for chunk in &chunks {
        let body = if version {
            version = false;
            debug_assert_eq!(chunk.as_ref().first(), Some(&131));
            &chunk.as_ref()[1..]
        } else {
            chunk.as_ref()
        };
        if !body.is_empty() {
            push_port_trace_header(segments, body)?;
        }
    }
    Ok(())
}

fn push_port_trace_scalar(
    segments: &mut Vec<SelectedPortTraceWireSegment>,
    scalar: dreamvm_etf::SelectedEtfEncodeEvent,
) -> Result<(), dreamvm_etf::SelectedEtfEncodeFailure> {
    let chunks = dreamvm_etf::selected_encode_scalar_body(scalar)?;
    segments
        .try_reserve(chunks.len())
        .map_err(|_| dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
    segments.extend(
        chunks
            .into_iter()
            .map(SelectedPortTraceWireSegment::Encoded),
    );
    Ok(())
}

fn push_port_trace_owned(
    segments: &mut Vec<SelectedPortTraceWireSegment>,
    encoded: Option<&dreamvm_etf::SelectedOwnedEtfTerm>,
    role: usize,
) -> Result<(), dreamvm_etf::SelectedEtfEncodeFailure> {
    let encoded = encoded.expect("one retained owned trace role has a completed ETF body");
    segments
        .try_reserve(encoded.chunk_count())
        .map_err(|_| dreamvm_etf::SelectedEtfEncodeFailure::Capacity)?;
    for index in 0..encoded.chunk_count() {
        segments.push(match role {
            0 => SelectedPortTraceWireSegment::FirstOwned(index),
            1 => SelectedPortTraceWireSegment::SecondOwned(index),
            2 => SelectedPortTraceWireSegment::ThirdOwned(index),
            _ => unreachable!("a trace event retains at most three owned roles"),
        });
    }
    Ok(())
}

// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentSeqTraceSend {
    Recipe {
        tracer: Pid,
        recipe: dreamvm_process::ResidentSeqTraceSendRecipe,
    },
    Ready(dreamvm_process::PreparedResidentSignalDelivery),
}

pub(crate) enum PendingResidentSendPayload {
    LocalMessage {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: dreamvm_process::ResidentStagedMessage,
    },
    AliasSignal {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        recipe: dreamvm_process::ResidentSignalPublicationRecipe,
    },
    ChannelAlias {
        reservation: dreamvm_process::SelectedChannelAliasReservation,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    },
    // The original completion and prepublication admission have succeeded.
    // Only the postloan send progression consumes this same source.
    ChannelReplyReady {
        reservation: dreamvm_process::SelectedChannelAliasReservation,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    },
    DeferredCallerAlias {
        alias: dreamvm_term::Ref,
        generation: dreamvm_process::DirectoryGeneration,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    },
    Remote {
        admission: dreamvm_process::PreparedOwnedDistSendAdmission,
        payload: dreamvm_process::ResidentOwnedSendPayload,
    },
    Port {
        port: dreamvm_term::Port,
        home: Option<usize>,
        operation: dreamvm_port::ResidentPortBang,
        policy: dreamvm_interp::SelectedSendPolicy,
        command_data: Option<dreamvm_term::OwnedTerm>,
        return_message: Option<dreamvm_term::OwnedTerm>,
    },
    Ready(dreamvm_process::PreparedResidentSignalDelivery),
    Dropped,
}

/// Move-only selected receive state retained across publication retries.
///
/// The interpreter retains the sole candidate barrier and matched register
/// root. This scheduler holder contains only a request generation, a rootless
/// allocation-complete removal proof, and an optional destination-owned trace
/// recipe. It can neither inspect nor remove a mailbox entry by itself.
// Keep the move-only transaction inline: advancing a prepared effect or
// retaining its refusal must not add a new allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingResidentReceiveRemoval {
    Unprepared {
        request: ResidentReceiveRemovalRequest,
    },
    Prepared {
        request: ResidentReceiveRemovalRequest,
        removal: dreamvm_process::PreparedResidentReceiveRemoval,
        trace: Option<PendingResidentReceiveTrace>,
    },
}

/// Move-only selected receive event retained across destination retries.
///
/// Both fields are optional solely so `Drop` can retire them under a caught
/// boundary. Ordinary settlement consumes them exactly once through
/// [`Self::into_parts`].
pub(crate) struct PendingResidentReceiveTrace {
    tracer: Option<Pid>,
    recipe: Option<dreamvm_process::ResidentSeqTraceReceiveRecipe>,
}

impl PendingResidentReceiveTrace {
    pub(crate) fn new(tracer: Pid, recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe) -> Self {
        Self {
            tracer: Some(tracer),
            recipe: Some(recipe),
        }
    }

    pub(crate) fn into_parts(mut self) -> (Pid, dreamvm_process::ResidentSeqTraceReceiveRecipe) {
        let tracer = self
            .tracer
            .take()
            .expect("a pending receive trace retains its destination");
        let recipe = self
            .recipe
            .take()
            .expect("a pending receive trace retains its recipe");
        (tracer, recipe)
    }

    pub(crate) fn retire_with_incident(mut self) -> Option<crate::host_attachment::HostPanic> {
        let tracer = self.tracer.take();
        let recipe = self.recipe.take();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((tracer, recipe)))).err()
    }
}

impl Drop for PendingResidentReceiveTrace {
    fn drop(&mut self) {
        let tracer = self.tracer.take();
        let recipe = self.recipe.take();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((tracer, recipe))))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// How the hidden coordinator reached its resident terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OnLoadCoordinatorTerminalOutcome {
    /// The hidden bytecode returned after its private finish intercept.
    Returned,
    /// Process teardown interrupted the hidden bytecode or a purge trap.
    Terminated,
}

/// Root-free scheduler effect detached before one coordinator resident closes.
///
/// The effect deliberately carries no term, executable owner, lease, purge
/// token, or resident pointer. Scheduler auxiliary work may retain it across a
/// transient process-admission refusal without extending process or code
/// liveness.
pub(crate) struct OnLoadCoordinatorTerminalEffect {
    pub(crate) destination: OnLoadCoordinatorDestination,
    pub(crate) module: erly_symbols::Atom,
    pub(crate) phase: dreamvm_interp::OnLoadCoordinatorPhase,
    pub(crate) outcome: OnLoadCoordinatorTerminalOutcome,
    /// `+P` release epoch observed before the last failed recovery admission.
    ///
    /// This is retry control only. It retains neither a seat nor a process.
    pub(crate) retry_after_capacity_epoch: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OnLoadCoordinatorTerminalAction {
    Settle,
    MarkFailedThenRecover,
    RecoverFailedPurge,
}

impl OnLoadCoordinatorTerminalEffect {
    pub(crate) fn action(&self) -> OnLoadCoordinatorTerminalAction {
        match (self.phase, self.outcome) {
            (dreamvm_interp::OnLoadCoordinatorPhase::PublishReady, _)
            | (dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal, _)
            | (
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Returned,
            ) => OnLoadCoordinatorTerminalAction::Settle,
            (dreamvm_interp::OnLoadCoordinatorPhase::CallingHook, _) => {
                OnLoadCoordinatorTerminalAction::MarkFailedThenRecover
            }
            (
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            ) => OnLoadCoordinatorTerminalAction::RecoverFailedPurge,
        }
    }
}

/// Restore either an ordinary native callback or the original terminal report.
pub(crate) enum ProcessApplyResume {
    Native(dreamvm_process::SelectedProcessApplyContinuation),
    DiagnosticQuery,
}

/// Original execution home retained while an ordinary BEAM child runs.
/// A fiber retains its actual boot task and original-thread trap future.
#[expect(
    clippy::large_enum_variant,
    reason = "the parent is already boxed and its original host entry uses preadmitted inline custody"
)]
pub(crate) enum ProcessApplyHome {
    Rust {
        home: crate::host_attachment::ParkedRustHome,
        generation: u64,
        ack: dreamvm_node_substrate::ProcessApplyAck,
    },
    Fiber {
        boot: crate::resident_store::BeamTaskOwner,
        future: dreamvm_error::TrapFuture,
    },
    Callback {
        caller: crate::resident_store::BeamTaskOwner,
        resume: Option<ProcessApplyResume>,
    },
}

/// Move-only published-effect custody retired after original-home restoration.
pub(crate) struct ProcessApplyPostpublicationRetirement {
    pub(crate) containment: crate::process_kernel::PreparedRunningProcessBifContainment,
    pub(crate) trap: Option<dreamvm_process::TrapFuture>,
}

/// Detached settlement awaiting original-home restoration.
#[expect(
    clippy::large_enum_variant,
    reason = "the already boxed parent preadmits terminal storage before execution; another box adds fallible terminal allocation"
)]
pub(crate) enum ProcessApplySettlement {
    Returned(dreamvm_node_substrate::ProcessApplyResult),
    Terminal {
        force_immediate: bool,
        containment_retirement: Option<ProcessApplyPostpublicationRetirement>,
        reason: dreamvm_term::OwnedTerm,
        completion: crate::run_loop::PendingActiveBeamCompletion,
        incident: Option<crate::host_attachment::HostPanic>,
    },
}

/// One original continuation and its detached application terminal.
pub(crate) struct ProcessApplyParent {
    pub(crate) home: ProcessApplyHome,
    pub(crate) caught: bool,
    pub(crate) result: Option<ProcessApplySettlement>,
}

impl ProcessApplyParent {
    pub(crate) fn rust_home_key(&self) -> Option<crate::host_attachment::HostAttachmentKey> {
        match &self.home {
            ProcessApplyHome::Rust { home, .. } => Some(home.key()),
            ProcessApplyHome::Fiber { .. } | ProcessApplyHome::Callback { .. } => None,
        }
    }
}

/// Per-process execution state co-owned by a resident body.
///
/// The resident store selects a runnable BEAM resident and lends its task and
/// process together for one scheduler slot. Lifecycle state (status, mailbox,
/// links, monitors, flags) remains canonical in that resident's `Process`;
/// `Task` holds only the execution-side state needed for the slot.
pub struct Task {
    /// Canonical pid used to correlate the task with its lifecycle record.
    pub(crate) pid: Pid,

    /// Interpreter execution state: registers, call stack, IP, reduction
    /// counter. Mutated exclusively by `Dispatcher::run()` during a slot.
    pub interp: ProcessImpl,

    /// Original logical allowance retained across implementation-only Service.
    pub(crate) reduction_accounting: crate::run_loop::SlotReductionAccounting,

    /// The loaded module this task executes against.
    ///
    /// Tasks from the same code generation share this immutable value. Loading
    /// a new generation replaces the registry entry without changing tasks
    /// that still execute the old generation.
    pub(crate) module: Arc<ActivatedExecutionModule>,

    /// Whether `system_profile(runnable_procs)` currently counts this task as
    /// active.
    ///
    /// OTP emits a `{profile, Pid, active|inactive, ...}` message only at a
    /// true runnable-to-non-runnable transition, not on every context switch
    /// (`profile_runnable_proc` in `erl_process.c`). This edge state suppresses
    /// a false inactive/active pair when reduction exhaustion re-enqueues a
    /// process that remains runnable.
    ///
    /// Emit sites first check whether runnable-process profiling is enabled, so
    /// ordinary scheduling does not read or update this field.
    pub(crate) profile_runnable: bool,

    /// An `in` edge already published for this exact capacity-retried slot.
    /// This scalar purpose marker owns no execution word or heap inventory.
    pub(crate) pending_schedule_in: Option<dreamvm_process::DirectoryGeneration>,

    /// Empty unique terminal cleanup admitted before instruction execution.
    /// Sources enter only when this owner transfers to the selected terminal.
    terminal_cleanup: Option<crate::process_kernel::TaskTerminalCleanupSpare>,

    /// One original slot outcome waiting only for its GC trace publication.
    /// All escaping values are already canonical owned sources, not heap words.
    pub(crate) pending_post_dispatch_gc: Option<crate::run_loop::GcRetrySeat>,

    /// Already prepared hibernate continuation awaiting only collection admission.
    /// Registers and stack remain in the ordinary complete root inventory.
    pub(crate) pending_hibernate_collection: Option<dreamvm_interp::HibernateContinuation>,

    /// Original typed operation destination, absent from ordinary processes.
    pub(crate) on_load_destination: Option<OnLoadCoordinatorDestination>,

    /// Move-only request reparking after a retryable prepublication refusal.
    pub(crate) pending_resident_materialization: ResidentMaterializationSeat,

    /// Consumer half of one selected yielding distributed-spawn admission.
    ///
    /// The interpreter owns only opaque resident root IDs while the lexical
    /// continuation is active. On completion the matching ticket contains the
    /// exact detached canonical roles and blocks bytecode progress until the
    /// scheduler atomically publishes the request queue and reply state.
    pub(crate) pending_selected_dist_spawn: Option<dreamvm_process::SelectedDistSpawnTicket>,

    /// One selected fiber monitor or demonitor ahead of its later-pass poll.
    pub(crate) pending_fiber_relationship: Option<PendingResidentFiberRelationship>,

    /// One selected BEAM-fiber mailbox wait or postcommit resume payload.
    pub(crate) pending_fiber_receive: Option<PendingResidentFiberReceive>,

    /// Destination-owned sequential receive event for one selected native
    /// mailbox terminal. The process holder owns the matched message root and
    /// frozen return request; this rootless recipe survives only destination
    /// refusal and is published before the exact mailbox removal.
    pub(crate) pending_mailbox_await_trace: Option<PendingResidentReceiveTrace>,

    /// Lazy, host-only scratch for this task's operand-local semantic work.
    ///
    /// The boxed one-element array keeps the hot task record to one nullable
    /// pointer while retaining fallible exact-box construction. Publication
    /// stamps and activated qualification capabilities revalidate every
    /// bounded continuation before any row can become ready.
    lexical_semantic_workspace: Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>,

    /// Rootless native control; frozen words live in interpreter bank roots.
    pub(crate) pending_native_execution: Option<Box<dyn crate::SelectedNativeContinuation>>,
    pub(crate) parked_native_callers:
        Vec<crate::selected_native_execution::NativeExternalCallerControl>,
    pub(crate) process_apply_parent: Option<Box<[ProcessApplyParent; 1]>>,
}

const _: [(); core::mem::size_of::<usize>()] =
    [(); core::mem::size_of::<Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>>()];

/// Scheduler task fields admitted to one process-GC inventory.
#[doc(hidden)]
pub(crate) struct TaskGcRootParts<'roots> {
    /// Interpreter-owned execution roots.
    pub(crate) interp: &'roots mut ProcessImpl,
    /// Actual original task retained by process-owned application.
    pub(crate) parked_task: Option<&'roots mut Task>,
    /// Proof that the remaining task fields are identity or metadata only.
    pub(crate) detached: TaskDetachedRootAuthority,
}

/// Owner-minted proof for scheduler task fields outside interpreter state.
///
/// The token is sealed inside this module. [`Task::split_gc_roots`] mints it
/// only after exhaustively destructuring the owning task record.
#[doc(hidden)]
pub(crate) struct TaskDetachedRootAuthority {
    _private: (),
}

impl TaskDetachedRootAuthority {
    pub(crate) fn retain(&self) {}
}

impl Task {
    /// Whether this Fiber's existing Task owns work for its next run-lane turn.
    /// Ordinary receive and body-trap resumptions use their owner Service.
    pub(crate) fn has_pending_fiber_slot_work(&self) -> bool {
        self.pending_resident_materialization.is_some()
            || self.pending_fiber_relationship.is_some()
            || self
                .pending_post_dispatch_gc
                .as_ref()
                .and_then(|seat| seat[0].as_ref())
                .is_some()
    }

    /// Create a new task.
    ///
    /// The caller must set `interp.ip` to the entry offset before admitting the
    /// task and process together to the resident store.
    ///
    /// Lifecycle state for this process lives in the co-owned resident body;
    /// `Task` does not own a `Process` copy.
    pub(crate) fn new(
        pid: Pid,
        interp: ProcessImpl,
        module: Arc<ActivatedExecutionModule>,
    ) -> Self {
        Self {
            pid,
            interp,
            reduction_accounting: crate::run_loop::SlotReductionAccounting::default(),
            module,
            profile_runnable: false,
            pending_schedule_in: None,
            terminal_cleanup: None,
            pending_post_dispatch_gc: None,
            pending_hibernate_collection: None,
            on_load_destination: None,

            pending_resident_materialization: ResidentMaterializationSeat::default(),

            pending_selected_dist_spawn: None,

            pending_fiber_relationship: None,

            pending_fiber_receive: None,

            pending_mailbox_await_trace: None,

            lexical_semantic_workspace: None,
            pending_native_execution: None,
            parked_native_callers: Vec::new(),
            process_apply_parent: None,
        }
    }

    /// Work already published by a postlease Service producer still consumes
    /// the original allowance, without entering the next ordinary fold again.
    pub(crate) fn charge_published_reductions(&mut self, cost: u32) {
        let before = self.interp.current_slot_reductions();
        self.interp.charge_reductions(cost);
        self.reduction_accounting.acknowledge_published_charge(
            before,
            self.interp.current_slot_reductions(),
        );
    }

    /// Move one process's allowance with its same-pid executing Task.
    pub(crate) fn swap_reduction_turn(&mut self, other: &mut Self) {
        self.interp.swap_slot_reductions(&mut other.interp);
        std::mem::swap(&mut self.reduction_accounting, &mut other.reduction_accounting);
    }

    /// Actual caller task retained by process-owned application.
    pub(crate) fn parked_apply_task(&self) -> Option<&Task> {
        self.process_apply_parent
            .as_ref()
            .and_then(|parent| match &parent[0].home {
                ProcessApplyHome::Fiber { boot, .. } => Some(&**boot),
                ProcessApplyHome::Callback { caller, .. } => Some(&**caller),
                ProcessApplyHome::Rust { .. } => None,
            })
    }

    /// Scan the current bank and every actual caller retained by native entry.
    pub(crate) fn scan_process_code(
        &self,
        old: &dreamvm_code_server::OldCodeScanIdentity,
    ) -> dreamvm_interp::ProcessCodeScan {
        let current = self
            .interp
            .current_dispatch_matches_old_code(&self.module, old);
        let mut scan = dreamvm_interp::scan_process_code(&self.interp, current, old);
        let mut parked = self.parked_apply_task();
        while !scan.has_live_frame {
            let Some(caller) = parked else {
                break;
            };
            let current = caller
                .interp
                .current_dispatch_matches_old_code(&caller.module, old);
            let parent = dreamvm_interp::scan_process_code(&caller.interp, current, old);
            scan.has_live_frame = parent.has_live_frame;
            scan.reductions = scan.reductions.saturating_add(parent.reductions);
            parked = caller.parked_apply_task();
        }
        scan
    }

    pub(crate) fn has_pending_native_crash_report(&self) -> bool {
        self.process_apply_parent.as_ref().is_some_and(|parent| {
            matches!(parent[0].result.as_ref(), Some(ProcessApplySettlement::Terminal { completion, .. }) if completion.native_crash_report.is_some())
        })
    }

    pub(crate) fn original_rust_apply_parent(&self) -> Option<&ProcessApplyParent> {
        let mut node = &self.process_apply_parent;
        loop {
            let parent = node.as_ref().map(|parent| &parent[0])?;
            node = match &parent.home {
                ProcessApplyHome::Rust { .. } => return Some(parent),
                ProcessApplyHome::Fiber { boot, .. } => &boot.process_apply_parent,
                ProcessApplyHome::Callback { caller, .. } => &caller.process_apply_parent,
            };
        }
    }

    pub(crate) fn take_original_rust_apply_parent(&mut self) -> ProcessApplyParent {
        let mut node = &mut self.process_apply_parent;
        loop {
            if matches!(
                node.as_ref().map(|parent| &parent[0].home),
                Some(ProcessApplyHome::Rust { .. })
            ) {
                let [parent] = *node.take().expect("one original Rust parent");
                return parent;
            }
            node = match &mut node
                .as_mut()
                .expect("an applied task retains its original home")[0]
                .home
            {
                ProcessApplyHome::Fiber { boot, .. } => &mut boot.process_apply_parent,
                ProcessApplyHome::Callback { caller, .. } => &mut caller.process_apply_parent,
                ProcessApplyHome::Rust { .. } => unreachable!(),
            };
        }
    }

    /// Retire independent callback captures after the execution lease ends.
    pub(crate) fn retire_apply_continuations(
        &mut self,
    ) -> Option<crate::host_attachment::HostPanic> {
        let mut first = None;
        let mut node = &mut self.process_apply_parent;
        while let Some(parent) = node.as_mut() {
            node = match &mut parent[0].home {
                ProcessApplyHome::Rust { .. } => break,
                ProcessApplyHome::Fiber { boot, .. } => &mut boot.process_apply_parent,
                ProcessApplyHome::Callback { caller, resume } => {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(resume.take())
                        }))
                    {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    &mut caller.process_apply_parent
                }
            };
        }
        first
    }

    /// Split this task at the scheduler's process-GC ownership seam.
    ///
    /// The exhaustive pattern prevents a future term-bearing task field from
    /// sitting beside `interp` without an explicit inventory decision.
    pub(crate) fn split_gc_roots(&mut self) -> TaskGcRootParts<'_> {
        let Self {
            pid,
            interp,
            module,
            profile_runnable,
            reduction_accounting,
            pending_schedule_in,
            terminal_cleanup,
            pending_post_dispatch_gc,
            pending_hibernate_collection,
            on_load_destination,

            pending_resident_materialization,

            pending_selected_dist_spawn,

            pending_fiber_relationship,

            pending_fiber_receive,

            pending_mailbox_await_trace,

            lexical_semantic_workspace,
            pending_native_execution,
            parked_native_callers,
            process_apply_parent,
        } = self;
        let _: &Option<Box<dyn crate::SelectedNativeContinuation>> = pending_native_execution;
        let _: &Vec<crate::selected_native_execution::NativeExternalCallerControl> =
            parked_native_callers;
        let parked_home = process_apply_parent.as_mut().map(|parent| {
            let ProcessApplyParent {
                home,
                caught,
                result,
            } = &mut parent[0];
            let _: &bool = caught;
            let _: &Option<ProcessApplySettlement> = result;
            home
        });
        let parked_task = match parked_home {
            Some(ProcessApplyHome::Fiber { boot, future }) => {
                // The future owns detached values. The actual original task
                // is separately walked by the complete root schema.
                let _original_future: &dreamvm_error::TrapFuture = future;
                Some(&mut **boot)
            }
            Some(ProcessApplyHome::Callback { caller, resume }) => {
                let _: &Option<ProcessApplyResume> = resume;
                Some(&mut **caller)
            }
            Some(ProcessApplyHome::Rust {
                home,
                generation,
                ack,
            }) => {
                let _: &crate::host_attachment::ParkedRustHome = home;
                let _: &u64 = generation;
                let _: &dreamvm_node_substrate::ProcessApplyAck = ack;
                None
            }
            None => None,
        };
        let _: &Pid = pid;
        let _: &Arc<ActivatedExecutionModule> = module;
        let _: &bool = profile_runnable;
        let _: &crate::run_loop::SlotReductionAccounting = reduction_accounting;
        let _: &Option<dreamvm_process::DirectoryGeneration> = pending_schedule_in;
        // The spare cohort is empty, so it owns neither words nor detached sources.
        let _: &Option<crate::process_kernel::TaskTerminalCleanupSpare> = terminal_cleanup;
        // The GC continuation retains only owned values and scalar phase metadata.
        let _: &Option<crate::run_loop::GcRetrySeat> = pending_post_dispatch_gc;
        let _: &Option<dreamvm_interp::HibernateContinuation> = pending_hibernate_collection;
        let _: &Option<OnLoadCoordinatorDestination> = on_load_destination;

        let _: &ResidentMaterializationSeat = pending_resident_materialization;

        let _: &Option<dreamvm_process::SelectedDistSpawnTicket> = pending_selected_dist_spawn;

        let _: &Option<PendingResidentFiberRelationship> = pending_fiber_relationship;

        let _: &Option<PendingResidentFiberReceive> = pending_fiber_receive;

        let _: &Option<PendingResidentReceiveTrace> = pending_mailbox_await_trace;

        let _: &Option<Box<[PreparedLexicalSemanticWorkspace; 1]>> = lexical_semantic_workspace;
        TaskGcRootParts {
            interp,
            parked_task,
            detached: TaskDetachedRootAuthority { _private: () },
        }
    }

    pub(crate) fn try_prepare_terminal_cleanup(
        &mut self,
    ) -> Result<(), crate::process_kernel::ResidentTerminalPrepareError> {
        if self.terminal_cleanup.is_none() {
            self.terminal_cleanup =
                Some(crate::process_kernel::TaskTerminalCleanupSpare::try_new()?);
        }
        Ok(())
    }

    pub(crate) fn take_terminal_cleanup(
        &mut self,
    ) -> crate::process_kernel::PreparedResidentTerminalCleanupOwner {
        self.terminal_cleanup
            .take()
            .expect("instruction entry preadmits terminal cleanup")
            .into_owner()
    }

    /// Fallibly materialize and preflight the cold root-task slot.
    pub(crate) fn try_prepare_lexical_semantic_workspace(
        &mut self,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        Self::try_prepare_lexical_semantic_workspace_slot(&mut self.lexical_semantic_workspace)
            .map(|_| ())
    }

    pub(crate) fn try_prepare_lexical_semantic_workspace_slot(
        slot: &mut Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>,
    ) -> Result<&mut PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceRejection>
    {
        if slot.is_none() {
            let mut exact = Vec::new();
            exact
                .try_reserve_exact(1)
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
            if exact.capacity() != 1 {
                return Err(PreparedLexicalSemanticWorkspaceRejection::Capacity);
            }
            exact.push(PreparedLexicalSemanticWorkspace::new());
            let boxed = exact.into_boxed_slice();
            let mut boxed: Box<[PreparedLexicalSemanticWorkspace; 1]> = boxed
                .try_into()
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
            boxed[0].try_reserve_pair_capacity(1, 0)?;
            *slot = Some(boxed);
            return Ok(&mut slot
                .as_deref_mut()
                .expect("a successfully materialized semantic workspace remains installed")[0]);
        }
        let workspace = &mut slot
            .as_deref_mut()
            .expect("a successfully materialized semantic workspace remains installed")[0];
        workspace.try_reserve_pair_capacity(1, 0)?;
        Ok(workspace)
    }

    /// Lend execution state together with the optional lexical workspace.
    ///
    /// The higher-ranked callback keeps every view borrowed from the process
    /// heap and the task-owned workspace inside one lexical scope. Callers may
    /// return only owned slot outcomes; a resident view cannot escape this
    /// boundary. An absent workspace is significant: the first semantic
    /// instruction must run far enough to request fallible workspace
    /// preparation from the scheduler.
    pub(crate) fn with_optional_lexical_semantic_workspace<R, F>(&mut self, lend: F) -> R
    where
        F: for<'scope> FnOnce(
            &'scope mut ProcessImpl,
            Option<&'scope mut PreparedLexicalSemanticWorkspace>,
            &'scope Arc<ActivatedExecutionModule>,
        ) -> R,
    {
        let Self {
            interp,
            module,
            lexical_semantic_workspace,
            ..
        } = self;
        let workspace = lexical_semantic_workspace
            .as_deref_mut()
            .map(|workspace| &mut workspace[0]);
        lend(interp, workspace, module)
    }

    pub(crate) fn with_lexical_semantic_workspace_slot<R, F>(&mut self, lend: F) -> R
    where
        F: for<'scope> FnOnce(
            &'scope mut ProcessImpl,
            &'scope mut Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>,
            &'scope Arc<ActivatedExecutionModule>,
            &'scope mut Vec<crate::selected_native_execution::NativeExternalCallerControl>,
            &'scope mut crate::run_loop::SlotReductionAccounting,
        ) -> R,
    {
        let Self {
            interp,
            module,
            lexical_semantic_workspace,
            parked_native_callers,
            reduction_accounting,
            ..
        } = self;
        lend(
            interp,
            lexical_semantic_workspace,
            module,
            parked_native_callers,
            reduction_accounting,
        )
    }

    /// Whether this task must resume its same-IP semantic Service barrier.
    pub(crate) fn has_active_lexical_semantic_workspace(&self) -> bool {
        self.lexical_semantic_workspace
            .as_deref()
            .is_some_and(|workspace| workspace[0].has_instruction_barrier())
    }

    /// Retire any same-IP semantic instruction authority after a terminal.
    ///
    /// This is idempotent because lower semantic rejection normally clears
    /// its own operation. The scheduler must still call it for failures while
    /// installing a barrier, including a purpose mismatch against a barrier
    /// left by an earlier contained operation.
    pub(crate) fn finish_lexical_semantic_instruction(&mut self) {
        if let Some(workspace) = self.lexical_semantic_workspace.as_deref_mut() {
            workspace[0].finish_instruction_barrier();
        }
    }

    /// Detach the sole scheduler effect owed by a hidden coordinator terminal.
    ///
    /// Every task-terminal path calls this before closing the resident. Taking
    /// the destination makes settlement one-shot even if teardown itself is
    /// observed through more than one scheduler boundary.
    pub(crate) fn take_on_load_terminal_effect(
        &mut self,
        outcome: OnLoadCoordinatorTerminalOutcome,
    ) -> Option<OnLoadCoordinatorTerminalEffect> {
        self.on_load_destination.as_ref()?;
        let state = self
            .interp
            .on_load_coordinator()
            .expect("a typed on-load destination retains scalar coordinator state");
        let module = state.module().clone();
        let phase = state.phase();
        self.interp.release_on_load_candidate_loan();
        let destination = self
            .on_load_destination
            .take()
            .expect("validated on-load destination remains installed");
        Some(OnLoadCoordinatorTerminalEffect {
            destination,
            module,
            phase,
            outcome,
            retry_after_capacity_epoch: None,
        })
    }
}

/// Original classic birth completion in the existing materialization seat.
/// The original request keeps its rooted interpreter argument prefix. A worker
/// owns the host future and publishes its sole result on the existing resident
/// HostOp lane. Cancellation first aborts that worker outside loans, then rolls
/// back the original table and weak row before retiring these sources.
pub(crate) struct PendingResidentClassicBirth {
    pub(crate) trace: Option<crate::process_kernel::PendingSelectedRootlessTrace>,
    pub(crate) request: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    pub(crate) phase: PendingResidentClassicBirthPhase,
}

pub(crate) enum PendingResidentClassicBirthPhase {
    Admission(dreamvm_bif_inet::ClassicBirthPlan),
    Failure {
        failure: dreamvm_bif_inet::ClassicBirthFailure,
    },
    Rejected {
        plan: dreamvm_bif_inet::ClassicBirthPlan,
        failure: dreamvm_bif_inet::ClassicBirthFailure,
    },
    /// Scalar temporary after moving all owners to postlease retirement.
    Withdrawn,
    Running {
        admission: dreamvm_port::PreparedClassicPortAdmission,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        route: dreamvm_bif_inet::ClassicBirthRegistry,
        worker: tokio::task::JoinHandle<()>,
        cancellation: dreamvm_resources::cancel::CancelOnDrop,
    },
    Published {
        admission: dreamvm_port::PreparedClassicPortAdmission,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        route: dreamvm_bif_inet::ClassicBirthRegistry,
        worker: tokio::task::JoinHandle<()>,
        cancellation: dreamvm_resources::cancel::CancelOnDrop,
        result: dreamvm_bif_inet::PreparedClassicBirth,
    },
    Completed {
        admission: dreamvm_port::PreparedClassicPortAdmission,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        route: dreamvm_bif_inet::ClassicBirthRegistry,
        worker: tokio::task::JoinHandle<()>,
        cancellation: dreamvm_resources::cancel::CancelOnDrop,
        result:
            Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>,
    },
}

impl PendingResidentClassicBirth {
    /// The caller has admitted the weak row, table seat, lifecycle and task
    /// storage, and bound this exact caller's generation-qualified effect lane.
    /// Framework boxing/spawning follows the ordinary trap admission law.
    /// Install the returned purpose before draining host operations. Activate
    /// the original admission's birth token once before starting this worker.
    #[allow(dead_code, reason = "kernel classic birth settlement is joined next")]
    pub(crate) fn start_admitted(
        request: dreamvm_interp::ResidentPortSettlementRequest,
        plan: dreamvm_bif_inet::ClassicBirthPlan,
        admission: dreamvm_port::PreparedClassicPortAdmission,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        effects: dreamvm_node_substrate::ResidentHostEffects,
    ) -> Self {
        use futures_util::FutureExt;
        use std::future::Future;
        let route = plan.registry().clone();
        let handle = plan.context().runtime_handle().clone();
        let resume_ip = request.resume_ip();
        let port = admission.port().clone();
        let cancel = dreamvm_resources::cancel::CancelToken::new();
        let cancellation = dreamvm_resources::cancel::CancelOnDrop::new(cancel.clone());
        let mut future = Box::pin(plan.start(port.clone(), admission.activity_source().clone()));
        let worker = handle.spawn(async move {
            let result = std::panic::AssertUnwindSafe(std::future::poll_fn(move |context| {
                if cancel.is_cancelled() {
                    return std::task::Poll::Ready(Err(
                        dreamvm_bif_inet::ClassicBirthFailure::Error(erly_symbols::Atom::known(
                            "closed",
                        )),
                    ));
                }
                future.as_mut().poll(context)
            }))
            .catch_unwind()
            .await;
            let result = match result {
                Ok(result) => result,
                Err(incident) => {
                    if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(secondary);
                    }
                    Err(dreamvm_bif_inet::ClassicBirthFailure::Raise(
                        dreamvm_bif_traits::ExceptionSpec::RustPanic,
                    ))
                }
            };
            let completion = dreamvm_node_substrate::ResidentHostOp::ClassicBirthCompleted {
                resume_ip,
                port,
                result,
            };
            if let Err(rejected) = effects.send_recovering(completion) {
                // This worker owns no resident or heap loan. Rejection returns
                // the exact source, whose existing envelope contains retirement.
                drop(rejected);
            }
        });
        Self {
            request: Some(request),
            trace: None,
            phase: PendingResidentClassicBirthPhase::Running {
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
            },
        }
    }

    /// Move the exact queued completion into its original task once. The
    /// kernel first validates the live call/module/destination and admission
    /// provenance. A stale or duplicate result returns unchanged for postlease
    /// retirement; no ready future or callback source is dropped by this move.
    #[allow(dead_code, reason = "kernel classic birth completion is joined next")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original accepted source without allocation"
    )]
    pub(crate) fn accept_completion(
        &mut self,
        resume_ip: usize,
        port: &dreamvm_term::Port,
        result: Result<
            dreamvm_bif_inet::PreparedClassicBirth,
            dreamvm_bif_inet::ClassicBirthFailure,
        >,
    ) -> Result<
        (),
        Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>,
    > {
        if self
            .request
            .as_ref()
            .is_none_or(|request| request.resume_ip() != resume_ip)
            || !matches!(&self.phase, PendingResidentClassicBirthPhase::Running {
                admission, .. } if admission.port() == port
                    && port.local_parts(admission.identity_domain()).is_some())
        {
            return Err(result);
        }
        let phase = std::mem::replace(&mut self.phase, PendingResidentClassicBirthPhase::Withdrawn);
        let PendingResidentClassicBirthPhase::Running {
            admission,
            lifecycle,
            route,
            worker,
            cancellation,
        } = phase
        else {
            unreachable!("qualified classic completion remains running")
        };
        self.phase = PendingResidentClassicBirthPhase::Completed {
            admission,
            lifecycle,
            route,
            worker,
            cancellation,
            result,
        };
        Ok(())
    }

    /// Cancel and retire original sources outside every execution/table loan.
    /// The exact owning table must still retain this token's Pending seat.
    pub(crate) fn cancel_and_retire(
        mut self,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        let mut first = None;
        let mut final_lifecycle = None;
        macro_rules! retire {
            ($operation:expr) => {
                if let Err(incident) = $operation {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            };
        }
        if let Some(trace) = self.trace.take() {
            retire!(trace.retire());
        }
        let phase = std::mem::replace(&mut self.phase, PendingResidentClassicBirthPhase::Withdrawn);
        let sources = match phase {
            PendingResidentClassicBirthPhase::Admission(plan) => {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(plan)
                )));
                None
            }
            PendingResidentClassicBirthPhase::Failure { failure } => {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(failure)
                )));
                None
            }
            PendingResidentClassicBirthPhase::Rejected { plan, failure } => {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(plan)
                )));
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(failure)
                )));
                None
            }
            PendingResidentClassicBirthPhase::Running {
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
            } => Some((admission, lifecycle, route, worker, cancellation, None)),
            PendingResidentClassicBirthPhase::Completed {
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
                result,
            } => Some((
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
                Some(result),
            )),
            PendingResidentClassicBirthPhase::Published {
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
                result,
            } => Some((
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
                Some(Ok(result)),
            )),
            PendingResidentClassicBirthPhase::Withdrawn => None,
        };
        if let Some((mut admission, lifecycle, route, worker, cancellation, result)) = sources {
            // Abort precedes any source destruction; the worker retires its own
            // future without resident loans. A racing queued result is rejected
            // by the original request/generation qualification after withdrawal.
            final_lifecycle = lifecycle;
            worker.abort();
            let weak = if admission.is_pending() {
                let weak = match &route {
                    dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry) => registry
                        .remove_classic_locator(admission.port(), admission.identity_domain()),
                    dreamvm_bif_inet::ClassicBirthRegistry::Udp(registry) => registry
                        .remove_classic_locator(admission.port(), admission.identity_domain()),
                };
                table
                    .rollback_classic_port_admission(&mut admission)
                    .expect("original classic admission rolls back at its exact owning table");
                weak
            } else {
                None
            };
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(weak)
            )));
            if let Some(result) = result {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(result)
                )));
            }
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(worker)
            )));
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(cancellation)
            )));
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(route)
            )));
            retire!(admission.retire());
        }
        if let Some(request) = self.request.take() {
            retire!(request.retire());
        }
        retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(final_lifecycle)
        )));
        first.map_or(Ok(()), Err)
    }

    /// Stop an outstanding socket wait before postlease rollback. Abort the
    /// same original runtime task as well as signalling cooperative cancellation.
    /// Its source drops on that worker.
    #[allow(dead_code, reason = "kernel classic birth cancellation is joined next")]
    pub(crate) fn cancel_worker(&self) {
        match &self.phase {
            PendingResidentClassicBirthPhase::Running { worker, .. }
            | PendingResidentClassicBirthPhase::Completed { worker, .. }
            | PendingResidentClassicBirthPhase::Published { worker, .. } => worker.abort(),
            PendingResidentClassicBirthPhase::Admission(_)
            | PendingResidentClassicBirthPhase::Failure { .. }
            | PendingResidentClassicBirthPhase::Rejected { .. }
            | PendingResidentClassicBirthPhase::Withdrawn => {}
        }
    }
}

/// Completion of one target-owner BEAM birth in the existing cold task seat.
/// Its sources are immutable owned roles; the original call retains only its
/// qualified module and destination coordinates, never executable words.
pub(crate) struct PendingResidentLocalSpawn {
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) request: dreamvm_process::SelectedLocalSpawnRequest,
    pub(crate) phase: PendingResidentLocalSpawnPhase,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the admitted move-only source stays inline without a new fallible allocation"
)]
pub(crate) enum PendingResidentLocalSpawnPhase {
    QuotaRefused,
    LifecycleAdmission {
        home: usize,
    },
    Enqueue {
        source: crate::spawn_child::SelectedBeamBirthSource,
        route: crate::spawn_child::SelectedBeamBirthRoute,
    },
    AwaitTarget(tokio::sync::oneshot::Receiver<crate::spawn_child::SelectedBeamBirthReply>),
    Accepted(crate::spawn_child::SelectedBeamBirthReceipt),
    Refused(crate::spawn_child::SelectedBeamBirthSource),
    Published {
        receipt: crate::spawn_child::SelectedBeamBirthReceipt,
        traces: Option<crate::process_kernel::PendingSelectedRootlessTrace>,
    },
    Revoked {
        receipt: Option<crate::spawn_child::SelectedBeamBirthReceipt>,
        sources: crate::process_kernel::PendingSelectedRevokedSpawn,
    },
    CompletedRefusal(crate::spawn_child::SelectedBeamBirthSource),
    Ready,
}

impl PendingResidentLocalSpawn {
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        let phase = std::mem::replace(&mut self.phase, PendingResidentLocalSpawnPhase::Ready);
        match phase {
            PendingResidentLocalSpawnPhase::Published {
                mut receipt,
                traces,
            } => {
                if let Some(traces) = traces
                    && let Err(incident) = traces.retire()
                {
                    first = Some(incident);
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = receipt.try_release();
                    drop(receipt);
                }));
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
            PendingResidentLocalSpawnPhase::Revoked { receipt, sources } => {
                if let Err(incident) = sources.retire() {
                    first = Some(incident);
                }
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt)));
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
            phase => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(phase)))
                {
                    first = Some(incident);
                }
            }
        }
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rustler_nif_reply_drop_rejects_exactly_once() {
        let (reply, result) = std::sync::mpsc::channel();
        drop(PendingRustlerNifReply(Some(reply)));
        assert!(!result.recv().expect("drop completion"));
        assert!(result.recv().is_err());
    }

    #[test]
    fn rustler_nif_reply_terminal_wins_over_drop() {
        let (reply, result) = std::sync::mpsc::channel();
        let mut pending = PendingRustlerNifReply(Some(reply));
        pending.complete(true);
        drop(pending);
        assert!(result.recv().expect("terminal completion"));
        assert!(result.recv().is_err());
    }

    fn effect(
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
        outcome: OnLoadCoordinatorTerminalOutcome,
    ) -> OnLoadCoordinatorTerminalEffect {
        OnLoadCoordinatorTerminalEffect {
            destination: OnLoadCoordinatorDestination::CodeService { operation: 7 },
            module: erly_symbols::Atom::from_utf8(b"on_load_terminal_test").expect("test atom"),
            phase,
            outcome,
            retry_after_capacity_epoch: None,
        }
    }

    #[test]
    fn abnormal_hook_death_enters_failed_purge_recovery() {
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::CallingHook,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::MarkFailedThenRecover,
        );
    }

    #[test]
    fn death_during_failed_purge_reenters_after_token_drop() {
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::RecoverFailedPurge,
        );
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Returned,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::Settle,
        );
    }

    #[test]
    fn publication_and_close_or_stale_terminals_settle_once() {
        for phase in [
            dreamvm_interp::OnLoadCoordinatorPhase::PublishReady,
            dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal,
        ] {
            assert_eq!(
                effect(phase, OnLoadCoordinatorTerminalOutcome::Terminated).action(),
                OnLoadCoordinatorTerminalAction::Settle,
            );
        }
    }

    #[test]
    fn capacity_retry_control_cannot_change_terminal_semantics() {
        let mut retained = effect(
            dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
            OnLoadCoordinatorTerminalOutcome::Terminated,
        );
        let action = retained.action();
        retained.retry_after_capacity_epoch = Some(41);
        assert_eq!(retained.action(), action);
    }
}

pub(crate) struct PendingResidentLocalSpawnFlight {
    call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    request: dreamvm_process::SelectedLocalSpawnRequest,
    phase: PendingResidentLocalSpawnPhaseFlight,
}
impl PendingResidentLocalSpawn {
    fn into_owner_transfer(
        self,
        containment_forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        containment_inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentLocalSpawnFlight {
        let Self {
            call,
            request,
            phase,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer);
        let phase = phase.into_owner_transfer(containment_forward, containment_inverse);
        PendingResidentLocalSpawnFlight {
            call,
            request,
            phase,
        }
    }
}
impl PendingResidentLocalSpawnFlight {
    fn restore(
        self,
        containment_inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentLocalSpawn {
        let Self {
            call,
            request,
            phase,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCallTransfer::restore);
        let phase = phase.restore(containment_inverse);
        PendingResidentLocalSpawn {
            call,
            request,
            phase,
        }
    }
}
pub(crate) struct PendingResidentNameRegistryFlight {
    operation: Option<dreamvm_process::name_registry::SelectedNameRegistryOperation>,
    port_home: Option<PendingResidentPortNameHome>,
    expected_target: Option<dreamvm_process::RegName>,
    documents_ready: bool,
    call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    failure: Option<dreamvm_process::name_registry::SelectedNameRegistryRejection>,
    retired_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    result: dreamvm_term::AtomIndex,
    events: Vec<Option<PendingResidentNameRegistryTrace>>,
    next: usize,
    port_batch: Option<dreamvm_port::PreparedSelectedTracePortBatch>,
}
impl PendingResidentNameRegistry {
    fn into_owner_transfer(self) -> PendingResidentNameRegistryFlight {
        let Self {
            operation,
            port_home,
            expected_target,
            documents_ready,
            call,
            failure,
            retired_routes,
            result,
            events,
            next,
            port_batch,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer);
        PendingResidentNameRegistryFlight {
            operation,
            port_home,
            expected_target,
            documents_ready,
            call,
            failure,
            retired_routes,
            result,
            events,
            next,
            port_batch,
        }
    }
}
impl PendingResidentNameRegistryFlight {
    fn restore(self) -> PendingResidentNameRegistry {
        let Self {
            operation,
            port_home,
            expected_target,
            documents_ready,
            call,
            failure,
            retired_routes,
            result,
            events,
            next,
            port_batch,
        } = self;
        let call = call.map(dreamvm_interp::ResidentProcessBifCallTransfer::restore);
        PendingResidentNameRegistry {
            operation,
            port_home,
            expected_target,
            documents_ready,
            call,
            failure,
            retired_routes,
            result,
            events,
            next,
            port_batch,
        }
    }
}

pub(crate) enum PendingResidentMailboxAwaitCallFlight {
    Process(dreamvm_interp::ResidentProcessBifCallTransfer),
    Stateless(dreamvm_interp::PreparedResidentStatelessBifTargetTransfer),
}
impl PendingResidentMailboxAwaitCall {
    fn into_owner_transfer(self) -> PendingResidentMailboxAwaitCallFlight {
        match self {
            Self::Process(call) => {
                PendingResidentMailboxAwaitCallFlight::Process(call.into_owner_transfer())
            }
            Self::Stateless(call) => {
                PendingResidentMailboxAwaitCallFlight::Stateless(call.into_owner_transfer())
            }
        }
    }
}
impl PendingResidentMailboxAwaitCallFlight {
    fn restore(self) -> PendingResidentMailboxAwaitCall {
        match self {
            Self::Process(call) => PendingResidentMailboxAwaitCall::Process(call.restore()),
            Self::Stateless(call) => PendingResidentMailboxAwaitCall::Stateless(call.restore()),
        }
    }
}

pub(crate) struct PendingResidentMailboxAwaitSeedFlight {
    call: Option<PendingResidentMailboxAwaitCallFlight>,
    target: Option<Pid>,
    timeout_ms: Option<u64>,
    recipe: Option<Box<dyn dreamvm_error::MailboxResumeRecipe + Send>>,
    reply_alias: dreamvm_term::Ref,
    monitor_ref: dreamvm_term::Ref,
    timeout_ref: Option<dreamvm_term::Ref>,
    timeout_deadline: Option<u64>,
}
impl PendingResidentMailboxAwaitSeed {
    fn into_owner_transfer(mut self) -> PendingResidentMailboxAwaitSeedFlight {
        PendingResidentMailboxAwaitSeedFlight {
            call: self
                .call
                .take()
                .map(PendingResidentMailboxAwaitCall::into_owner_transfer),
            target: self.target.take(),
            timeout_ms: self.timeout_ms,
            recipe: self.recipe.take(),
            reply_alias: self.reply_alias.clone(),
            monitor_ref: self.monitor_ref.clone(),
            timeout_ref: self.timeout_ref.take(),
            timeout_deadline: self.timeout_deadline,
        }
    }
}
impl PendingResidentMailboxAwaitSeedFlight {
    fn restore(mut self) -> PendingResidentMailboxAwaitSeed {
        PendingResidentMailboxAwaitSeed {
            call: self
                .call
                .take()
                .map(PendingResidentMailboxAwaitCallFlight::restore),
            target: self.target.take(),
            timeout_ms: self.timeout_ms,
            recipe: self.recipe.take(),
            reply_alias: self.reply_alias.clone(),
            monitor_ref: self.monitor_ref.clone(),
            timeout_ref: self.timeout_ref.take(),
            timeout_deadline: self.timeout_deadline,
        }
    }
}
impl Drop for PendingResidentMailboxAwaitSeedFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.recipe.take());
            drop(self.call.take());
            drop(self.target.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

// Materialization flight preserves every original purpose and its admitted seat.
#[allow(
    clippy::large_enum_variant,
    reason = "the flight moves every original materialization phase without new allocation"
)]
pub(crate) enum PendingResidentMaterializationFlight {
    Operand(OperandMaterializationRequest),
    ListDeconstruction(ListDeconstructionRequest),
    TupleElement(TupleElementProjectionRequest),
    UpdateRecord(UpdateRecordMaterializationRequest),
    PersistentTerm(ResidentPersistentTermRequest),
    NifInit(ResidentNifInitRequest),
    Ets(dreamvm_interp::ResidentEtsRequest),
    SelectVal(SelectValMaterializationRequest),
    PutRecord(PutRecordMaterializationRequest),
    ModuleInfo(ModuleInfoMaterializationRequest),
    StatelessBif(dreamvm_interp::ResidentStatelessBifRequestTransfer),
    SchedulerOnline(crate::offline_evacuation::PendingSchedulerOnlineFlight),
    WritableConstruction(dreamvm_interp::WritableConstructionSettlementRequestTransfer),
    WritableConstructionException(dreamvm_interp::WritableConstructionSettlementRequestTransfer),
    WritableInitialization(dreamvm_interp::WritableInitializationRequestTransfer),
    DistSpawn(PendingResidentDistSpawn),
    LocalSpawn(PendingResidentLocalSpawnFlight),
    NativeSpawn(crate::selected_native_spawn::PendingResidentNativeSpawnFlight),
    ClassicBirth(PendingResidentClassicBirthFlight),
    PrimitivePortConnect(crate::primitive_port_connect::PendingResidentPrimitivePortConnectFlight),
    ClassicDatagram(crate::classic_datagram::PendingResidentClassicDatagramFlight),
    PortHome(crate::port_home_operation::PendingResidentPortHomeFlight),
    TracePatternSource(SelectedTracePatternSourceRequest),
    CallTrace(PendingResidentCallTrace),
    NameRegistry(PendingResidentNameRegistryFlight),
    RootlessTrace(crate::process_kernel::PendingSelectedRootlessTraceFlight),
    FailedNativeBuild(PendingNativeBuildRetirementFlight),
    FiberEval(PendingResidentFiberEvalFlight),
    FiberResolver(PendingResidentFiberResolverFlight),
    FiberExit(PendingResidentFiberExitFlight),
    FiberTimerArm(PendingResidentFiberTimerArmFlight),
    FiberGenCall(PendingResidentFiberGenCallFlight),
    FiberMultiCall(PendingResidentFiberMultiCallFlight),
    MailboxAwaitStart(PendingResidentMailboxAwaitSeedFlight),
    CallbackResume(dreamvm_error::TrapFuture),
    Send(PendingResidentSendFlight),
    InetControl(PendingResidentInetControlFlight),
    ReceiveRemoval(PendingResidentReceiveRemovalFlight),
    ExceptionFrom(PendingResidentExceptionFromSequence),
}

impl PendingResidentMaterialization {
    fn into_owner_transfer(
        self,
        recipe_forward: Option<dreamvm_nif::EncodeRecipeCohortForward>,
        mut containment_forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        mut destination_forward: Option<dreamvm_messaging::DestCohortForward>,
        mut stateless_bif_forward: Option<
            dreamvm_interp::ResidentStatelessBifRequestTransferStorage,
        >,
        stateless_bif_inverse: &mut Option<
            dreamvm_interp::ResidentStatelessBifRequestRestoreStorage,
        >,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingResidentMaterializationFlight,
        Option<MailboxAwaitBoxInverse>,
        Option<dreamvm_nif::EncodeRecipeCohortInverse>,
        Option<crate::process_kernel::MaterializationContainmentInverse>,
        Option<dreamvm_messaging::DestCohortInverse>,
    ) {
        let mut mailbox = None;
        let mut recipe_forward = recipe_forward;
        let mut recipes = None;
        let mut containment_inverse = None;
        let mut destination_inverse = None;
        let flight = match self {
            Self::Operand(value) => PendingResidentMaterializationFlight::Operand(value),
            Self::ListDeconstruction(value) => {
                PendingResidentMaterializationFlight::ListDeconstruction(value)
            }
            Self::TupleElement(value) => PendingResidentMaterializationFlight::TupleElement(value),
            Self::UpdateRecord(value) => PendingResidentMaterializationFlight::UpdateRecord(value),
            Self::PersistentTerm(value) => {
                PendingResidentMaterializationFlight::PersistentTerm(value)
            }
            Self::NifInit(value) => PendingResidentMaterializationFlight::NifInit(value),
            Self::Ets(value) => PendingResidentMaterializationFlight::Ets(value),
            Self::SelectVal(value) => PendingResidentMaterializationFlight::SelectVal(value),
            Self::PutRecord(value) => PendingResidentMaterializationFlight::PutRecord(value),
            Self::ModuleInfo(value) => PendingResidentMaterializationFlight::ModuleInfo(value),
            Self::StatelessBif(value) => {
                let storage = stateless_bif_forward
                    .take()
                    .expect("stateless BIF request transfer was prepared before drain");
                let (flight, inverse) = value.into_prepared_owner_transfer(storage);
                *stateless_bif_inverse = Some(inverse);
                PendingResidentMaterializationFlight::StatelessBif(flight)
            }
            Self::SchedulerOnline(value) => {
                PendingResidentMaterializationFlight::SchedulerOnline(value.into_owner_transfer())
            }
            Self::WritableConstruction(value) => {
                PendingResidentMaterializationFlight::WritableConstruction(
                    value.into_owner_transfer(),
                )
            }
            Self::WritableConstructionException(value) => {
                PendingResidentMaterializationFlight::WritableConstructionException(
                    value.into_owner_transfer(),
                )
            }
            Self::WritableInitialization(value) => {
                PendingResidentMaterializationFlight::WritableInitialization(
                    value.into_owner_transfer(),
                )
            }
            Self::DistSpawn(value) => PendingResidentMaterializationFlight::DistSpawn(value),
            Self::LocalSpawn(value) => PendingResidentMaterializationFlight::LocalSpawn(
                value.into_owner_transfer(containment_forward.take(), &mut containment_inverse),
            ),
            Self::NativeSpawn(value) => {
                PendingResidentMaterializationFlight::NativeSpawn(value.into_owner_transfer())
            }
            Self::ClassicBirth(value) => {
                PendingResidentMaterializationFlight::ClassicBirth(value.into_owner_transfer())
            }
            Self::PrimitivePortConnect(value) => {
                PendingResidentMaterializationFlight::PrimitivePortConnect(
                    value.into_owner_transfer(containment_forward.take(), &mut containment_inverse),
                )
            }
            Self::ClassicDatagram(value) => {
                PendingResidentMaterializationFlight::ClassicDatagram(value.into_owner_transfer())
            }
            Self::PortHome(value) => PendingResidentMaterializationFlight::PortHome(
                value.into_owner_transfer(containment_forward.take(), &mut containment_inverse),
            ),
            Self::TracePatternSource(value) => {
                PendingResidentMaterializationFlight::TracePatternSource(value)
            }
            Self::CallTrace(value) => PendingResidentMaterializationFlight::CallTrace(value),
            Self::NameRegistry(value) => {
                PendingResidentMaterializationFlight::NameRegistry(value.into_owner_transfer())
            }
            Self::RootlessTrace(value) => {
                PendingResidentMaterializationFlight::RootlessTrace(value.into_owner_transfer())
            }
            Self::FailedNativeBuild(value) => {
                PendingResidentMaterializationFlight::FailedNativeBuild({
                    let (value, inverse, recipe_inverse) =
                        value.into_owner_transfer(recipe_forward.take(), receive);
                    recipes = recipe_inverse;
                    mailbox = inverse;
                    value
                })
            }
            Self::FiberEval(value) => PendingResidentMaterializationFlight::FiberEval({
                let (value, inverse) = value.into_owner_transfer(recipe_forward.take());
                recipes = inverse;
                value
            }),
            Self::FiberResolver(value) => {
                PendingResidentMaterializationFlight::FiberResolver(value.into_owner_transfer())
            }
            Self::FiberExit(value) => {
                PendingResidentMaterializationFlight::FiberExit(value.into_owner_transfer())
            }
            Self::FiberTimerArm(value) => {
                PendingResidentMaterializationFlight::FiberTimerArm(value.into_owner_transfer())
            }
            Self::FiberGenCall(value) => {
                PendingResidentMaterializationFlight::FiberGenCall(value.into_owner_transfer())
            }
            Self::FiberMultiCall(value) => PendingResidentMaterializationFlight::FiberMultiCall(
                value.into_owner_transfer(destination_forward.take(), &mut destination_inverse),
            ),
            Self::MailboxAwaitStart(value) => {
                PendingResidentMaterializationFlight::MailboxAwaitStart(value.into_owner_transfer())
            }
            Self::CallbackResume(future) => {
                PendingResidentMaterializationFlight::CallbackResume(future)
            }
            Self::Send(value) => {
                let (value, inverse) = value.into_owner_transfer(
                    containment_forward.take(),
                    &mut containment_inverse,
                    destination_forward.take(),
                    &mut destination_inverse,
                    receive,
                );
                mailbox = inverse;
                PendingResidentMaterializationFlight::Send(value)
            }
            Self::InetControl(value) => PendingResidentMaterializationFlight::InetControl(
                value.into_owner_transfer(receive),
            ),
            Self::ReceiveRemoval(value) => PendingResidentMaterializationFlight::ReceiveRemoval(
                value.into_owner_transfer(receive),
            ),
            Self::ExceptionFrom(value) => {
                PendingResidentMaterializationFlight::ExceptionFrom(value)
            }
        };
        assert!(recipe_forward.is_none());
        assert!(containment_forward.is_none());
        assert!(destination_forward.is_none());
        assert!(stateless_bif_forward.is_none());
        (
            flight,
            mailbox,
            recipes,
            containment_inverse,
            destination_inverse,
        )
    }
}

impl PendingResidentMaterializationFlight {
    fn restore(
        self,
        mut mailbox: Option<MailboxAwaitBoxInverse>,
        mut recipes: Option<dreamvm_nif::EncodeRecipeCohortInverse>,
        mut containment_inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
        mut destination_inverse: Option<dreamvm_messaging::DestCohortInverse>,
        mut stateless_bif_inverse: Option<
            dreamvm_interp::ResidentStatelessBifRequestRestoreStorage,
        >,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentMaterialization {
        let restored = match self {
            Self::Operand(value) => PendingResidentMaterialization::Operand(value),
            Self::ListDeconstruction(value) => {
                PendingResidentMaterialization::ListDeconstruction(value)
            }
            Self::TupleElement(value) => PendingResidentMaterialization::TupleElement(value),
            Self::UpdateRecord(value) => PendingResidentMaterialization::UpdateRecord(value),
            Self::PersistentTerm(value) => PendingResidentMaterialization::PersistentTerm(value),
            Self::NifInit(value) => PendingResidentMaterialization::NifInit(value),
            Self::Ets(value) => PendingResidentMaterialization::Ets(value),
            Self::SelectVal(value) => PendingResidentMaterialization::SelectVal(value),
            Self::PutRecord(value) => PendingResidentMaterialization::PutRecord(value),
            Self::ModuleInfo(value) => PendingResidentMaterialization::ModuleInfo(value),
            Self::StatelessBif(value) => PendingResidentMaterialization::StatelessBif(
                value.into_prepared_owner_restore(
                    stateless_bif_inverse
                        .take()
                        .expect("stateless BIF request restore storage matches its flight"),
                ),
            ),
            Self::SchedulerOnline(value) => {
                PendingResidentMaterialization::SchedulerOnline(value.restore())
            }
            Self::WritableConstruction(value) => {
                PendingResidentMaterialization::WritableConstruction(value.restore())
            }
            Self::WritableConstructionException(value) => {
                PendingResidentMaterialization::WritableConstructionException(value.restore())
            }
            Self::WritableInitialization(value) => {
                PendingResidentMaterialization::WritableInitialization(value.restore())
            }
            Self::DistSpawn(value) => PendingResidentMaterialization::DistSpawn(value),
            Self::LocalSpawn(value) => PendingResidentMaterialization::LocalSpawn(
                value.restore(containment_inverse.take()),
            ),
            Self::NativeSpawn(value) => {
                PendingResidentMaterialization::NativeSpawn(value.restore())
            }
            Self::ClassicBirth(value) => {
                PendingResidentMaterialization::ClassicBirth(value.restore())
            }
            Self::PrimitivePortConnect(value) => {
                PendingResidentMaterialization::PrimitivePortConnect(
                    value.restore(containment_inverse.take()),
                )
            }
            Self::ClassicDatagram(value) => {
                PendingResidentMaterialization::ClassicDatagram(value.restore())
            }
            Self::PortHome(value) => {
                PendingResidentMaterialization::PortHome(value.restore(containment_inverse.take()))
            }
            Self::TracePatternSource(value) => {
                PendingResidentMaterialization::TracePatternSource(value)
            }
            Self::CallTrace(value) => PendingResidentMaterialization::CallTrace(value),
            Self::NameRegistry(value) => {
                PendingResidentMaterialization::NameRegistry(value.restore())
            }
            Self::RootlessTrace(value) => {
                PendingResidentMaterialization::RootlessTrace(value.restore())
            }
            Self::FailedNativeBuild(value) => PendingResidentMaterialization::FailedNativeBuild(
                value.restore(mailbox.take(), recipes.take(), receive),
            ),
            Self::FiberEval(value) => {
                PendingResidentMaterialization::FiberEval(value.restore(recipes.take()))
            }
            Self::FiberResolver(value) => {
                PendingResidentMaterialization::FiberResolver(value.restore())
            }
            Self::FiberExit(value) => PendingResidentMaterialization::FiberExit(value.restore()),
            Self::FiberTimerArm(value) => {
                PendingResidentMaterialization::FiberTimerArm(value.restore())
            }
            Self::FiberGenCall(value) => {
                PendingResidentMaterialization::FiberGenCall(value.restore())
            }
            Self::FiberMultiCall(value) => PendingResidentMaterialization::FiberMultiCall(
                value.restore(destination_inverse.take()),
            ),
            Self::MailboxAwaitStart(value) => {
                PendingResidentMaterialization::MailboxAwaitStart(value.restore())
            }
            Self::CallbackResume(future) => PendingResidentMaterialization::CallbackResume(future),
            Self::Send(value) => PendingResidentMaterialization::Send(value.restore(
                mailbox.take(),
                containment_inverse.take(),
                destination_inverse.take(),
                receive,
            )),
            Self::InetControl(value) => {
                PendingResidentMaterialization::InetControl(value.restore(receive))
            }
            Self::ReceiveRemoval(value) => {
                PendingResidentMaterialization::ReceiveRemoval(value.restore(receive))
            }
            Self::ExceptionFrom(value) => PendingResidentMaterialization::ExceptionFrom(value),
        };
        assert!(mailbox.is_none());
        assert!(recipes.is_none());
        assert!(containment_inverse.is_none());
        assert!(destination_inverse.is_none());
        assert!(stateless_bif_inverse.is_none());
        restored
    }
}

impl PendingResidentMaterializationFlight {
    fn prepare_stateless_bif_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<dreamvm_interp::ResidentStatelessBifRequestRestoreStorage>, TaskHolderRefusal>
    {
        match self {
            Self::StatelessBif(request) => {
                request.validate_owner_restore(scope, lease)?;
                request
                    .prepare_owner_restore_storage(scope, lease)
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    fn prepare_mailbox_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        match self {
            Self::Send(value) => value.prepare_owner_restore_storage(),
            Self::FailedNativeBuild(value) => value.prepare_owner_restore_storage(),
            _ => Ok(None),
        }
    }
}
pub(crate) struct ResidentMaterializationSeatFlight(
    Vec<Option<PendingResidentMaterializationFlight>>,
);
pub(crate) struct ResidentMaterializationSeatForward {
    inverse_receives: Vec<ReceiveRemovalCustodyInverse>,
    forward_destinations: Vec<Option<dreamvm_messaging::DestCohortForward>>,
    inverse_destinations: Vec<Option<dreamvm_messaging::DestCohortInverse>>,
    forward_containments: Vec<Option<crate::process_kernel::MaterializationContainmentForward>>,
    inverse_containments: Vec<Option<crate::process_kernel::MaterializationContainmentInverse>>,
    forward_recipes: Vec<Option<dreamvm_nif::EncodeRecipeCohortForward>>,
    values: Vec<Option<PendingResidentMaterializationFlight>>,
    inverse_boxes: Vec<Option<MailboxAwaitBoxInverse>>,
    inverse_recipes: Vec<Option<dreamvm_nif::EncodeRecipeCohortInverse>>,
    stateless_bif: Option<dreamvm_interp::ResidentStatelessBifRequestTransferStorage>,
}
pub(crate) struct ResidentMaterializationSeatInverse {
    inverse_receives: Vec<ReceiveRemovalCustodyInverse>,
    inverse_destinations: Vec<Option<dreamvm_messaging::DestCohortInverse>>,
    inverse_containments: Vec<Option<crate::process_kernel::MaterializationContainmentInverse>>,
    values: Vec<Option<PendingResidentMaterialization>>,
    inverse_boxes: Vec<Option<MailboxAwaitBoxInverse>>,
    inverse_recipes: Vec<Option<dreamvm_nif::EncodeRecipeCohortInverse>>,
    stateless_bif: Option<dreamvm_interp::ResidentStatelessBifRequestRestoreStorage>,
}
impl ResidentMaterializationSeat {
    pub(crate) fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ResidentMaterializationSeatForward, TaskHolderRefusal> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.0.capacity())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        assert!(self.0.len() <= 1, "materialization seat holds one purpose");
        let stateless_bif = match self.0.first().and_then(Option::as_ref) {
            Some(PendingResidentMaterialization::StatelessBif(request)) => {
                Some(request.prepare_owner_transfer_storage(scope, lease)?)
            }
            _ => None,
        };
        let mut inverse_boxes = Vec::new();
        inverse_boxes
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        let mut forward_recipes = Vec::new();
        forward_recipes
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            forward_recipes.push(
                value
                    .as_ref()
                    .map(PendingResidentMaterialization::prepare_recipe_forward)
                    .transpose()?
                    .flatten(),
            );
        }
        let mut inverse_recipes = Vec::new();
        inverse_recipes
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        let mut forward_containments = Vec::new();
        forward_containments
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        let mut inverse_containments = Vec::new();
        inverse_containments
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            forward_containments.push(
                value
                    .as_ref()
                    .map(|value| value.prepare_containment_forward(scope, lease))
                    .transpose()?
                    .flatten(),
            );
        }
        let mut forward_destinations = Vec::new();
        forward_destinations
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        let mut inverse_destinations = Vec::new();
        inverse_destinations
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            forward_destinations.push(
                value
                    .as_ref()
                    .map(PendingResidentMaterialization::prepare_destination_forward)
                    .transpose()?
                    .flatten(),
            );
        }
        let mut inverse_receives = Vec::new();
        inverse_receives
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        Ok(ResidentMaterializationSeatForward {
            inverse_receives,
            forward_destinations,
            inverse_destinations,
            forward_containments,
            inverse_containments,
            forward_recipes,
            inverse_recipes,
            values,
            inverse_boxes,
            stateless_bif,
        })
    }
    pub(crate) fn into_prepared_owner_transfer(
        self,
        storage: ResidentMaterializationSeatForward,
    ) -> (
        ResidentMaterializationSeatFlight,
        ResidentMaterializationSeatInverse,
    ) {
        let Self(mut original) = self;
        let ResidentMaterializationSeatForward {
            mut inverse_receives,
            forward_destinations,
            mut inverse_destinations,
            forward_containments,
            mut inverse_containments,
            mut values,
            mut inverse_boxes,
            forward_recipes,
            mut inverse_recipes,
            mut stateless_bif,
        } = storage;
        assert!(values.is_empty() && inverse_boxes.is_empty());
        assert!(values.capacity() >= original.len() && inverse_boxes.capacity() >= original.len());
        assert!(
            original.len() <= 1,
            "materialization seat holds one purpose"
        );
        assert_eq!(forward_recipes.len(), original.len());
        assert_eq!(forward_containments.len(), original.len());
        assert_eq!(forward_destinations.len(), original.len());
        assert!(
            inverse_destinations.is_empty() && inverse_destinations.capacity() >= original.len()
        );
        assert!(
            inverse_containments.is_empty() && inverse_containments.capacity() >= original.len()
        );
        assert!(inverse_recipes.is_empty() && inverse_recipes.capacity() >= original.len());
        let mut inverse_stateless_bif = None;
        for (((value, forward), containment), destinations) in original
            .drain(..)
            .zip(forward_recipes)
            .zip(forward_containments)
            .zip(forward_destinations)
        {
            let mut receive = ReceiveRemovalCustodyInverse::default();
            let stateless_bif_forward = stateless_bif.take();
            let (value, inverse, recipe_inverse, containment_inverse, destination_inverse) =
                match value {
                    Some(value) => {
                        let (
                            value,
                            inverse,
                            recipe_inverse,
                            containment_inverse,
                            destination_inverse,
                        ) = value.into_owner_transfer(
                            forward,
                            containment,
                            destinations,
                            stateless_bif_forward,
                            &mut inverse_stateless_bif,
                            &mut receive,
                        );
                        (
                            Some(value),
                            inverse,
                            recipe_inverse,
                            containment_inverse,
                            destination_inverse,
                        )
                    }
                    None => {
                        assert!(
                            forward.is_none() && containment.is_none() && destinations.is_none()
                        );
                        assert!(stateless_bif_forward.is_none());
                        (None, None, None, None, None)
                    }
                };
            values.push(value);
            inverse_boxes.push(inverse);
            inverse_recipes.push(recipe_inverse);
            inverse_containments.push(containment_inverse);
            inverse_destinations.push(destination_inverse);
            inverse_receives.push(receive);
        }
        assert!(stateless_bif.is_none());
        (
            ResidentMaterializationSeatFlight(values),
            ResidentMaterializationSeatInverse {
                inverse_receives,
                inverse_destinations,
                inverse_containments,
                values: original,
                inverse_boxes,
                inverse_recipes,
                stateless_bif: inverse_stateless_bif,
            },
        )
    }
}
impl ResidentMaterializationSeatFlight {
    pub(crate) fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ResidentMaterializationSeatInverse, TaskHolderRefusal> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.0.capacity())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        assert!(self.0.len() <= 1, "materialization seat holds one purpose");
        let stateless_bif = match self.0.first().and_then(Option::as_ref) {
            Some(value @ PendingResidentMaterializationFlight::StatelessBif(_)) => {
                value.prepare_stateless_bif_owner_restore_storage(scope, lease)?
            }
            _ => None,
        };
        let mut inverse_boxes = Vec::new();
        inverse_boxes
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            let inverse = value
                .as_ref()
                .map(PendingResidentMaterializationFlight::prepare_mailbox_owner_restore_storage)
                .transpose()?
                .flatten();
            inverse_boxes.push(inverse);
        }
        let mut inverse_recipes = Vec::new();
        inverse_recipes
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            inverse_recipes.push(
                value
                    .as_ref()
                    .map(PendingResidentMaterializationFlight::prepare_recipe_inverse)
                    .transpose()?
                    .flatten(),
            );
        }
        let mut inverse_containments = Vec::new();
        inverse_containments
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            inverse_containments.push(
                value
                    .as_ref()
                    .map(|value| value.prepare_containment_inverse(scope, lease))
                    .transpose()?
                    .flatten(),
            );
        }
        let mut inverse_destinations = Vec::new();
        inverse_destinations
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            inverse_destinations.push(
                value
                    .as_ref()
                    .map(PendingResidentMaterializationFlight::prepare_destination_inverse)
                    .transpose()?
                    .flatten(),
            );
        }
        let mut inverse_receives = Vec::new();
        inverse_receives
            .try_reserve_exact(self.0.len())
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        for value in &self.0 {
            inverse_receives.push(
                value
                    .as_ref()
                    .map(PendingResidentMaterializationFlight::prepare_receive_inverse)
                    .transpose()?
                    .unwrap_or_default(),
            );
        }
        Ok(ResidentMaterializationSeatInverse {
            inverse_receives,
            inverse_destinations,
            inverse_containments,
            inverse_recipes,
            values,
            inverse_boxes,
            stateless_bif,
        })
    }
    pub(crate) fn into_prepared_owner_restore(
        self,
        storage: ResidentMaterializationSeatInverse,
    ) -> ResidentMaterializationSeat {
        let ResidentMaterializationSeatInverse {
            inverse_receives,
            inverse_destinations,
            inverse_containments,
            mut values,
            inverse_boxes,
            inverse_recipes,
            mut stateless_bif,
        } = storage;
        assert!(values.is_empty());
        assert!(self.0.len() <= 1, "materialization seat holds one purpose");
        assert!(values.capacity() >= self.0.len());
        assert_eq!(inverse_boxes.len(), self.0.len());
        assert_eq!(inverse_recipes.len(), self.0.len());
        assert_eq!(inverse_containments.len(), self.0.len());
        assert_eq!(inverse_destinations.len(), self.0.len());
        assert_eq!(inverse_receives.len(), self.0.len());
        for (((((value, inverse), recipes), containment), destinations), mut receive) in self
            .0
            .into_iter()
            .zip(inverse_boxes)
            .zip(inverse_recipes)
            .zip(inverse_containments)
            .zip(inverse_destinations)
            .zip(inverse_receives)
        {
            let stateless_bif_restore = stateless_bif.take();
            let value = match value {
                Some(value) => Some(value.restore(
                    inverse,
                    recipes,
                    containment,
                    destinations,
                    stateless_bif_restore,
                    &mut receive,
                )),
                None => {
                    assert!(
                        inverse.is_none()
                            && recipes.is_none()
                            && containment.is_none()
                            && destinations.is_none()
                            && stateless_bif_restore.is_none()
                    );
                    None
                }
            };
            values.push(value);
        }
        assert!(stateless_bif.is_none());
        ResidentMaterializationSeat(values)
    }
}

// Complete task custody. Original ResidentBody inventory remains Store-owned.
type TaskWorkspaceTransfer = dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer;
type TaskWorkspaceForward = dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerTransferStorage;
type TaskWorkspaceInverse = dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerRestoreStorage;
type TaskTransferRefusal = dreamvm_interp::ProcessImplOwnerRestoreRejection;
type TaskHolderRefusal = dreamvm_term::RegionSetSemanticWorkspaceTransferRejection;

pub(crate) struct TaskOwnerMetadata {
    pid: Pid,
    module: Arc<ActivatedExecutionModule>,
    profile_runnable: bool,
    reduction_accounting: crate::run_loop::SlotReductionAccounting,
    pending_schedule_in: Option<dreamvm_process::DirectoryGeneration>,
    terminal_cleanup: bool,
    pending_post_dispatch_gc: Option<crate::run_loop::GcRetrySeatFlight>,
    pending_hibernate_collection: Option<dreamvm_interp::HibernateContinuation>,
    on_load_destination: Option<OnLoadCoordinatorDestination>,
    pending_resident_materialization: ResidentMaterializationSeatFlight,
    pending_selected_dist_spawn: Option<dreamvm_process::SelectedDistSpawnTicket>,
    pending_fiber_relationship: Option<PendingResidentFiberRelationship>,
    pending_fiber_receive: Option<PendingResidentFiberReceiveFlight>,
    pending_mailbox_await_trace: Option<PendingResidentReceiveTrace>,
    pending_native_execution: Option<Box<dyn crate::SelectedNativeContinuation>>,
    parked_native_callers: Vec<crate::selected_native_execution::NativeExternalCallerControl>,
}

pub(crate) struct TaskOwnerTransfer {
    interp: dreamvm_interp::ProcessImplOwnerTransfer,
    metadata: TaskOwnerMetadata,
    workspace: Option<TaskWorkspaceTransfer>,
}

pub(crate) struct TaskOwnerTransferStorage {
    gc: Option<crate::run_loop::GcRetrySeatForward>,
    materialization: ResidentMaterializationSeatForward,
    interp: dreamvm_interp::ProcessImplOwnerTransferStorage,
    workspace: Option<(TaskWorkspaceForward, TaskWorkspaceInverse)>,
}

pub(crate) struct TaskOwnerRollbackStorage {
    receive: ReceiveRemovalCustodyInverse,
    gc: Option<crate::run_loop::GcRetrySeatInverse>,
    terminal_cleanup: Option<crate::process_kernel::TaskTerminalCleanupSpare>,
    materialization: ResidentMaterializationSeatInverse,
    interp: dreamvm_interp::ProcessImplOwnerRollbackStorage,
    workspace: Option<(
        Box<[PreparedLexicalSemanticWorkspace; 1]>,
        TaskWorkspaceInverse,
    )>,
}

fn prepare_task_workspace_box()
-> Result<Box<[PreparedLexicalSemanticWorkspace; 1]>, TaskHolderRefusal> {
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(1)
        .map_err(|_| TaskHolderRefusal::Allocation)?;
    if storage.capacity() != 1 {
        return Err(TaskHolderRefusal::Allocation);
    }
    storage.push(PreparedLexicalSemanticWorkspace::new());
    storage
        .into_boxed_slice()
        .try_into()
        .map_err(|_| TaskHolderRefusal::Allocation)
}

fn restore_task_workspace(
    workspace: Option<TaskWorkspaceTransfer>,
    storage: Option<(
        Box<[PreparedLexicalSemanticWorkspace; 1]>,
        TaskWorkspaceInverse,
    )>,
) -> Option<Box<[PreparedLexicalSemanticWorkspace; 1]>> {
    match (workspace, storage) {
        (None, None) => None,
        (Some(workspace), Some((mut boxed, inverse))) => {
            assert!(boxed[0].is_clear());
            boxed[0] = workspace.into_prepared_owner_restore(inverse);
            Some(boxed)
        }
        _ => panic!("task workspace custody and original inverse shape must match"),
    }
}

impl Task {
    pub(crate) fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<TaskOwnerTransferStorage, TaskHolderRefusal> {
        assert!(
            self.process_apply_parent.is_none(),
            "native apply custody stays in its original resident"
        );
        let interp = self.interp.prepare_owner_transfer_storage(scope, lease)?;
        let workspace = self
            .lexical_semantic_workspace
            .as_ref()
            .map(|workspace| {
                let forward = scope.prepare_lexical_semantic_workspace_owner_transfer_storage(
                    lease,
                    &workspace[0],
                )?;
                let inverse = scope.prepare_lexical_semantic_workspace_owner_rollback_storage(
                    lease,
                    &workspace[0],
                )?;
                Ok::<_, TaskHolderRefusal>((forward, inverse))
            })
            .transpose()?;
        let materialization = self
            .pending_resident_materialization
            .prepare_owner_transfer_storage(scope, lease)?;
        let gc = self
            .pending_post_dispatch_gc
            .as_ref()
            .map(|original| crate::run_loop::GcRetrySeatForward::prepare(original, scope, lease))
            .transpose()?;
        Ok(TaskOwnerTransferStorage {
            gc,
            interp,
            workspace,
            materialization,
        })
    }

    pub(crate) fn into_prepared_owner_transfer(
        self,
        storage: TaskOwnerTransferStorage,
    ) -> (TaskOwnerTransfer, TaskOwnerRollbackStorage) {
        assert!(
            self.process_apply_parent.is_none(),
            "only a transferable ordinary Task enters the owner flight"
        );
        let Self {
            interp,
            lexical_semantic_workspace,
            pid,
            module,
            profile_runnable,
            reduction_accounting,
            pending_schedule_in,
            terminal_cleanup,
            pending_post_dispatch_gc,
            pending_hibernate_collection,
            on_load_destination,
            pending_resident_materialization,
            pending_selected_dist_spawn,
            pending_fiber_relationship,
            pending_fiber_receive,
            pending_mailbox_await_trace,
            pending_native_execution,
            parked_native_callers,
            process_apply_parent: _,
        } = self;
        let (interp, inverse_interp) = interp.into_prepared_owner_transfer(storage.interp);
        let (workspace, inverse_workspace) = match (lexical_semantic_workspace, storage.workspace) {
            (None, None) => (None, None),
            (Some(mut original_box), Some((forward, inverse))) => {
                let original = std::mem::replace(
                    &mut original_box[0],
                    PreparedLexicalSemanticWorkspace::new(),
                );
                (
                    Some(original.into_prepared_owner_transfer(forward)),
                    Some((original_box, inverse)),
                )
            }
            _ => panic!("task workspace and source preadmission shape must match"),
        };
        let (pending_resident_materialization, materialization) =
            pending_resident_materialization.into_prepared_owner_transfer(storage.materialization);
        let (pending_post_dispatch_gc, gc) = match (pending_post_dispatch_gc, storage.gc) {
            (Some(original), Some(forward)) => {
                let (flight, inverse) = forward.withdraw(original);
                (Some(flight), Some(inverse))
            }
            (None, None) => (None, None),
            _ => panic!("task GC purpose and preadmission must match"),
        };
        let mut receive = ReceiveRemovalCustodyInverse::default();
        let pending_fiber_receive =
            pending_fiber_receive.map(|original| original.into_owner_transfer(&mut receive));
        let metadata = TaskOwnerMetadata {
            pid,
            module,
            profile_runnable,
            reduction_accounting,
            pending_schedule_in,
            terminal_cleanup: terminal_cleanup.is_some(),
            pending_post_dispatch_gc,
            pending_hibernate_collection,
            on_load_destination,
            pending_resident_materialization,
            pending_selected_dist_spawn,
            pending_fiber_relationship,
            pending_fiber_receive,
            pending_mailbox_await_trace,
            pending_native_execution,
            parked_native_callers,
        };
        (
            TaskOwnerTransfer {
                interp,
                metadata,
                workspace,
            },
            TaskOwnerRollbackStorage {
                receive,
                gc,
                terminal_cleanup,
                materialization,
                interp: inverse_interp,
                workspace: inverse_workspace,
            },
        )
    }
}

impl TaskOwnerMetadata {
    fn restore(
        self,
        interp: ProcessImpl,
        lexical_semantic_workspace: Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>,
        materialization: ResidentMaterializationSeatInverse,
        terminal_cleanup: Option<crate::process_kernel::TaskTerminalCleanupSpare>,
        gc: Option<crate::run_loop::GcRetrySeatInverse>,
        mut receive: ReceiveRemovalCustodyInverse,
    ) -> Task {
        let Self {
            pid,
            module,
            profile_runnable,
            reduction_accounting,
            pending_schedule_in,
            terminal_cleanup: cleanup_present,
            pending_post_dispatch_gc,
            pending_hibernate_collection,
            on_load_destination,
            pending_resident_materialization,
            pending_selected_dist_spawn,
            pending_fiber_relationship,
            pending_fiber_receive,
            pending_mailbox_await_trace,
            pending_native_execution,
            parked_native_callers,
        } = self;
        let pending_resident_materialization =
            pending_resident_materialization.into_prepared_owner_restore(materialization);
        assert_eq!(cleanup_present, terminal_cleanup.is_some());
        let pending_post_dispatch_gc = match (pending_post_dispatch_gc, gc) {
            (Some(flight), Some(inverse)) => Some(flight.restore(inverse)),
            (None, None) => None,
            _ => panic!("task GC purpose and restore storage must match"),
        };
        let pending_fiber_receive =
            pending_fiber_receive.map(|flight| flight.restore(&mut receive));
        Task {
            process_apply_parent: None,
            interp,
            lexical_semantic_workspace,
            pid,
            module,
            profile_runnable,
            reduction_accounting,
            pending_schedule_in,
            terminal_cleanup,
            pending_post_dispatch_gc,
            pending_hibernate_collection,
            on_load_destination,
            pending_resident_materialization,
            pending_selected_dist_spawn,
            pending_fiber_relationship,
            pending_fiber_receive,
            pending_mailbox_await_trace,
            pending_native_execution,
            parked_native_callers,
        }
    }
}

impl TaskOwnerTransfer {
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn restore_owner_transfer(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
    ) -> Result<
        Task,
        (
            TaskTransferRefusal,
            Self,
            dreamvm_gc::ProcessHeapOwnerInstallReceipt,
        ),
    > {
        if let Err(refusal) = receipt.validate(scope, lease) {
            return Err((TaskTransferRefusal::Heap(refusal), self, receipt));
        }
        let workspace_storage = match self
            .workspace
            .as_ref()
            .map(|workspace| {
                let inverse = scope
                    .prepare_lexical_semantic_workspace_owner_restore_storage(lease, workspace)?;
                let boxed = prepare_task_workspace_box()?;
                Ok::<_, TaskHolderRefusal>((boxed, inverse))
            })
            .transpose()
        {
            Ok(storage) => storage,
            Err(refusal) => return Err((TaskTransferRefusal::Holder(refusal), self, receipt)),
        };
        let materialization = match self
            .metadata
            .pending_resident_materialization
            .prepare_owner_restore_storage(scope, lease)
        {
            Ok(storage) => storage,
            Err(refusal) => return Err((TaskTransferRefusal::Holder(refusal), self, receipt)),
        };
        let gc = match self
            .metadata
            .pending_post_dispatch_gc
            .as_ref()
            .map(|flight| flight.prepare_restore(scope, lease))
            .transpose()
        {
            Ok(storage) => storage,
            Err(refusal) => return Err((TaskTransferRefusal::Holder(refusal), self, receipt)),
        };
        let receive = match self
            .metadata
            .pending_fiber_receive
            .as_ref()
            .map(PendingResidentFiberReceiveFlight::prepare_receive_inverse)
            .transpose()
        {
            Ok(storage) => storage.unwrap_or_default(),
            Err(refusal) => return Err((TaskTransferRefusal::Holder(refusal), self, receipt)),
        };
        let terminal_cleanup = if self.metadata.terminal_cleanup {
            match crate::process_kernel::TaskTerminalCleanupSpare::try_new() {
                Ok(spare) => Some(spare),
                Err(_) => {
                    return Err((
                        TaskTransferRefusal::Holder(TaskHolderRefusal::Allocation),
                        self,
                        receipt,
                    ));
                }
            }
        } else {
            None
        };
        let Self {
            interp,
            metadata,
            workspace,
        } = self;
        match interp.restore_owner_transfer(scope, lease, receipt) {
            Ok(interp) => Ok(metadata.restore(
                interp,
                restore_task_workspace(workspace, workspace_storage),
                materialization,
                terminal_cleanup,
                gc,
                receive,
            )),
            Err((refusal, interp, receipt)) => Err((
                refusal,
                Self {
                    interp,
                    metadata,
                    workspace,
                },
                receipt,
            )),
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn restore_owner_transfer_to_source(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
        storage: TaskOwnerRollbackStorage,
    ) -> Result<
        Task,
        (
            TaskTransferRefusal,
            Self,
            dreamvm_gc::ProcessHeapOwnerInstallReceipt,
            TaskOwnerRollbackStorage,
        ),
    > {
        if let Err(refusal) = receipt.validate(scope, lease) {
            return Err((TaskTransferRefusal::Heap(refusal), self, receipt, storage));
        }
        if let Some(workspace) = self.workspace.as_ref()
            && let Err(refusal) =
                scope.validate_lexical_semantic_workspace_owner_restore(lease, workspace)
        {
            return Err((TaskTransferRefusal::Holder(refusal), self, receipt, storage));
        }
        if let Some(flight) = self.metadata.pending_post_dispatch_gc.as_ref()
            && let Err(refusal) = flight.validate_restore(scope, lease)
        {
            return Err((TaskTransferRefusal::Holder(refusal), self, receipt, storage));
        }
        if let Err(refusal) = self
            .metadata
            .pending_resident_materialization
            .validate_containment_restore(scope, lease)
        {
            return Err((TaskTransferRefusal::Holder(refusal), self, receipt, storage));
        }
        if let Err(refusal) = self
            .metadata
            .pending_resident_materialization
            .validate_stateless_bif_owner_restore(scope, lease)
        {
            return Err((TaskTransferRefusal::Holder(refusal), self, receipt, storage));
        }
        let Self {
            interp,
            metadata,
            workspace,
        } = self;
        let TaskOwnerRollbackStorage {
            receive,
            gc,
            interp: inverse_interp,
            workspace: inverse_workspace,
            materialization,
            terminal_cleanup,
        } = storage;
        match interp.restore_owner_transfer_to_source(scope, lease, receipt, inverse_interp) {
            Ok(interp) => Ok(metadata.restore(
                interp,
                restore_task_workspace(workspace, inverse_workspace),
                materialization,
                terminal_cleanup,
                gc,
                receive,
            )),
            Err((refusal, interp, receipt, inverse_interp)) => Err((
                refusal,
                Self {
                    interp,
                    metadata,
                    workspace,
                },
                receipt,
                TaskOwnerRollbackStorage {
                    receive,
                    gc,
                    terminal_cleanup,
                    materialization,
                    interp: inverse_interp,
                    workspace: inverse_workspace,
                },
            )),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "spawn phases preserve original birth and trace custody without new allocation"
)]
pub(crate) enum PendingResidentLocalSpawnPhaseFlight {
    QuotaRefused,
    LifecycleAdmission {
        home: usize,
    },
    Enqueue {
        source: crate::spawn_child::SelectedBeamBirthSource,
        route: crate::spawn_child::SelectedBeamBirthRoute,
    },
    AwaitTarget(tokio::sync::oneshot::Receiver<crate::spawn_child::SelectedBeamBirthReply>),
    Accepted(crate::spawn_child::SelectedBeamBirthReceipt),
    Refused(crate::spawn_child::SelectedBeamBirthSource),
    Published {
        receipt: crate::spawn_child::SelectedBeamBirthReceipt,
        traces: Option<crate::process_kernel::PendingSelectedRootlessTraceFlight>,
    },
    Revoked {
        receipt: Option<crate::spawn_child::SelectedBeamBirthReceipt>,
        sources: crate::process_kernel::PendingSelectedRevokedSpawnFlight,
    },
    CompletedRefusal(crate::spawn_child::SelectedBeamBirthSource),
    Ready,
}
impl PendingResidentLocalSpawnPhase {
    fn into_owner_transfer(
        self,
        containment_forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        containment_inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentLocalSpawnPhaseFlight {
        match self {
            Self::QuotaRefused => PendingResidentLocalSpawnPhaseFlight::QuotaRefused,
            Self::LifecycleAdmission { home } => {
                PendingResidentLocalSpawnPhaseFlight::LifecycleAdmission { home }
            }
            Self::Enqueue { source, route } => {
                PendingResidentLocalSpawnPhaseFlight::Enqueue { source, route }
            }
            Self::AwaitTarget(value) => PendingResidentLocalSpawnPhaseFlight::AwaitTarget(value),
            Self::Accepted(value) => PendingResidentLocalSpawnPhaseFlight::Accepted(value),
            Self::Refused(value) => PendingResidentLocalSpawnPhaseFlight::Refused(value),
            Self::Published { receipt, traces } => {
                PendingResidentLocalSpawnPhaseFlight::Published {
                    receipt,
                    traces: traces.map(
                        crate::process_kernel::PendingSelectedRootlessTrace::into_owner_transfer,
                    ),
                }
            }
            Self::Revoked { receipt, sources } => PendingResidentLocalSpawnPhaseFlight::Revoked {
                receipt,
                sources: sources.into_owner_transfer(containment_forward, containment_inverse),
            },
            Self::CompletedRefusal(value) => {
                PendingResidentLocalSpawnPhaseFlight::CompletedRefusal(value)
            }
            Self::Ready => PendingResidentLocalSpawnPhaseFlight::Ready,
        }
    }
}
impl PendingResidentLocalSpawnPhaseFlight {
    fn restore(
        self,
        containment_inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentLocalSpawnPhase {
        match self {
            Self::QuotaRefused => PendingResidentLocalSpawnPhase::QuotaRefused,
            Self::LifecycleAdmission { home } => {
                PendingResidentLocalSpawnPhase::LifecycleAdmission { home }
            }
            Self::Enqueue { source, route } => {
                PendingResidentLocalSpawnPhase::Enqueue { source, route }
            }
            Self::AwaitTarget(value) => PendingResidentLocalSpawnPhase::AwaitTarget(value),
            Self::Accepted(value) => PendingResidentLocalSpawnPhase::Accepted(value),
            Self::Refused(value) => PendingResidentLocalSpawnPhase::Refused(value),
            Self::Published { receipt, traces } => PendingResidentLocalSpawnPhase::Published {
                receipt,
                traces: traces
                    .map(crate::process_kernel::PendingSelectedRootlessTraceFlight::restore),
            },
            Self::Revoked { receipt, sources } => PendingResidentLocalSpawnPhase::Revoked {
                receipt,
                sources: sources.restore(containment_inverse),
            },
            Self::CompletedRefusal(value) => {
                PendingResidentLocalSpawnPhase::CompletedRefusal(value)
            }
            Self::Ready => PendingResidentLocalSpawnPhase::Ready,
        }
    }
}

pub(crate) enum TaskOwnerTransferRootPlan {
    Running {
        x_extent: usize,
        y_extent: usize,
        plan: crate::root_inventory::RootCountPlan,
    },
    Hibernate {
        continuation: dreamvm_interp::HibernateContinuation,
        plan: crate::root_inventory::RootCountPlan,
    },
}

impl Task {
    /// Reuse the original stopped task's existing collection lifecycle contract.
    /// This selects counts only; the Store still supplies the original resident
    /// inventory and heap admission proof before withdrawing either owner.
    pub(crate) fn owner_transfer_root_plan(
        &self,
        process: &dreamvm_process::Process,
    ) -> TaskOwnerTransferRootPlan {
        if let Some(continuation) = self.pending_hibernate_collection {
            return TaskOwnerTransferRootPlan::Hibernate {
                continuation,
                plan: crate::root_inventory::RootCountPlan::hibernate(
                    process,
                    &self.interp,
                    continuation,
                    self.parked_apply_task(),
                ),
            };
        }
        let saved = self
            .pending_post_dispatch_gc
            .as_ref()
            .and_then(|seat| seat[0].as_ref())
            .and_then(crate::run_loop::PendingGc::post_dispatch)
            .and_then(|pending| pending.state.as_ref());
        let (x_extent, y_extent) = match saved {
            Some(crate::run_loop::PendingPostDispatchGcState::BeforeCollection {
                x_extent,
                y_extent,
                ..
            }) => (*x_extent, *y_extent),
            None => self.interp.suspended_execution_root_extents(),
        };
        TaskOwnerTransferRootPlan::Running {
            x_extent,
            y_extent,
            plan: crate::root_inventory::RootCountPlan::running(
                process,
                &self.interp,
                x_extent,
                y_extent,
                self.parked_apply_task(),
            ),
        }
    }
}

pub(crate) struct PendingResidentClassicBirthFlight {
    trace: Option<crate::process_kernel::PendingSelectedRootlessTraceFlight>,
    request: Option<dreamvm_interp::ResidentPortSettlementRequestTransfer>,
    phase: PendingResidentClassicBirthPhase,
}
impl PendingResidentClassicBirth {
    pub(crate) fn into_owner_transfer(self) -> PendingResidentClassicBirthFlight {
        let Self {
            trace,
            request,
            phase,
        } = self;
        let request =
            request.map(dreamvm_interp::ResidentPortSettlementRequest::into_owner_transfer);
        let trace =
            trace.map(crate::process_kernel::PendingSelectedRootlessTrace::into_owner_transfer);
        PendingResidentClassicBirthFlight {
            trace,
            request,
            phase,
        }
    }
}
impl PendingResidentClassicBirthFlight {
    pub(crate) fn restore(self) -> PendingResidentClassicBirth {
        let Self {
            trace,
            request,
            phase,
        } = self;
        let request = request.map(dreamvm_interp::ResidentPortSettlementRequestTransfer::restore);
        let trace = trace.map(crate::process_kernel::PendingSelectedRootlessTraceFlight::restore);
        PendingResidentClassicBirth {
            trace,
            request,
            phase,
        }
    }
}

/// Original cold mailbox terminal allocation, retaining one complete value.
pub(crate) struct PendingResidentMailboxAwaitStartBox(Box<[PendingResidentMailboxAwaitStart; 1]>);
impl PendingResidentMailboxAwaitStartBox {
    fn new(value: PendingResidentMailboxAwaitStart) -> Self {
        Self(Box::new([value]))
    }
    fn into_owner_transfer(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingResidentMailboxAwaitStartFlight,
        MailboxAwaitBoxInverse,
    ) {
        let boxed: Box<[PendingResidentMailboxAwaitStart]> = self.0;
        let mut original = boxed.into_vec();
        assert_eq!(original.capacity(), 1);
        let source = original.pop().expect("original mailbox terminal singleton");
        (
            source.into_owner_transfer(receive),
            MailboxAwaitBoxInverse(original),
        )
    }
}
impl std::ops::Deref for PendingResidentMailboxAwaitStartBox {
    type Target = PendingResidentMailboxAwaitStart;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}
impl std::ops::DerefMut for PendingResidentMailboxAwaitStartBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}
struct MailboxAwaitBoxInverse(Vec<PendingResidentMailboxAwaitStart>);
impl MailboxAwaitBoxInverse {
    fn try_new() -> Result<Self, TaskHolderRefusal> {
        let mut original = Vec::new();
        original
            .try_reserve_exact(1)
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        if original.capacity() != 1 {
            return Err(TaskHolderRefusal::Allocation);
        }
        Ok(Self(original))
    }
    fn restore(
        self,
        source: PendingResidentMailboxAwaitStartFlight,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentMailboxAwaitStartBox {
        let Self(mut original) = self;
        assert!(original.is_empty());
        assert_eq!(original.capacity(), 1);
        original.push(source.restore(receive));
        let singleton = match original.into_boxed_slice().try_into() {
            Ok(singleton) => singleton,
            Err(_) => panic!("one restored original mailbox terminal"),
        };
        PendingResidentMailboxAwaitStartBox(singleton)
    }
}
pub(crate) struct PendingResidentMailboxAwaitStartFlight {
    call: Option<PendingResidentMailboxAwaitCallFlight>,
    admission: Option<dreamvm_process::SelectedMailboxAwaitAdmissionTransfer>,
    alias: Option<dreamvm_process::SelectedProcessAliasReservation>,
    monitor: PendingResidentMailboxAwaitMonitor,
    target: Pid,
    reply_alias: dreamvm_term::Ref,
    monitor_ref: dreamvm_term::Ref,
    timeout_ref: Option<dreamvm_term::Ref>,
    timeout_deadline: Option<u64>,
    generation: Option<core::num::NonZeroU64>,
}
impl PendingResidentMailboxAwaitStart {
    fn into_owner_transfer(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentMailboxAwaitStartFlight {
        let Self {
            call,
            admission,
            alias,
            monitor,
            target,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
            generation,
        } = self;
        let call = call.map(PendingResidentMailboxAwaitCall::into_owner_transfer);
        let admission = admission.map(|admission| {
            let (flight, inverse) = admission.into_owner_transfer();
            receive.await_admission = Some(inverse);
            flight
        });
        PendingResidentMailboxAwaitStartFlight {
            call,
            admission,
            alias,
            monitor,
            target,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
            generation,
        }
    }
}
impl PendingResidentMailboxAwaitStartFlight {
    fn restore(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentMailboxAwaitStart {
        let Self {
            call,
            admission,
            alias,
            monitor,
            target,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
            generation,
        } = self;
        let call = call.map(PendingResidentMailboxAwaitCallFlight::restore);
        let admission = admission.map(|flight| {
            flight.restore(
                receive
                    .await_admission
                    .take()
                    .expect("original await fresh preparation inverse"),
            )
        });
        PendingResidentMailboxAwaitStart {
            call,
            admission,
            alias,
            monitor,
            target,
            reply_alias,
            monitor_ref,
            timeout_ref,
            timeout_deadline,
            generation,
        }
    }
}
pub(crate) struct PendingResidentSendPreflightFlight {
    completion: PendingResidentSendCompletionFlight,
    destination: PendingResidentSendDestination,
    trace_target: dreamvm_process::ResidentSendTraceTarget,
    seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
    operation: dreamvm_process::ResidentSendTraceOperation,
    routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    ordinary: Vec<PendingResidentOrdinarySendTrace>,
}
impl PendingResidentSendPreflight {
    fn into_owner_transfer(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingResidentSendPreflightFlight,
        Option<MailboxAwaitBoxInverse>,
    ) {
        let Self {
            completion,
            destination,
            trace_target,
            seq_trace_receiver,
            operation,
            routes,
            ordinary,
        } = self;
        let (completion, inverse) = completion.into_owner_transfer(receive);
        (
            PendingResidentSendPreflightFlight {
                completion,
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            },
            inverse,
        )
    }
}
impl PendingResidentSendPreflightFlight {
    fn restore(
        self,
        inverse: Option<MailboxAwaitBoxInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentSendPreflight {
        let Self {
            completion,
            destination,
            trace_target,
            seq_trace_receiver,
            operation,
            routes,
            ordinary,
        } = self;
        let completion = completion.restore(inverse, receive);
        PendingResidentSendPreflight {
            completion,
            destination,
            trace_target,
            seq_trace_receiver,
            operation,
            routes,
            ordinary,
        }
    }
}
impl PendingResidentSendPreflightFlight {
    fn prepare_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        self.completion.prepare_owner_restore_storage()
    }
}
#[allow(
    clippy::large_enum_variant,
    reason = "the flight preserves each original send completion and its preadmitted storage"
)]
pub(crate) enum PendingResidentSendCompletionFlight {
    Beam(SelectedSendRequest),
    RuntimeDebugger(RuntimeDebuggerSendRequest),
    NativeFiber(PendingNativeFiberSendContinuationFlight),
    RustHost,
    RustlerNif {
        reply: PendingRustlerNifReply,
        admitted: bool,
    },
    NifInit {
        request: Option<ResidentNifInitRequest>,
        code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    },
    InetControl(PendingResidentInetControlBoxFlight),
    MailboxAwait(PendingResidentMailboxAwaitStartFlight),
}
impl PendingResidentSendCompletion {
    fn into_owner_transfer(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingResidentSendCompletionFlight,
        Option<MailboxAwaitBoxInverse>,
    ) {
        match self {
            Self::Beam(value) => {
                let inverse = None;
                (PendingResidentSendCompletionFlight::Beam(value), inverse)
            }
            Self::RuntimeDebugger(value) => {
                let inverse = None;
                (
                    PendingResidentSendCompletionFlight::RuntimeDebugger(value),
                    inverse,
                )
            }
            Self::NativeFiber(value) => {
                let inverse = None;
                (
                    PendingResidentSendCompletionFlight::NativeFiber(
                        value.into_owner_transfer(receive),
                    ),
                    inverse,
                )
            }
            Self::RustHost => {
                let inverse = None;
                (PendingResidentSendCompletionFlight::RustHost, inverse)
            }
            Self::RustlerNif { reply, admitted } => {
                let inverse = None;
                (
                    PendingResidentSendCompletionFlight::RustlerNif { reply, admitted },
                    inverse,
                )
            }
            Self::NifInit {
                request,
                code_server,
            } => {
                let inverse = None;
                (
                    PendingResidentSendCompletionFlight::NifInit {
                        request,
                        code_server,
                    },
                    inverse,
                )
            }
            Self::InetControl(value) => {
                let inverse = None;
                (
                    PendingResidentSendCompletionFlight::InetControl(
                        PendingResidentInetControlBoxFlight::from_original(value, receive),
                    ),
                    inverse,
                )
            }
            Self::MailboxAwait(value) => {
                let (value, inverse) = value.into_owner_transfer(receive);
                let inverse = Some(inverse);
                (
                    PendingResidentSendCompletionFlight::MailboxAwait(value),
                    inverse,
                )
            }
        }
    }
}
impl PendingResidentSendCompletionFlight {
    fn restore(
        self,
        inverse: Option<MailboxAwaitBoxInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentSendCompletion {
        match self {
            Self::Beam(value) => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::Beam(value)
            }
            Self::RuntimeDebugger(value) => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::RuntimeDebugger(value)
            }
            Self::NativeFiber(value) => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::NativeFiber(value.restore(receive))
            }
            Self::RustHost => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::RustHost
            }
            Self::RustlerNif { reply, admitted } => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::RustlerNif { reply, admitted }
            }
            Self::NifInit {
                request,
                code_server,
            } => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::NifInit {
                    request,
                    code_server,
                }
            }
            Self::InetControl(value) => {
                assert!(inverse.is_none());
                PendingResidentSendCompletion::InetControl(value.restore(receive))
            }
            Self::MailboxAwait(value) => {
                let value = inverse
                    .expect("original mailbox allocation inverse")
                    .restore(value, receive);
                PendingResidentSendCompletion::MailboxAwait(value)
            }
        }
    }
}
impl PendingResidentSendCompletionFlight {
    fn prepare_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        match self {
            Self::MailboxAwait(_) => MailboxAwaitBoxInverse::try_new().map(Some),
            _ => Ok(None),
        }
    }
}
#[allow(
    clippy::large_enum_variant,
    reason = "the flight moves the complete original send phase and its rollback custody"
)]
pub(crate) enum PendingResidentSendFlight {
    ClassicDatagram(crate::classic_datagram::PendingResidentClassicDatagramSend),
    BeamUnprepared {
        request: SelectedSendRequest,
    },
    BeamPreparing {
        request: SelectedSendRequest,
        destination: PendingResidentSendDestination,
        trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
        additional_trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
    },
    RuntimeDebuggerUnprepared {
        request: RuntimeDebuggerSendRequest,
    },
    RuntimeDebuggerPreparing {
        request: RuntimeDebuggerSendRequest,
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
    },
    NativeUnprepared {
        target: PendingResidentSendTarget,
        source: crate::selected_timer_arm::PendingNativeResidentSendSourceFlight,
        completion: PendingResidentSendCompletionFlight,
    },
    NativePreparing {
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
        source: crate::selected_timer_arm::PendingNativeResidentSendSourceFlight,
        completion: PendingResidentSendCompletionFlight,
    },
    SourcesPrepared {
        preflight: PendingResidentSendPreflightFlight,
        sources: dreamvm_process::ResidentSendSources,
        retirement_incident: bool,
    },
    RetiringNoProcess {
        completion: PendingNativeFiberSendContinuationFlight,
        admission: Option<crate::process_kernel::PreparedSelectedSendAdmissionFlight>,
        ordinary: PreparedResidentSendTraces,
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentSendPayload,
    },
    Retired(PendingResidentSendOutcomeFlight),
    Prepared {
        admission: Option<crate::process_kernel::PreparedSelectedSendAdmissionFlight>,
        completion: PendingResidentSendCompletionFlight,
        ordinary: PreparedResidentSendTraces,
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentSendPayload,
    },
}
impl PendingResidentSend {
    fn into_owner_transfer(
        self,
        mut containment_forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        containment_inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
        mut destination_forward: Option<dreamvm_messaging::DestCohortForward>,
        destination_inverse: &mut Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (PendingResidentSendFlight, Option<MailboxAwaitBoxInverse>) {
        match self {
            Self::ClassicDatagram(value) => {
                let inverse = None;
                (PendingResidentSendFlight::ClassicDatagram(value), inverse)
            }
            Self::BeamUnprepared { request } => {
                let inverse = None;
                (
                    PendingResidentSendFlight::BeamUnprepared { request },
                    inverse,
                )
            }
            Self::BeamPreparing {
                request,
                destination,
                trace_target,
                additional_trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            } => {
                let inverse = None;
                (
                    PendingResidentSendFlight::BeamPreparing {
                        request,
                        destination,
                        trace_target,
                        additional_trace_target,
                        seq_trace_receiver,
                        operation,
                        routes,
                        ordinary,
                    },
                    inverse,
                )
            }
            Self::RuntimeDebuggerUnprepared { request } => {
                let inverse = None;
                (
                    PendingResidentSendFlight::RuntimeDebuggerUnprepared { request },
                    inverse,
                )
            }
            Self::RuntimeDebuggerPreparing {
                request,
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            } => {
                let inverse = None;
                (
                    PendingResidentSendFlight::RuntimeDebuggerPreparing {
                        request,
                        destination,
                        trace_target,
                        seq_trace_receiver,
                        operation,
                        routes,
                        ordinary,
                    },
                    inverse,
                )
            }
            Self::NativeUnprepared {
                target,
                source,
                completion,
            } => {
                let source = source.into_owner_transfer();
                let (completion, inverse) = completion.into_owner_transfer(receive);
                (
                    PendingResidentSendFlight::NativeUnprepared {
                        target,
                        source,
                        completion,
                    },
                    inverse,
                )
            }
            Self::NativePreparing {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                source,
                completion,
            } => {
                let source = source.into_owner_transfer();
                let (completion, inverse) = completion.into_owner_transfer(receive);
                (
                    PendingResidentSendFlight::NativePreparing {
                        destination,
                        trace_target,
                        seq_trace_receiver,
                        operation,
                        routes,
                        ordinary,
                        source,
                        completion,
                    },
                    inverse,
                )
            }
            Self::SourcesPrepared {
                preflight,
                sources,
                retirement_incident,
            } => {
                let (preflight, inverse) = preflight.into_owner_transfer(receive);
                (
                    PendingResidentSendFlight::SourcesPrepared {
                        preflight,
                        sources,
                        retirement_incident,
                    },
                    inverse,
                )
            }
            Self::RetiringNoProcess {
                completion,
                admission,
                ordinary,
                seq_trace,
                payload,
            } => {
                let inverse = None;
                (
                    PendingResidentSendFlight::RetiringNoProcess {
                        completion: completion.into_owner_transfer(receive),
                        admission: admission.map(|owner| {
                            owner.into_prepared_owner_transfer(
                                containment_forward
                                    .take()
                                    .expect("preadmitted send containment"),
                                containment_inverse,
                            )
                        }),
                        ordinary,
                        seq_trace,
                        payload,
                    },
                    inverse,
                )
            }
            Self::Retired(value) => {
                let inverse = None;
                (
                    PendingResidentSendFlight::Retired(value.into_owner_transfer(
                        destination_forward.take(),
                        destination_inverse,
                        receive,
                    )),
                    inverse,
                )
            }
            Self::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            } => {
                let (completion, inverse) = completion.into_owner_transfer(receive);
                (
                    PendingResidentSendFlight::Prepared {
                        admission: admission.map(|owner| {
                            owner.into_prepared_owner_transfer(
                                containment_forward
                                    .take()
                                    .expect("preadmitted send containment"),
                                containment_inverse,
                            )
                        }),
                        completion,
                        ordinary,
                        seq_trace,
                        payload,
                    },
                    inverse,
                )
            }
        }
    }
}
impl PendingResidentSendFlight {
    fn restore(
        self,
        inverse: Option<MailboxAwaitBoxInverse>,
        mut containment_inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
        destination_inverse: Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentSend {
        match self {
            Self::ClassicDatagram(value) => {
                assert!(inverse.is_none());
                PendingResidentSend::ClassicDatagram(value)
            }
            Self::BeamUnprepared { request } => {
                assert!(inverse.is_none());
                PendingResidentSend::BeamUnprepared { request }
            }
            Self::BeamPreparing {
                request,
                destination,
                trace_target,
                additional_trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            } => {
                assert!(inverse.is_none());
                PendingResidentSend::BeamPreparing {
                    request,
                    destination,
                    trace_target,
                    additional_trace_target,
                    seq_trace_receiver,
                    operation,
                    routes,
                    ordinary,
                }
            }
            Self::RuntimeDebuggerUnprepared { request } => {
                assert!(inverse.is_none());
                PendingResidentSend::RuntimeDebuggerUnprepared { request }
            }
            Self::RuntimeDebuggerPreparing {
                request,
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
            } => {
                assert!(inverse.is_none());
                PendingResidentSend::RuntimeDebuggerPreparing {
                    request,
                    destination,
                    trace_target,
                    seq_trace_receiver,
                    operation,
                    routes,
                    ordinary,
                }
            }
            Self::NativeUnprepared {
                target,
                source,
                completion,
            } => {
                let source = source.restore();
                let completion = completion.restore(inverse, receive);
                PendingResidentSend::NativeUnprepared {
                    target,
                    source,
                    completion,
                }
            }
            Self::NativePreparing {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                source,
                completion,
            } => {
                let source = source.restore();
                let completion = completion.restore(inverse, receive);
                PendingResidentSend::NativePreparing {
                    destination,
                    trace_target,
                    seq_trace_receiver,
                    operation,
                    routes,
                    ordinary,
                    source,
                    completion,
                }
            }
            Self::SourcesPrepared {
                preflight,
                sources,
                retirement_incident,
            } => {
                let preflight = preflight.restore(inverse, receive);
                PendingResidentSend::SourcesPrepared {
                    preflight,
                    sources,
                    retirement_incident,
                }
            }
            Self::RetiringNoProcess {
                completion,
                admission,
                ordinary,
                seq_trace,
                payload,
            } => {
                assert!(inverse.is_none());
                PendingResidentSend::RetiringNoProcess {
                    completion: completion.restore(receive),
                    admission: admission.map(|owner| {
                        owner.into_prepared_owner_restore(
                            containment_inverse
                                .take()
                                .expect("preadmitted send containment inverse"),
                        )
                    }),
                    ordinary,
                    seq_trace,
                    payload,
                }
            }
            Self::Retired(value) => {
                assert!(inverse.is_none());
                PendingResidentSend::Retired(value.restore(destination_inverse, receive))
            }
            Self::Prepared {
                admission,
                completion,
                ordinary,
                seq_trace,
                payload,
            } => {
                let completion = completion.restore(inverse, receive);
                PendingResidentSend::Prepared {
                    admission: admission.map(|owner| {
                        owner.into_prepared_owner_restore(
                            containment_inverse
                                .take()
                                .expect("preadmitted send containment inverse"),
                        )
                    }),
                    completion,
                    ordinary,
                    seq_trace,
                    payload,
                }
            }
        }
    }
}
impl PendingResidentSendFlight {
    fn prepare_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        match self {
            Self::NativeUnprepared { completion, .. } => completion.prepare_owner_restore_storage(),
            Self::NativePreparing { completion, .. } => completion.prepare_owner_restore_storage(),
            Self::SourcesPrepared { preflight, .. } => preflight.prepare_owner_restore_storage(),
            Self::Prepared { completion, .. } => completion.prepare_owner_restore_storage(),
            _ => Ok(None),
        }
    }
}
#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "fiber exit phases retain original payload and trace custody without allocation"
)]
pub(crate) enum PendingResidentFiberExitFlight {
    Unprepared {
        target: Pid,
        source: PendingNativeResidentSendSourceFlight,
    },
    SourcesPrepared {
        destination: PendingResidentFiberExitDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        sources: dreamvm_process::ResidentSendSources,
    },
    Prepared {
        seq_trace: Option<PendingResidentSeqTraceSend>,
        payload: PendingResidentFiberExitPayload,
    },
}
#[cfg(feature = "beam")]
impl PendingResidentFiberExit {
    fn into_owner_transfer(self) -> PendingResidentFiberExitFlight {
        match self {
            Self::Unprepared { target, source } => {
                let source = source.into_owner_transfer();
                PendingResidentFiberExitFlight::Unprepared { target, source }
            }
            Self::SourcesPrepared {
                destination,
                trace_target,
                sources,
            } => PendingResidentFiberExitFlight::SourcesPrepared {
                destination,
                trace_target,
                sources,
            },
            Self::Prepared { seq_trace, payload } => {
                PendingResidentFiberExitFlight::Prepared { seq_trace, payload }
            }
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberExitFlight {
    fn restore(self) -> PendingResidentFiberExit {
        match self {
            Self::Unprepared { target, source } => {
                let source = source.restore();
                PendingResidentFiberExit::Unprepared { target, source }
            }
            Self::SourcesPrepared {
                destination,
                trace_target,
                sources,
            } => PendingResidentFiberExit::SourcesPrepared {
                destination,
                trace_target,
                sources,
            },
            Self::Prepared { seq_trace, payload } => {
                PendingResidentFiberExit::Prepared { seq_trace, payload }
            }
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) enum PendingResidentFiberGenCallSourceFlight {
    Request(PendingNativeResidentSendSourceFlight),
    Envelope(dreamvm_nif::EncodeRecipeTransfer),
}
#[cfg(feature = "beam")]
impl PendingResidentFiberGenCallSource {
    fn into_owner_transfer(self) -> PendingResidentFiberGenCallSourceFlight {
        match self {
            Self::Request(value) => {
                let value = value.into_owner_transfer();
                PendingResidentFiberGenCallSourceFlight::Request(value)
            }
            Self::Envelope(value) => {
                PendingResidentFiberGenCallSourceFlight::Envelope(value.into_transfer())
            }
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberGenCallSourceFlight {
    fn restore(self) -> PendingResidentFiberGenCallSource {
        match self {
            Self::Request(value) => {
                let value = value.restore();
                PendingResidentFiberGenCallSource::Request(value)
            }
            Self::Envelope(value) => PendingResidentFiberGenCallSource::Envelope(value.restore()),
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) enum PendingResidentFiberMultiCallFlight {
    Unprepared(PendingResidentFiberMultiCallUnpreparedFlight),
    Scatter(PendingResidentFiberMultiCallScatterFlight),
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCall {
    fn into_owner_transfer(
        self,
        destination_forward: Option<dreamvm_messaging::DestCohortForward>,
        destination_inverse: &mut Option<dreamvm_messaging::DestCohortInverse>,
    ) -> PendingResidentFiberMultiCallFlight {
        match self {
            Self::Unprepared(value) => {
                let value = value.into_owner_transfer(destination_forward, destination_inverse);
                PendingResidentFiberMultiCallFlight::Unprepared(value)
            }
            Self::Scatter(value) => {
                let value = value.into_owner_transfer();
                PendingResidentFiberMultiCallFlight::Scatter(value)
            }
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallFlight {
    fn restore(
        self,
        destination_inverse: Option<dreamvm_messaging::DestCohortInverse>,
    ) -> PendingResidentFiberMultiCall {
        match self {
            Self::Unprepared(value) => {
                let value = value.restore(destination_inverse);
                PendingResidentFiberMultiCall::Unprepared(value)
            }
            Self::Scatter(value) => {
                let value = value.restore();
                PendingResidentFiberMultiCall::Scatter(value)
            }
        }
    }
}
#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "native build purposes preserve original completion custody without allocation"
)]
pub(crate) enum PendingNativeBuildPurposeFlight {
    Eval {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        deadline_ms: u64,
        remaining: dreamvm_nif::EncodeRecipeCohortTransfer,
        arguments: Vec<dreamvm_term::OwnedTerm>,
    },
    ResolverName {
        module: erly_symbols::Atom,
    },
    Exit {
        destination: PendingResidentFiberExitDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
    },
    Timer {
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        timer_ref: dreamvm_term::Ref,
        kind: dreamvm_timer::DeliveryKind,
        final_payload: bool,
    },
    GenCall {
        target: PendingResidentFiberGenCallTarget,
        reply_ref: dreamvm_term::Ref,
        deadline_abs: Option<u64>,
    },
    MultiCall(PendingResidentFiberMultiCallScatterFlight),
    Send {
        destination: PendingResidentSendDestination,
        trace_target: dreamvm_process::ResidentSendTraceTarget,
        seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
        operation: dreamvm_process::ResidentSendTraceOperation,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
        ordinary: Vec<PendingResidentOrdinarySendTrace>,
        completion: PendingResidentSendCompletionFlight,
    },
}
#[cfg(feature = "beam")]
impl PendingNativeBuildPurpose {
    fn into_owner_transfer(
        self,
        forward: Option<dreamvm_nif::EncodeRecipeCohortForward>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingNativeBuildPurposeFlight,
        Option<MailboxAwaitBoxInverse>,
        Option<dreamvm_nif::EncodeRecipeCohortInverse>,
    ) {
        let mut recipes = None;
        let mut forward = forward;
        let (flight, mailbox) = match self {
            Self::Eval {
                module,
                function,
                deadline_ms,
                remaining,
                arguments,
            } => {
                let (remaining, inverse_recipes) = forward
                    .take()
                    .expect("Eval recipes retain source admission")
                    .withdraw(remaining);
                recipes = Some(inverse_recipes);
                let inverse = None;
                (
                    PendingNativeBuildPurposeFlight::Eval {
                        module,
                        function,
                        deadline_ms,
                        remaining,
                        arguments,
                    },
                    inverse,
                )
            }
            Self::ResolverName { module } => (
                PendingNativeBuildPurposeFlight::ResolverName { module },
                None,
            ),
            Self::Exit {
                destination,
                trace_target,
            } => {
                let inverse = None;
                (
                    PendingNativeBuildPurposeFlight::Exit {
                        destination,
                        trace_target,
                    },
                    inverse,
                )
            }
            Self::Timer {
                destination,
                deadline,
                timer_ref,
                kind,
                final_payload,
            } => {
                let inverse = None;
                (
                    PendingNativeBuildPurposeFlight::Timer {
                        destination,
                        deadline,
                        timer_ref,
                        kind,
                        final_payload,
                    },
                    inverse,
                )
            }
            Self::GenCall {
                target,
                reply_ref,
                deadline_abs,
            } => {
                let inverse = None;
                (
                    PendingNativeBuildPurposeFlight::GenCall {
                        target,
                        reply_ref,
                        deadline_abs,
                    },
                    inverse,
                )
            }
            Self::MultiCall(value) => {
                let value = value.into_owner_transfer();
                let inverse = None;
                (PendingNativeBuildPurposeFlight::MultiCall(value), inverse)
            }
            Self::Send {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                completion,
            } => {
                let (completion, inverse) = completion.into_owner_transfer(receive);
                (
                    PendingNativeBuildPurposeFlight::Send {
                        destination,
                        trace_target,
                        seq_trace_receiver,
                        operation,
                        routes,
                        ordinary,
                        completion,
                    },
                    inverse,
                )
            }
        };
        assert!(forward.is_none());
        (flight, mailbox, recipes)
    }
}
#[cfg(feature = "beam")]
impl PendingNativeBuildPurposeFlight {
    fn restore(
        self,
        inverse: Option<MailboxAwaitBoxInverse>,
        mut recipes: Option<dreamvm_nif::EncodeRecipeCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeBuildPurpose {
        let restored = match self {
            Self::Eval {
                module,
                function,
                deadline_ms,
                remaining,
                arguments,
            } => {
                let remaining = remaining.restore(
                    recipes
                        .take()
                        .expect("Eval recipes retain inverse admission"),
                );
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::Eval {
                    module,
                    function,
                    deadline_ms,
                    remaining,
                    arguments,
                }
            }
            Self::ResolverName { module } => {
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::ResolverName { module }
            }
            Self::Exit {
                destination,
                trace_target,
            } => {
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::Exit {
                    destination,
                    trace_target,
                }
            }
            Self::Timer {
                destination,
                deadline,
                timer_ref,
                kind,
                final_payload,
            } => {
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::Timer {
                    destination,
                    deadline,
                    timer_ref,
                    kind,
                    final_payload,
                }
            }
            Self::GenCall {
                target,
                reply_ref,
                deadline_abs,
            } => {
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::GenCall {
                    target,
                    reply_ref,
                    deadline_abs,
                }
            }
            Self::MultiCall(value) => {
                let value = value.restore();
                assert!(inverse.is_none());
                PendingNativeBuildPurpose::MultiCall(value)
            }
            Self::Send {
                destination,
                trace_target,
                seq_trace_receiver,
                operation,
                routes,
                ordinary,
                completion,
            } => {
                let completion = completion.restore(inverse, receive);
                PendingNativeBuildPurpose::Send {
                    destination,
                    trace_target,
                    seq_trace_receiver,
                    operation,
                    routes,
                    ordinary,
                    completion,
                }
            }
        };
        assert!(recipes.is_none());
        restored
    }
}
#[cfg(feature = "beam")]
impl PendingNativeBuildPurposeFlight {
    fn prepare_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        match self {
            Self::Send { completion, .. } => completion.prepare_owner_restore_storage(),
            _ => Ok(None),
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberEvalFlight {
    module: Option<erly_symbols::Atom>,
    function: Option<erly_symbols::Atom>,
    deadline_ms: u64,
    remaining: Option<dreamvm_nif::EncodeRecipeCohortTransfer>,
    current: Option<PendingNativeResidentSendSourceFlight>,
    arguments: Option<Vec<dreamvm_term::OwnedTerm>>,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberEval {
    fn into_owner_transfer(
        mut self,
        forward: Option<dreamvm_nif::EncodeRecipeCohortForward>,
    ) -> (
        PendingResidentFiberEvalFlight,
        Option<dreamvm_nif::EncodeRecipeCohortInverse>,
    ) {
        let module = self.module.take();
        let function = self.function.take();
        let deadline_ms = self.deadline_ms;
        let remaining = self.remaining.take();
        let current = self.current.take();
        let arguments = self.arguments.take();
        let current = current.map(PendingNativeResidentSendSource::into_owner_transfer);
        let (remaining, inverse) = match (remaining, forward) {
            (Some(original), Some(forward)) => {
                let (flight, inverse) = forward.withdraw(original);
                (Some(flight), Some(inverse))
            }
            (None, None) => (None, None),
            _ => panic!("original Eval recipes and forward storage must match"),
        };
        (
            PendingResidentFiberEvalFlight {
                module,
                function,
                deadline_ms,
                remaining,
                current,
                arguments,
            },
            inverse,
        )
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberEvalFlight {
    fn restore(
        mut self,
        inverse: Option<dreamvm_nif::EncodeRecipeCohortInverse>,
    ) -> PendingResidentFiberEval {
        let module = self.module.take();
        let function = self.function.take();
        let deadline_ms = self.deadline_ms;
        let remaining = self.remaining.take();
        let current = self.current.take();
        let arguments = self.arguments.take();
        let current = current.map(PendingNativeResidentSendSourceFlight::restore);
        let remaining = match (remaining, inverse) {
            (Some(flight), Some(inverse)) => Some(flight.restore(inverse)),
            (None, None) => None,
            _ => panic!("Eval recipes and inverse storage must match"),
        };
        PendingResidentFiberEval {
            module,
            function,
            deadline_ms,
            remaining,
            current,
            arguments,
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberResolverFlight {
    module: Option<erly_symbols::Atom>,
    name: Option<PendingNativeResidentSendSourceFlight>,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberResolver {
    fn into_owner_transfer(mut self) -> PendingResidentFiberResolverFlight {
        PendingResidentFiberResolverFlight {
            module: self.module.take(),
            name: self
                .name
                .take()
                .map(PendingNativeResidentSendSource::into_owner_transfer),
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberResolverFlight {
    fn restore(mut self) -> PendingResidentFiberResolver {
        PendingResidentFiberResolver {
            module: self.module.take(),
            name: self
                .name
                .take()
                .map(PendingNativeResidentSendSourceFlight::restore),
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberGenCallFlight {
    target: Option<PendingResidentFiberGenCallTarget>,
    source: Option<PendingResidentFiberGenCallSourceFlight>,
    reply_ref: Option<dreamvm_term::Ref>,
    deadline_abs: Option<u64>,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberGenCall {
    fn into_owner_transfer(mut self) -> PendingResidentFiberGenCallFlight {
        let target = self.target.take();
        let source = self.source.take();
        let reply_ref = self.reply_ref.take();
        let deadline_abs = self.deadline_abs.take();
        let source = source.map(PendingResidentFiberGenCallSource::into_owner_transfer);
        PendingResidentFiberGenCallFlight {
            target,
            source,
            reply_ref,
            deadline_abs,
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberGenCallFlight {
    fn restore(mut self) -> PendingResidentFiberGenCall {
        let target = self.target.take();
        let source = self.source.take();
        let reply_ref = self.reply_ref.take();
        let deadline_abs = self.deadline_abs.take();
        let source = source.map(PendingResidentFiberGenCallSourceFlight::restore);
        PendingResidentFiberGenCall {
            target,
            source,
            reply_ref,
            deadline_abs,
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberMultiCallUnpreparedFlight {
    servers: Option<dreamvm_messaging::DestCohortTransfer>,
    request: Option<PendingNativeResidentSendSourceFlight>,
    deadline_abs: Option<u64>,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallUnprepared {
    fn into_owner_transfer(
        mut self,
        forward: Option<dreamvm_messaging::DestCohortForward>,
        inverse: &mut Option<dreamvm_messaging::DestCohortInverse>,
    ) -> PendingResidentFiberMultiCallUnpreparedFlight {
        let servers = match (self.servers.take(), forward) {
            (Some(servers), Some(forward)) => {
                let (flight, original_inverse) = forward.withdraw(servers);
                *inverse = Some(original_inverse);
                Some(flight)
            }
            (None, None) => None,
            _ => panic!("original multicall destination forward shape"),
        };
        let request = self.request.take();
        let deadline_abs = self.deadline_abs.take();
        let request = request.map(PendingNativeResidentSendSource::into_owner_transfer);
        PendingResidentFiberMultiCallUnpreparedFlight {
            servers,
            request,
            deadline_abs,
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallUnpreparedFlight {
    fn restore(
        mut self,
        inverse: Option<dreamvm_messaging::DestCohortInverse>,
    ) -> PendingResidentFiberMultiCallUnprepared {
        let servers = match (self.servers.take(), inverse) {
            (Some(flight), Some(inverse)) => Some(flight.restore(inverse)),
            (None, None) => None,
            _ => panic!("original multicall destination inverse shape"),
        };
        let request = self.request.take();
        let deadline_abs = self.deadline_abs.take();
        let request = request.map(PendingNativeResidentSendSourceFlight::restore);
        PendingResidentFiberMultiCallUnprepared {
            servers,
            request,
            deadline_abs,
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberMultiCallScatterFlight {
    request: PendingResidentFiberMultiCallRequestFlight,
    reply_refs: Vec<dreamvm_term::Ref>,
    refs: Vec<dreamvm_term::Ref>,
    monitors: PendingResidentFiberMultiCallMonitors,
    outcomes: PendingResidentFiberMultiCallOutcomes,
    next_index: usize,
    deadline_abs: Option<u64>,
    timer_armed: bool,
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallScatter {
    fn into_owner_transfer(self) -> PendingResidentFiberMultiCallScatterFlight {
        let Self {
            request,
            reply_refs,
            refs,
            monitors,
            outcomes,
            next_index,
            deadline_abs,
            timer_armed,
        } = self;
        let request = request.into_owner_transfer();
        PendingResidentFiberMultiCallScatterFlight {
            request,
            reply_refs,
            refs,
            monitors,
            outcomes,
            next_index,
            deadline_abs,
            timer_armed,
        }
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallScatterFlight {
    fn restore(self) -> PendingResidentFiberMultiCallScatter {
        let Self {
            request,
            reply_refs,
            refs,
            monitors,
            outcomes,
            next_index,
            deadline_abs,
            timer_armed,
        } = self;
        let request = request.restore();
        PendingResidentFiberMultiCallScatter {
            request,
            reply_refs,
            refs,
            monitors,
            outcomes,
            next_index,
            deadline_abs,
            timer_armed,
        }
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingNativeBuildRetirementFlight {
    source: Option<PendingNativeResidentSendSourceFlight>,
    purpose: PendingNativeBuildPurposeFlight,
}
#[cfg(feature = "beam")]
impl PendingNativeBuildRetirement {
    fn into_owner_transfer(
        self,
        forward: Option<dreamvm_nif::EncodeRecipeCohortForward>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> (
        PendingNativeBuildRetirementFlight,
        Option<MailboxAwaitBoxInverse>,
        Option<dreamvm_nif::EncodeRecipeCohortInverse>,
    ) {
        let Self { source, purpose } = self;
        let source = source.map(PendingNativeResidentSendSource::into_owner_transfer);
        let (purpose, inverse, recipes) = purpose.into_owner_transfer(forward, receive);
        (
            PendingNativeBuildRetirementFlight { source, purpose },
            inverse,
            recipes,
        )
    }
}
#[cfg(feature = "beam")]
impl PendingNativeBuildRetirementFlight {
    fn restore(
        self,
        inverse: Option<MailboxAwaitBoxInverse>,
        recipes: Option<dreamvm_nif::EncodeRecipeCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeBuildRetirement {
        let Self { source, purpose } = self;
        let source = source.map(PendingNativeResidentSendSourceFlight::restore);
        let purpose = purpose.restore(inverse, recipes, receive);
        PendingNativeBuildRetirement { source, purpose }
    }
}
#[cfg(feature = "beam")]
impl PendingNativeBuildRetirementFlight {
    fn prepare_owner_restore_storage(
        &self,
    ) -> Result<Option<MailboxAwaitBoxInverse>, TaskHolderRefusal> {
        self.purpose.prepare_owner_restore_storage()
    }
}
#[cfg(feature = "beam")]
pub(crate) struct PendingResidentFiberMultiCallRequestFlight(
    Option<PendingNativeResidentSendSourceFlight>,
);
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallRequest {
    fn into_owner_transfer(mut self) -> PendingResidentFiberMultiCallRequestFlight {
        PendingResidentFiberMultiCallRequestFlight(
            self.0
                .take()
                .map(PendingNativeResidentSendSource::into_owner_transfer),
        )
    }
}
#[cfg(feature = "beam")]
impl PendingResidentFiberMultiCallRequestFlight {
    fn restore(mut self) -> PendingResidentFiberMultiCallRequest {
        PendingResidentFiberMultiCallRequest(
            self.0
                .take()
                .map(PendingNativeResidentSendSourceFlight::restore),
        )
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberEvalFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.remaining.take());
            drop(self.current.take());
            drop(self.arguments.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberResolverFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.name.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberGenCallFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.source.take());
            drop(self.target.take());
            drop(self.reply_ref.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberMultiCallUnpreparedFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.request.take());
            drop(self.servers.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingResidentFiberMultiCallRequestFlight {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.0.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

// Original scalar Store reservations remain distinct from heap/root custody.
impl ResidentMaterializationSeatFlight {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        for value in self.0.iter().flatten() {
            match value {
                PendingResidentMaterializationFlight::PrimitivePortConnect(value) => {
                    value.visit_pending_reservations(visitor)?
                }
                PendingResidentMaterializationFlight::PortHome(value) => {
                    value.visit_pending_reservations(visitor)?
                }
                PendingResidentMaterializationFlight::LocalSpawn(value) => {
                    if let PendingResidentLocalSpawnPhaseFlight::Revoked { sources, .. } =
                        &value.phase
                    {
                        sources.visit_pending_reservations(visitor)?;
                    }
                }
                PendingResidentMaterializationFlight::Send(
                    PendingResidentSendFlight::Prepared {
                        admission: Some(admission),
                        ..
                    }
                    | PendingResidentSendFlight::RetiringNoProcess {
                        admission: Some(admission),
                        ..
                    },
                ) => {
                    admission.visit_pending_reservations(visitor)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
impl ResidentMaterializationSeat {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        for value in self.0.iter_mut().flatten() {
            match value {
                PendingResidentMaterialization::PrimitivePortConnect(value) => {
                    value.apply_pending_reservations(visitor)
                }
                PendingResidentMaterialization::PortHome(value) => {
                    value.apply_pending_reservations(visitor)
                }
                PendingResidentMaterialization::LocalSpawn(value) => {
                    if let PendingResidentLocalSpawnPhase::Revoked { sources, .. } =
                        &mut value.phase
                    {
                        sources.apply_pending_reservations(visitor);
                    }
                }
                PendingResidentMaterialization::Send(
                    PendingResidentSend::Prepared {
                        admission: Some(admission),
                        ..
                    }
                    | PendingResidentSend::RetiringNoProcess {
                        admission: Some(admission),
                        ..
                    },
                ) => {
                    admission.apply_pending_reservations(visitor);
                }
                _ => {}
            }
        }
    }
}
impl TaskOwnerTransfer {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        self.metadata
            .pending_resident_materialization
            .visit_pending_reservations(visitor)
    }
}
impl Task {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        self.pending_resident_materialization
            .apply_pending_reservations(visitor);
    }
}

impl PendingResidentMaterialization {
    fn prepare_recipe_forward(
        &self,
    ) -> Result<Option<dreamvm_nif::EncodeRecipeCohortForward>, TaskHolderRefusal> {
        let recipes = match self {
            Self::FiberEval(value) => value.remaining.as_ref(),
            Self::FailedNativeBuild(value) => match &value.purpose {
                PendingNativeBuildPurpose::Eval { remaining, .. } => Some(remaining),
                _ => None,
            },
            _ => None,
        };
        recipes
            .map(dreamvm_nif::EncodeRecipeCohortForward::prepare)
            .transpose()
            .map_err(|_| TaskHolderRefusal::Allocation)
    }
}
impl PendingResidentMaterializationFlight {
    fn prepare_recipe_inverse(
        &self,
    ) -> Result<Option<dreamvm_nif::EncodeRecipeCohortInverse>, TaskHolderRefusal> {
        let recipes = match self {
            Self::FiberEval(value) => value.remaining.as_ref(),
            Self::FailedNativeBuild(value) => match &value.purpose {
                PendingNativeBuildPurposeFlight::Eval { remaining, .. } => Some(remaining),
                _ => None,
            },
            _ => None,
        };
        recipes
            .map(dreamvm_nif::EncodeRecipeCohortTransfer::prepare_restore)
            .transpose()
            .map_err(|_| TaskHolderRefusal::Allocation)
    }
}
impl TaskOwnerTransfer {
    pub(crate) fn matches_resident_pid(&self, pid: &Pid) -> bool {
        &self.metadata.pid == pid
    }
}

#[cfg(feature = "beam")]
pub(crate) enum PendingNativeFiberSendContinuationFlight {
    EffectDone,
    GenCall {
        wait: PendingResidentFiberReceiveFlight,
        park: dreamvm_process::FiberPark,
    },
    MultiCall {
        scatter: PendingResidentFiberMultiCallScatterFlight,
        current: PendingResidentFiberMultiCallMonitor,
    },
}
#[cfg(feature = "beam")]
impl PendingNativeFiberSendContinuation {
    fn into_owner_transfer(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeFiberSendContinuationFlight {
        match self {
            Self::EffectDone => PendingNativeFiberSendContinuationFlight::EffectDone,
            Self::GenCall { wait, park } => PendingNativeFiberSendContinuationFlight::GenCall {
                wait: wait.into_owner_transfer(receive),
                park,
            },
            Self::MultiCall { scatter, current } => {
                PendingNativeFiberSendContinuationFlight::MultiCall {
                    scatter: scatter.into_owner_transfer(),
                    current,
                }
            }
        }
    }
}
#[cfg(feature = "beam")]
impl PendingNativeFiberSendContinuationFlight {
    fn restore(
        self,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeFiberSendContinuation {
        match self {
            Self::EffectDone => PendingNativeFiberSendContinuation::EffectDone,
            Self::GenCall { wait, park } => PendingNativeFiberSendContinuation::GenCall {
                wait: wait.restore(receive),
                park,
            },
            Self::MultiCall { scatter, current } => PendingNativeFiberSendContinuation::MultiCall {
                scatter: scatter.restore(),
                current,
            },
        }
    }
}
impl PendingResidentMaterialization {
    fn prepare_containment_forward(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<crate::process_kernel::MaterializationContainmentForward>, TaskHolderRefusal>
    {
        match self {
            Self::PrimitivePortConnect(value) => value.prepare_containment_forward(scope, lease),
            Self::PortHome(value) => value.prepare_containment_forward(scope, lease),
            Self::LocalSpawn(value) => match &value.phase {
                PendingResidentLocalSpawnPhase::Revoked { sources, .. } => {
                    sources.prepare_containment_forward(scope, lease)
                }
                _ => Ok(None),
            },
            Self::Send(
                PendingResidentSend::Prepared { admission, .. }
                | PendingResidentSend::RetiringNoProcess { admission, .. },
            ) => admission
                .as_ref()
                .map(|value| value.prepare_owner_transfer_storage(scope, lease))
                .transpose(),
            _ => Ok(None),
        }
    }
}
impl PendingResidentMaterializationFlight {
    fn prepare_containment_inverse(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<crate::process_kernel::MaterializationContainmentInverse>, TaskHolderRefusal>
    {
        match self {
            Self::PrimitivePortConnect(value) => value.prepare_containment_inverse(scope, lease),
            Self::PortHome(value) => value.prepare_containment_inverse(scope, lease),
            Self::LocalSpawn(value) => match &value.phase {
                PendingResidentLocalSpawnPhaseFlight::Revoked { sources, .. } => {
                    sources.prepare_containment_inverse(scope, lease)
                }
                _ => Ok(None),
            },
            Self::Send(
                PendingResidentSendFlight::Prepared { admission, .. }
                | PendingResidentSendFlight::RetiringNoProcess { admission, .. },
            ) => admission
                .as_ref()
                .map(|value| value.prepare_owner_restore_storage(scope, lease))
                .transpose(),
            _ => Ok(None),
        }
    }
    fn validate_containment_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TaskHolderRefusal> {
        match self {
            Self::PrimitivePortConnect(value) => value.validate_containment_restore(scope, lease),
            Self::PortHome(value) => value.validate_containment_restore(scope, lease),
            Self::LocalSpawn(value) => match &value.phase {
                PendingResidentLocalSpawnPhaseFlight::Revoked { sources, .. } => {
                    sources.validate_containment_restore(scope, lease)
                }
                _ => Ok(()),
            },
            Self::Send(
                PendingResidentSendFlight::Prepared { admission, .. }
                | PendingResidentSendFlight::RetiringNoProcess { admission, .. },
            ) => {
                if let Some(value) = admission {
                    value.validate_owner_restore(scope, lease)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
impl ResidentMaterializationSeatFlight {
    pub(crate) fn validate_stateless_bif_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TaskHolderRefusal> {
        for value in self.0.iter().flatten() {
            if let PendingResidentMaterializationFlight::StatelessBif(request) = value {
                request.validate_owner_restore(scope, lease)?;
            }
        }
        Ok(())
    }

    pub(crate) fn validate_containment_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TaskHolderRefusal> {
        for value in self.0.iter().flatten() {
            value.validate_containment_restore(scope, lease)?;
        }
        Ok(())
    }
}

impl ResidentMaterializationSeatFlight {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
            crate::process_kernel::PendingReservationProvenance<'_>,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        for value in self.0.iter().flatten() {
            match value {
                PendingResidentMaterializationFlight::PrimitivePortConnect(value) => {
                    value.visit_nested_terminal_reservations(visitor)?
                }
                PendingResidentMaterializationFlight::PortHome(value) => {
                    value.visit_nested_terminal_reservations(visitor)?
                }
                PendingResidentMaterializationFlight::LocalSpawn(value) => {
                    if let PendingResidentLocalSpawnPhaseFlight::Revoked { sources, .. } =
                        &value.phase
                    {
                        sources.visit_nested_terminal_reservations(visitor)?;
                    }
                }
                PendingResidentMaterializationFlight::Send(
                    PendingResidentSendFlight::Prepared {
                        admission: Some(admission),
                        ..
                    }
                    | PendingResidentSendFlight::RetiringNoProcess {
                        admission: Some(admission),
                        ..
                    },
                ) => {
                    admission.visit_nested_terminal_reservations(visitor)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
impl ResidentMaterializationSeat {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        for value in self.0.iter_mut().flatten() {
            match value {
                PendingResidentMaterialization::PrimitivePortConnect(value) => {
                    value.apply_nested_terminal_reservations(visitor)
                }
                PendingResidentMaterialization::PortHome(value) => {
                    value.apply_nested_terminal_reservations(visitor)
                }
                PendingResidentMaterialization::LocalSpawn(value) => {
                    if let PendingResidentLocalSpawnPhase::Revoked { sources, .. } =
                        &mut value.phase
                    {
                        sources.apply_nested_terminal_reservations(visitor);
                    }
                }
                PendingResidentMaterialization::Send(
                    PendingResidentSend::Prepared {
                        admission: Some(admission),
                        ..
                    }
                    | PendingResidentSend::RetiringNoProcess {
                        admission: Some(admission),
                        ..
                    },
                ) => {
                    admission.apply_nested_terminal_reservations(visitor);
                }
                _ => {}
            }
        }
    }
}

impl TaskOwnerTransfer {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
            crate::process_kernel::PendingReservationProvenance<'_>,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        self.metadata
            .pending_resident_materialization
            .visit_nested_terminal_reservations(visitor)
    }
}
impl Task {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        self.pending_resident_materialization
            .apply_nested_terminal_reservations(visitor);
    }
}

/// Original committed send outcome while its complete Task owner is withdrawn.
#[allow(
    clippy::large_enum_variant,
    reason = "native send success preserves the original receive wait without allocation"
)]
pub(crate) enum PendingNativeFiberSendSuccessFlight {
    DistPending {
        receipt: dreamvm_term::Ref,
    },
    EffectDone,
    Deliver(dreamvm_process::FiberDeliver),
    ContinueMultiCall(PendingResidentFiberMultiCallFlight),
    Wait {
        wait: PendingResidentFiberReceiveFlight,
        park: dreamvm_process::FiberPark,
    },
}
impl PendingNativeFiberSendSuccess {
    pub(crate) fn into_owner_transfer(
        self,
        destination_forward: Option<dreamvm_messaging::DestCohortForward>,
        destination_inverse: &mut Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeFiberSendSuccessFlight {
        match self {
            Self::DistPending { receipt } => {
                PendingNativeFiberSendSuccessFlight::DistPending { receipt }
            }
            Self::EffectDone => PendingNativeFiberSendSuccessFlight::EffectDone,
            Self::Deliver(deliver) => PendingNativeFiberSendSuccessFlight::Deliver(deliver),
            Self::ContinueMultiCall(pending) => {
                PendingNativeFiberSendSuccessFlight::ContinueMultiCall(
                    pending.into_owner_transfer(destination_forward, destination_inverse),
                )
            }
            Self::Wait { wait, park } => PendingNativeFiberSendSuccessFlight::Wait {
                wait: wait.into_owner_transfer(receive),
                park,
            },
        }
    }
}
impl PendingNativeFiberSendSuccessFlight {
    pub(crate) fn restore(
        self,
        destination_inverse: Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingNativeFiberSendSuccess {
        match self {
            Self::DistPending { receipt } => PendingNativeFiberSendSuccess::DistPending { receipt },
            Self::EffectDone => PendingNativeFiberSendSuccess::EffectDone,
            Self::Deliver(deliver) => PendingNativeFiberSendSuccess::Deliver(deliver),
            Self::ContinueMultiCall(pending) => PendingNativeFiberSendSuccess::ContinueMultiCall(
                pending.restore(destination_inverse),
            ),
            Self::Wait { wait, park } => PendingNativeFiberSendSuccess::Wait {
                wait: wait.restore(receive),
                park,
            },
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "send outcomes retain original native continuation custody without allocation"
)]
pub(crate) enum PendingResidentSendOutcomeFlight {
    BeamContinue,
    MailboxAwaitStarted,
    BeamYield,
    RuntimeDebuggerContinue,
    NativeFiber(PendingNativeFiberSendSuccessFlight),
    RustHostComplete,
    RustlerNifComplete,
    NifInitContinue(ResidentNifInitRequest),
    InetControl(PendingResidentInetControlBoxFlight),
}
impl PendingResidentSendOutcome {
    fn into_owner_transfer(
        self,
        destination_forward: Option<dreamvm_messaging::DestCohortForward>,
        destination_inverse: &mut Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentSendOutcomeFlight {
        match self {
            Self::BeamContinue => PendingResidentSendOutcomeFlight::BeamContinue,
            Self::MailboxAwaitStarted => PendingResidentSendOutcomeFlight::MailboxAwaitStarted,
            Self::BeamYield => PendingResidentSendOutcomeFlight::BeamYield,
            Self::RuntimeDebuggerContinue => {
                PendingResidentSendOutcomeFlight::RuntimeDebuggerContinue
            }
            Self::NativeFiber(outcome) => PendingResidentSendOutcomeFlight::NativeFiber(
                outcome.into_owner_transfer(destination_forward, destination_inverse, receive),
            ),
            Self::RustHostComplete => PendingResidentSendOutcomeFlight::RustHostComplete,
            Self::RustlerNifComplete => PendingResidentSendOutcomeFlight::RustlerNifComplete,
            Self::NifInitContinue(request) => {
                PendingResidentSendOutcomeFlight::NifInitContinue(request)
            }
            Self::InetControl(pending) => PendingResidentSendOutcomeFlight::InetControl(
                PendingResidentInetControlBoxFlight::from_original(pending, receive),
            ),
        }
    }
}
impl PendingResidentSendOutcomeFlight {
    fn restore(
        self,
        destination_inverse: Option<dreamvm_messaging::DestCohortInverse>,
        receive: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentSendOutcome {
        match self {
            Self::BeamContinue => PendingResidentSendOutcome::BeamContinue,
            Self::MailboxAwaitStarted => PendingResidentSendOutcome::MailboxAwaitStarted,
            Self::BeamYield => PendingResidentSendOutcome::BeamYield,
            Self::RuntimeDebuggerContinue => PendingResidentSendOutcome::RuntimeDebuggerContinue,
            Self::NativeFiber(outcome) => PendingResidentSendOutcome::NativeFiber(
                outcome.restore(destination_inverse, receive),
            ),
            Self::RustHostComplete => PendingResidentSendOutcome::RustHostComplete,
            Self::RustlerNifComplete => PendingResidentSendOutcome::RustlerNifComplete,
            Self::NifInitContinue(request) => PendingResidentSendOutcome::NifInitContinue(request),
            Self::InetControl(pending) => {
                PendingResidentSendOutcome::InetControl(pending.restore(receive))
            }
        }
    }
}
impl PendingResidentFiberMultiCall {
    fn prepare_destination_forward(
        &self,
    ) -> Result<Option<dreamvm_messaging::DestCohortForward>, TaskHolderRefusal> {
        match self {
            Self::Unprepared(value) => value
                .servers
                .as_ref()
                .map(dreamvm_messaging::DestCohortForward::prepare)
                .transpose()
                .map_err(|_| TaskHolderRefusal::Allocation),
            Self::Scatter(_) => Ok(None),
        }
    }
}
impl PendingResidentFiberMultiCallFlight {
    fn prepare_destination_inverse(
        &self,
    ) -> Result<Option<dreamvm_messaging::DestCohortInverse>, TaskHolderRefusal> {
        match self {
            Self::Unprepared(value) => value
                .servers
                .as_ref()
                .map(dreamvm_messaging::DestCohortTransfer::prepare_restore)
                .transpose()
                .map_err(|_| TaskHolderRefusal::Allocation),
            Self::Scatter(_) => Ok(None),
        }
    }
}
impl PendingResidentMaterialization {
    fn prepare_destination_forward(
        &self,
    ) -> Result<Option<dreamvm_messaging::DestCohortForward>, TaskHolderRefusal> {
        match self {
            Self::FiberMultiCall(value)
            | Self::Send(PendingResidentSend::Retired(PendingResidentSendOutcome::NativeFiber(
                PendingNativeFiberSendSuccess::ContinueMultiCall(value),
            ))) => value.prepare_destination_forward(),
            _ => Ok(None),
        }
    }
}
impl PendingResidentMaterializationFlight {
    fn prepare_destination_inverse(
        &self,
    ) -> Result<Option<dreamvm_messaging::DestCohortInverse>, TaskHolderRefusal> {
        match self {
            Self::FiberMultiCall(value)
            | Self::Send(PendingResidentSendFlight::Retired(
                PendingResidentSendOutcomeFlight::NativeFiber(
                    PendingNativeFiberSendSuccessFlight::ContinueMultiCall(value),
                ),
            )) => value.prepare_destination_inverse(),
            _ => Ok(None),
        }
    }
}

/// Source-local original fresh receive and optional inet allocation storage.
#[derive(Default)]
pub(crate) struct ReceiveRemovalCustodyInverse {
    removal: Option<dreamvm_process::PreparedResidentReceiveRemovalInverse>,
    inet: Option<Vec<PendingResidentInetControl>>,
    await_admission: Option<dreamvm_process::SelectedMailboxAwaitAdmissionInverse>,
}
#[allow(
    clippy::large_enum_variant,
    reason = "receive phases preserve original prepared removal and purpose custody"
)]
pub(crate) enum PendingResidentFiberReceiveFlight {
    Waiting {
        refs: Vec<dreamvm_term::Ref>,
        select_any: bool,
        deadline_abs: Option<u64>,
        purpose: PendingResidentFiberReceivePurpose,
    },
    Prepared {
        refs: Vec<dreamvm_term::Ref>,
        select_any: bool,
        deadline_abs: Option<u64>,
        removal: dreamvm_process::PreparedResidentFiberReceiveRemovalTransfer,
        message: PendingFiberReceiveMessage,
        trace: Option<PendingResidentReceiveTrace>,
        watched_index: usize,
        kind: dreamvm_process::ResidentFiberReceiveMatchKind,
        purpose: PendingResidentFiberReceivePurpose,
    },
    Ready {
        resume: PendingFiberReceiveResume,
    },
}

impl PendingResidentFiberReceive {
    pub(crate) fn into_owner_transfer(
        self,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentFiberReceiveFlight {
        match self {
            Self::Waiting {
                refs,
                select_any,
                deadline_abs,
                purpose,
            } => PendingResidentFiberReceiveFlight::Waiting {
                refs,
                select_any,
                deadline_abs,
                purpose,
            },
            Self::Ready { resume } => PendingResidentFiberReceiveFlight::Ready { resume },
            Self::Prepared {
                refs,
                select_any,
                deadline_abs,
                removal,
                message,
                trace,
                watched_index,
                kind,
                purpose,
            } => {
                let (removal, original) = removal.into_owner_transfer();
                inverse.removal = Some(original);
                PendingResidentFiberReceiveFlight::Prepared {
                    refs,
                    select_any,
                    deadline_abs,
                    removal,
                    message,
                    trace,
                    watched_index,
                    kind,
                    purpose,
                }
            }
        }
    }
}
impl PendingResidentFiberReceiveFlight {
    pub(crate) fn prepare_receive_inverse(
        &self,
    ) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        let removal = match self {
            Self::Prepared { removal, .. } => Some(
                removal
                    .prepare_owner_restore()
                    .map_err(|_| TaskHolderRefusal::Allocation)?,
            ),
            Self::Waiting { .. } | Self::Ready { .. } => None,
        };
        Ok(ReceiveRemovalCustodyInverse {
            removal,
            inet: None,
            await_admission: None,
        })
    }
    pub(crate) fn restore(
        self,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentFiberReceive {
        match self {
            Self::Waiting {
                refs,
                select_any,
                deadline_abs,
                purpose,
            } => PendingResidentFiberReceive::Waiting {
                refs,
                select_any,
                deadline_abs,
                purpose,
            },
            Self::Ready { resume } => PendingResidentFiberReceive::Ready { resume },
            Self::Prepared {
                refs,
                select_any,
                deadline_abs,
                removal,
                message,
                trace,
                watched_index,
                kind,
                purpose,
            } => {
                let removal = removal.restore(
                    inverse
                        .removal
                        .take()
                        .expect("original prepared fiber removal inverse"),
                );
                PendingResidentFiberReceive::Prepared {
                    refs,
                    select_any,
                    deadline_abs,
                    removal,
                    message,
                    trace,
                    watched_index,
                    kind,
                    purpose,
                }
            }
        }
    }
}

impl PendingNativeFiberSendContinuationFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::GenCall { wait, .. } => wait.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingNativeFiberSendSuccessFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::Wait { wait, .. } => wait.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingResidentSendOutcomeFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::NativeFiber(value) => value.prepare_receive_inverse(),
            Self::InetControl(value) => value.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingResidentSendCompletionFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::NativeFiber(value) => value.prepare_receive_inverse(),
            Self::InetControl(value) => value.prepare_receive_inverse(),
            Self::MailboxAwait(value) => value.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingResidentSendPreflightFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        self.completion.prepare_receive_inverse()
    }
}
impl PendingResidentSendFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::NativeUnprepared { completion, .. }
            | Self::NativePreparing { completion, .. }
            | Self::Prepared { completion, .. } => completion.prepare_receive_inverse(),
            Self::SourcesPrepared { preflight, .. } => preflight.prepare_receive_inverse(),
            Self::RetiringNoProcess { completion, .. } => completion.prepare_receive_inverse(),
            Self::Retired(outcome) => outcome.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingNativeBuildPurposeFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::Send { completion, .. } => completion.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}
impl PendingNativeBuildRetirementFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        self.purpose.prepare_receive_inverse()
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "receive removal flight retains original prepared trace custody without allocation"
)]
pub(crate) enum PendingResidentReceiveRemovalFlight {
    Unprepared {
        request: ResidentReceiveRemovalRequest,
    },
    Prepared {
        request: ResidentReceiveRemovalRequest,
        removal: dreamvm_process::PreparedResidentReceiveRemovalTransfer,
        trace: Option<PendingResidentReceiveTrace>,
    },
}
impl PendingResidentReceiveRemoval {
    fn into_owner_transfer(
        self,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentReceiveRemovalFlight {
        match self {
            Self::Unprepared { request } => {
                PendingResidentReceiveRemovalFlight::Unprepared { request }
            }
            Self::Prepared {
                request,
                removal,
                trace,
            } => {
                let (removal, original) = removal.into_owner_transfer();
                inverse.removal = Some(original);
                PendingResidentReceiveRemovalFlight::Prepared {
                    request,
                    removal,
                    trace,
                }
            }
        }
    }
}
impl PendingResidentReceiveRemovalFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        let removal = match self {
            Self::Unprepared { .. } => None,
            Self::Prepared { removal, .. } => Some(
                removal
                    .prepare_owner_restore()
                    .map_err(|_| TaskHolderRefusal::Allocation)?,
            ),
        };
        Ok(ReceiveRemovalCustodyInverse {
            removal,
            inet: None,
            await_admission: None,
        })
    }
    fn restore(self, inverse: &mut ReceiveRemovalCustodyInverse) -> PendingResidentReceiveRemoval {
        match self {
            Self::Unprepared { request } => PendingResidentReceiveRemoval::Unprepared { request },
            Self::Prepared {
                request,
                removal,
                trace,
            } => PendingResidentReceiveRemoval::Prepared {
                request,
                removal: removal.restore(
                    inverse
                        .removal
                        .take()
                        .expect("original receive preparation inverse"),
                ),
                trace,
            },
        }
    }
}

pub(crate) struct PendingResidentInetControlForwardFlight {
    removal: dreamvm_process::PreparedResidentInetControlForwardTransfer,
    message: dreamvm_term::OwnedTerm,
    trace: Option<PendingResidentReceiveTrace>,
}
pub(crate) struct PendingResidentInetControlFlight {
    new_owner: Pid,
    source: Box<dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource>,
    final_trap: dreamvm_process::TrapFuture,
    ack: dreamvm_resources::inet_control::SelectedInetControlAck,
    saw_tcp_closed: bool,
    forward: Option<PendingResidentInetControlForwardFlight>,
}
impl PendingResidentInetControl {
    fn into_owner_transfer(
        self,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> PendingResidentInetControlFlight {
        let Self {
            new_owner,
            source,
            final_trap,
            ack,
            saw_tcp_closed,
            forward,
        } = self;
        let forward = forward.map(|original| {
            let PendingResidentInetControlForward {
                removal,
                message,
                trace,
            } = original;
            let (removal, original_inverse) = removal.into_owner_transfer();
            inverse.removal = Some(original_inverse);
            PendingResidentInetControlForwardFlight {
                removal,
                message,
                trace,
            }
        });
        PendingResidentInetControlFlight {
            new_owner,
            source,
            final_trap,
            ack,
            saw_tcp_closed,
            forward,
        }
    }
}
impl PendingResidentInetControlFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        let removal = self
            .forward
            .as_ref()
            .map(|forward| forward.removal.prepare_owner_restore())
            .transpose()
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        Ok(ReceiveRemovalCustodyInverse {
            removal,
            inet: None,
            await_admission: None,
        })
    }
    fn restore(self, inverse: &mut ReceiveRemovalCustodyInverse) -> PendingResidentInetControl {
        let Self {
            new_owner,
            source,
            final_trap,
            ack,
            saw_tcp_closed,
            forward,
        } = self;
        let forward = forward.map(|forward| PendingResidentInetControlForward {
            removal: forward.removal.restore(
                inverse
                    .removal
                    .take()
                    .expect("original inet receive preparation inverse"),
            ),
            message: forward.message,
            trace: forward.trace,
        });
        PendingResidentInetControl {
            new_owner,
            source,
            final_trap,
            ack,
            saw_tcp_closed,
            forward,
        }
    }
}

pub(crate) struct PendingResidentInetControlBoxFlight(PendingResidentInetControlFlight);
impl PendingResidentInetControlBoxFlight {
    fn from_original(
        original: Box<[PendingResidentInetControl; 1]>,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> Self {
        let original: Box<[PendingResidentInetControl]> = original;
        let mut original = original.into_vec();
        let payload = original.pop().expect("one original inet continuation");
        inverse.inet = Some(original);
        Self(payload.into_owner_transfer(inverse))
    }
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        let mut inverse = self.0.prepare_receive_inverse()?;
        let mut original = Vec::new();
        original
            .try_reserve_exact(1)
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        if original.capacity() != 1 {
            return Err(TaskHolderRefusal::Allocation);
        }
        inverse.inet = Some(original);
        Ok(inverse)
    }
    fn restore(
        self,
        inverse: &mut ReceiveRemovalCustodyInverse,
    ) -> Box<[PendingResidentInetControl; 1]> {
        let restored = self.0.restore(inverse);
        let mut original = inverse
            .inet
            .take()
            .expect("preadmitted inet continuation allocation");
        original.push(restored);
        original
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one original inet continuation fills its allocation"))
    }
}
pub(crate) fn consume_inet_control_box(
    original: Box<[PendingResidentInetControl; 1]>,
) -> PendingResidentInetControl {
    let original: Box<[PendingResidentInetControl]> = original;
    original
        .into_vec()
        .pop()
        .expect("one committed inet continuation")
}

impl PendingResidentMaterializationFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        match self {
            Self::ReceiveRemoval(value) => value.prepare_receive_inverse(),
            Self::InetControl(value) => value.prepare_receive_inverse(),
            Self::Send(value) => value.prepare_receive_inverse(),
            Self::FailedNativeBuild(value) => value.prepare_receive_inverse(),
            _ => Ok(ReceiveRemovalCustodyInverse::default()),
        }
    }
}

impl PendingResidentMailboxAwaitStartFlight {
    fn prepare_receive_inverse(&self) -> Result<ReceiveRemovalCustodyInverse, TaskHolderRefusal> {
        let await_admission = self
            .admission
            .as_ref()
            .map(|admission| admission.prepare_owner_restore())
            .transpose()
            .map_err(|_| TaskHolderRefusal::Allocation)?;
        Ok(ReceiveRemovalCustodyInverse {
            await_admission,
            ..ReceiveRemovalCustodyInverse::default()
        })
    }
}

#[cfg(feature = "beam")]
impl Task {
    pub(crate) fn materialize_native_frames(
        &mut self,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
        if let Some(continuation) = self.pending_native_execution.as_ref() {
            continuation.materialize_for_frame_observer(&mut self.interp, heap);
        }
        for control in &self.parked_native_callers {
            control.materialize_retained_for_frame_observer(&mut self.interp, heap);
        }
    }

    pub(crate) fn take_retired_native_caller(
        &mut self,
    ) -> Option<Box<dyn crate::SelectedNativeContinuation>> {
        for index in 0..self.parked_native_callers.len() {
            if let Some(retired) = self.parked_native_callers[index].take_retired() {
                self.parked_native_callers.remove(index);
                return Some(retired);
            }
        }
        None
    }
}
