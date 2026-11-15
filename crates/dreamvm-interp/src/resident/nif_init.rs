//! Resident NIF init requests and settlement.

use crate::*;

/// Failure to preserve one selected Rustler module-init transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentNifInitFailure {
    /// The request no longer names the holder that reserved it.
    #[error("stale resident NIF-init request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("resident NIF-init generation exhausted")]
    GenerationExhausted,
    /// Another selected module-init transaction already owns the process.
    #[error("resident NIF-init holder is already occupied")]
    HolderOccupied,
    /// The retained transaction is not in the requested move-only stage.
    #[error("resident NIF-init request reached an invalid stage")]
    InvalidStage,
    /// The complete running root inventory could not be admitted.
    #[error("resident NIF-init root inventory was unavailable")]
    RootInventory,
    /// The bounded load-info owner could not be detached.
    #[error("resident NIF-init load-info detach failed")]
    Detach,
    /// The canonical source-free load-info document could not be built.
    #[error("resident NIF-init load-info document failed")]
    Document,
    /// The linked callback rejected or panicked.
    #[error("resident NIF-init callback rejected the load")]
    Callback,
    /// The linked native resource inventory could not be prepared.
    #[error("resident NIF-init resource inventory failed")]
    Resource,
    /// The exact code-server attempt could not be finalized.
    #[error("resident NIF-init code-server finalization failed")]
    Finalization,
}

/// One-shot scheduler request for a selected Rustler module-init transaction.
#[doc(hidden)]
#[must_use = "a resident NIF-init request must resume or terminate"]
pub struct ResidentNifInitRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ResidentNifInitRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentNifInitRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

/// Move-only source-free work retained by one selected Rustler init callback.
// The detach session retains init arguments across capacity retries.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentNifInitStage {
    AwaitingDetach,
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    BuildingDocument(OwnedTermDocumentSession),
    CallbackReady {
        source: OwnedTerm,
        document: TermDocument,
    },
    CallbackComplete {
        source: OwnedTerm,
        transaction: Option<dreamvm_resources::NativeResourceTransaction>,
        effects: std::collections::VecDeque<ResidentNifInitEffect>,
    },
}

/// Scheduler-visible phase of one resident Rustler initialization.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentNifInitProgressStage {
    AwaitingDetach,
    Detaching,
    BuildingDocument,
    CallbackReady,
    CallbackComplete,
}

/// One source-free message staged by a module-init callback.
#[doc(hidden)]
pub struct ResidentNifInitEffect {
    target: Pid,
    source: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
}

impl ResidentNifInitEffect {
    /// Preserve one callback send only after its caller-local preflight passes.
    #[must_use]
    pub fn new(
        target: Pid,
        source: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> Self {
        Self { target, source }
    }

    /// Consume this effect into its exact destination and semantic source.
    #[must_use]
    pub fn into_parts(self) -> (Pid, std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>) {
        (self.target, self.source)
    }
}

/// Exact source-free callback invocation withdrawn from its owning holder.
#[doc(hidden)]
#[must_use = "a resident NIF-init callback must complete or abort its attempt"]
pub struct ResidentNifInitCallback {
    /// Optional linked callback. A resource-only registration succeeds directly.
    pub callback: Option<dreamvm_code_server::nif_interception::SelectedModuleNifLoadCallback>,
    /// Detached load-info owner kept alive through callback completion.
    pub source: OwnedTerm,
    /// Canonical source-free load-info document passed to the callback.
    pub document: TermDocument,
    /// BEAM module named by the exact code-server attempt.
    pub module: &'static str,
    /// Linked Rust crate that owns the exact native inventory.
    pub native_impl: &'static str,
}

/// Opaque lexical receipt retained after the code-server attempt is consumed.
#[doc(hidden)]
#[must_use = "a resident NIF-init result receipt must publish one exact result"]
pub struct ResidentNifInitResultReceipt {
    site: ResidentStatelessBifSite,
    tail: bool,
    owner: ExecutionModuleDispatchBorrow,
}

/// Unique inert cleanup ownership transferred out of the running visit.
/// Suspended notification sessions are cancellation payloads only; their words
/// cannot be dereferenced or resumed after transfer.
#[doc(hidden)]
#[must_use = "code retirement must settle outside code, heap and resident guards"]
// Preserve the admitted owner without a new allocation during cleanup.
#[allow(clippy::large_enum_variant)]
pub enum ResidentCodeMutationRetirement {
    Stateless(StatelessRetirement),
    /// Exact displaced port sources, retired after the resident lease.
    PortSources(dreamvm_port::SelectedPortRetirement),
    /// Unused selected-send delivery, retired after the resident lease.
    SendDelivery(
        Vec<(
            dreamvm_process::PreparedResidentSignalDelivery,
            Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        )>,
    ),
    /// Dead-send source, released only after the resident lease.
    SendPayload(Vec<dreamvm_process::ResidentOwnedSendPayload>),
    /// Selected copy observation, retired after the resident lease.
    SendObservation(Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>),
    /// Inert native send owners released after the resident lease.
    SendSource(Vec<dreamvm_process::ResidentSendSourceRetirement>),
    /// Partial Fragment owners from a refused synchronous detach.
    DetachCancellation(dreamvm_gc::ProcessOwnedTermCohortDetachCancellation),
    TraceAdmission(Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>),
    TraceCleanup(ResidentTraceRetirement),
    MetaCallback(Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>),
    CallTraceRoutes(Vec<dreamvm_trace::registry::SelectedCallTraceRoute>),
    CallTraceHolder(SelectedCallTraceRetirement),
    MetaPattern(dreamvm_trace::registry::MetaPattern),
    MetaTracer(dreamvm_trace::registry::MetaTracer),
    OwnedBuildRecipe(Vec<OwnedTerm>, PreparedTermBuildPlan),
    OwnedTracePatternState(OwnedTracePatternStateRetirement),
    InitNotification(ResidentInitNotificationRetirement),
    Incident(Box<dyn std::any::Any + Send>),
    Permission(dreamvm_code_server::CodePermission),
    Attempt {
        attempt: dreamvm_code_server::ModuleNifLoadAttempt,
        rollback: Option<std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>>,
    },
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentCodeMutationRetirementOwner(pub(crate) ResidentCodeMutationRetirement);
}

/// Source-free trace cleanup combined in the existing post-lease receipt.
#[doc(hidden)]
pub struct ResidentTraceRetirement {
    pub(crate) stateless: Option<StatelessRetirement>,
    pub(crate) port_sources: Option<dreamvm_port::SelectedPortRetirement>,
    pub(crate) send_delivery: Option<
        Vec<(
            dreamvm_process::PreparedResidentSignalDelivery,
            Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        )>,
    >,
    pub(crate) send_payload: Option<Vec<dreamvm_process::ResidentOwnedSendPayload>>,
    pub(crate) send_observation: Option<Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>>,
    /// One partial synchronous detach owner retained across the lease boundary.
    pub(crate) detach_cancellation: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    pub(crate) send_source: Option<Vec<dreamvm_process::ResidentSendSourceRetirement>>,
    pub(crate) deferred_monitor_messages: Option<dreamvm_process::DeferredMonitorFlushRetirement>,
    pub(crate) admissions: [Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>; 2],
    pub(crate) source: Option<ResidentTraceSource>,
    pub(crate) incident: Option<Box<dyn std::any::Any + Send>>,
    pub(crate) notification: Option<ResidentInitNotificationRetirement>,
    pub(crate) meta_callback: Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>>,
    pub(crate) call_routes: Option<Vec<dreamvm_trace::registry::SelectedCallTraceRoute>>,
    pub(crate) call_holder: Option<SelectedCallTraceRetirement>,
    pub(crate) meta_pattern: Option<dreamvm_trace::registry::MetaPattern>,
    pub(crate) meta_tracer: Option<dreamvm_trace::registry::MetaTracer>,
    pub(crate) owned_trace_pattern: Option<OwnedTracePatternStateRetirement>,
    pub(crate) owned_build_recipe: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>,
    pub(crate) yielding_continuation: Option<Box<dyn dreamvm_error::YieldingBifContinuation>>,
    pub(crate) permission: Option<dreamvm_code_server::CodePermission>,
    pub(crate) attempt: Option<(
        dreamvm_code_server::ModuleNifLoadAttempt,
        Option<Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    )>,
}

pub(crate) enum ResidentTraceSource {
    Target(dreamvm_process::SelectedTraceChangeRequest),
    ProcessDomain(Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation>),
}

impl ResidentTraceSource {
    fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Target(source) => source.retire(),
            Self::ProcessDomain(source) => source.retire(),
        }
    }
}

fn retire_native_send_sources(
    sources: Vec<dreamvm_process::ResidentSendSourceRetirement>,
) -> std::thread::Result<()> {
    let mut first = None;
    for source in sources {
        if let Err(incident) = source.retire() {
            if first.is_none() {
                first = Some(incident);
            } else {
                contain_inline_owned_drop(incident);
            }
        }
    }
    first.map_or(Ok(()), Err)
}

impl ResidentTraceRetirement {
    pub(crate) fn empty() -> Self {
        Self {
            stateless: None,
            port_sources: None,
            send_delivery: None,
            send_payload: None,
            send_observation: None,
            detach_cancellation: None,
            send_source: None,
            deferred_monitor_messages: None,
            admissions: [None, None],
            source: None,
            incident: None,
            notification: None,
            meta_callback: None,
            call_routes: None,
            call_holder: None,
            meta_pattern: None,
            meta_tracer: None,
            owned_trace_pattern: None,
            owned_build_recipe: None,
            yielding_continuation: None,
            permission: None,
            attempt: None,
        }
    }

    pub(crate) fn absorb(&mut self, retirement: ResidentCodeMutationRetirement) {
        match retirement {
            ResidentCodeMutationRetirement::Stateless(owner) => {
                assert!(
                    self.stateless.is_none(),
                    "postlease barrier retires one stateless owner before another"
                );
                self.stateless = Some(owner);
            }
            ResidentCodeMutationRetirement::SendObservation(observation) => {
                assert!(
                    self.send_observation.is_none(),
                    "one selected send retires per slice"
                );
                self.send_observation = Some(observation);
            }
            ResidentCodeMutationRetirement::SendPayload(payload) => {
                assert!(
                    self.send_payload.is_none(),
                    "one dead send retires per slice"
                );
                self.send_payload = Some(payload);
            }
            ResidentCodeMutationRetirement::SendDelivery(delivery) => {
                assert!(
                    self.send_delivery.is_none(),
                    "one send delivery retires per slice"
                );
                self.send_delivery = Some(delivery);
            }
            ResidentCodeMutationRetirement::PortSources(sources) => {
                assert!(
                    self.port_sources.is_none(),
                    "one port close retires before the next lexical operation"
                );
                self.port_sources = Some(sources);
            }
            ResidentCodeMutationRetirement::SendSource(source) => {
                assert!(self.send_source.is_none());
                self.send_source = Some(source);
            }
            ResidentCodeMutationRetirement::DetachCancellation(cancellation) => {
                assert!(
                    self.detach_cancellation.is_none(),
                    "one resident slice retains one synchronous detach cancellation"
                );
                self.detach_cancellation = Some(cancellation);
            }
            ResidentCodeMutationRetirement::TraceAdmission(admission) => {
                let slot = self
                    .admissions
                    .iter_mut()
                    .find(|slot| slot.is_none())
                    .expect("one yielding slice retires at most its displaced and current cohorts");
                *slot = Some(admission);
            }
            ResidentCodeMutationRetirement::MetaCallback(owner) => {
                assert!(
                    self.meta_callback.is_none(),
                    "one call route retains one meta callback owner"
                );
                self.meta_callback = Some(owner);
            }
            ResidentCodeMutationRetirement::CallTraceHolder(holder) => {
                assert!(
                    self.call_holder.is_none(),
                    "one call transaction retires before another producer"
                );
                self.call_holder = Some(holder);
            }
            ResidentCodeMutationRetirement::CallTraceRoutes(routes) => {
                assert!(
                    self.call_routes.is_none(),
                    "one call boundary retires its route snapshot"
                );
                self.call_routes = Some(routes);
            }
            ResidentCodeMutationRetirement::MetaPattern(pattern) => {
                assert!(
                    self.meta_pattern.is_none(),
                    "one status probe removes one meta row"
                );
                self.meta_pattern = Some(pattern);
            }
            ResidentCodeMutationRetirement::OwnedTracePatternState(state) => {
                assert!(
                    self.owned_trace_pattern.is_none(),
                    "one pattern state retires before another producer"
                );
                self.owned_trace_pattern = Some(state);
            }
            ResidentCodeMutationRetirement::OwnedBuildRecipe(owned, plan) => {
                assert!(
                    self.owned_build_recipe.is_none(),
                    "one yielding return builds one recipe before its cleanup barrier"
                );
                self.owned_build_recipe = Some((owned, plan));
            }
            ResidentCodeMutationRetirement::MetaTracer(tracer) => {
                assert!(
                    self.meta_tracer.is_none(),
                    "one status probe clears one meta tracer"
                );
                self.meta_tracer = Some(tracer);
            }
            ResidentCodeMutationRetirement::Incident(incident) => {
                assert!(
                    self.incident.is_none(),
                    "one trace slice retains one owned incident"
                );
                self.incident = Some(incident);
            }
            ResidentCodeMutationRetirement::InitNotification(notification) => {
                assert!(
                    self.notification.is_none(),
                    "one call retires one notification owner"
                );
                self.notification = Some(notification);
            }
            ResidentCodeMutationRetirement::Permission(permission) => {
                assert!(
                    self.permission.is_none(),
                    "one slice retires one mutation permission"
                );
                self.permission = Some(permission);
            }
            ResidentCodeMutationRetirement::Attempt { attempt, rollback } => {
                assert!(self.attempt.is_none(), "one slice retires one NIF attempt");
                self.attempt = Some((attempt, rollback));
            }
            ResidentCodeMutationRetirement::TraceCleanup(other) => {
                if let Some(body) = other.yielding_continuation {
                    assert!(
                        self.yielding_continuation.is_none(),
                        "one yielding body retires after its lease"
                    );
                    self.yielding_continuation = Some(body);
                }

                if let Some(messages) = other.deferred_monitor_messages {
                    assert!(
                        self.deferred_monitor_messages.is_none(),
                        "one cleanup barrier retires one prepared monitor flush"
                    );
                    self.deferred_monitor_messages = Some(messages);
                }
                if let Some(observation) = other.send_observation {
                    self.absorb(ResidentCodeMutationRetirement::SendObservation(observation));
                }
                if let Some(payload) = other.send_payload {
                    self.absorb(ResidentCodeMutationRetirement::SendPayload(payload));
                }
                if let Some(delivery) = other.send_delivery {
                    self.absorb(ResidentCodeMutationRetirement::SendDelivery(delivery));
                }
                if let Some(owner) = other.stateless {
                    self.absorb(ResidentCodeMutationRetirement::Stateless(owner));
                }
                if let Some(sources) = other.port_sources {
                    self.absorb(ResidentCodeMutationRetirement::PortSources(sources));
                }
                if let Some(source) = other.send_source {
                    self.absorb(ResidentCodeMutationRetirement::SendSource(source));
                }
                if let Some(cancellation) = other.detach_cancellation {
                    self.absorb(ResidentCodeMutationRetirement::DetachCancellation(
                        cancellation,
                    ));
                }
                for admission in other.admissions.into_iter().flatten() {
                    self.absorb(ResidentCodeMutationRetirement::TraceAdmission(admission));
                }
                if let Some(source) = other.source {
                    assert!(
                        self.source.is_none(),
                        "one yielding owner retains one unsubmitted request"
                    );
                    self.source = Some(source);
                }
                if let Some(incident) = other.incident {
                    self.absorb(ResidentCodeMutationRetirement::Incident(incident));
                }
                if let Some(state) = other.owned_trace_pattern {
                    self.absorb(ResidentCodeMutationRetirement::OwnedTracePatternState(
                        state,
                    ));
                }
                if let Some((owned, plan)) = other.owned_build_recipe {
                    self.absorb(ResidentCodeMutationRetirement::OwnedBuildRecipe(
                        owned, plan,
                    ));
                }
                if let Some(tracer) = other.meta_tracer {
                    self.absorb(ResidentCodeMutationRetirement::MetaTracer(tracer));
                }
                if let Some(pattern) = other.meta_pattern {
                    self.absorb(ResidentCodeMutationRetirement::MetaPattern(pattern));
                }
                if let Some(holder) = other.call_holder {
                    self.absorb(ResidentCodeMutationRetirement::CallTraceHolder(holder));
                }
                if let Some(routes) = other.call_routes {
                    self.absorb(ResidentCodeMutationRetirement::CallTraceRoutes(routes));
                }
                if let Some(owner) = other.meta_callback {
                    self.absorb(ResidentCodeMutationRetirement::MetaCallback(owner));
                }
                if let Some(notification) = other.notification {
                    self.absorb(ResidentCodeMutationRetirement::InitNotification(
                        notification,
                    ));
                }
                if let Some(permission) = other.permission {
                    self.absorb(ResidentCodeMutationRetirement::Permission(permission));
                }
                if let Some((attempt, rollback)) = other.attempt {
                    self.absorb(ResidentCodeMutationRetirement::Attempt { attempt, rollback });
                }
            }
        }
    }

    fn retire(self) -> std::thread::Result<()> {
        let mut first = self.incident;
        if let Some(body) = self.yielding_continuation
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(body)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                contain_inline_owned_drop(incident);
            }
        }

        // The request independently pins the same permission. Release caller
        // references first, then retire its sources and acknowledge last.
        for result in self
            .admissions
            .into_iter()
            .map(|admission| admission.map_or(Ok(()), |admission| admission.retire()))
            .chain(std::iter::once_with(|| {
                self.stateless.map_or(Ok(()), |owner| owner.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.send_observation.map_or(Ok(()), |observation| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(observation)))
                })
            }))
            .chain(std::iter::once_with(|| {
                self.send_payload.map_or(Ok(()), |payload| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                })
            }))
            .chain(std::iter::once_with(|| {
                self.send_delivery.map_or(Ok(()), |delivery| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery)))
                })
            }))
            .chain(std::iter::once_with(|| {
                self.port_sources.map_or(Ok(()), |sources| sources.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.send_source.map_or(Ok(()), retire_native_send_sources)
            }))
            .chain(std::iter::once_with(|| {
                self.detach_cancellation
                    .map_or(Ok(()), |cancellation| cancellation.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.deferred_monitor_messages
                    .map_or(Ok(()), |messages| messages.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.source.map_or(Ok(()), |source| source.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.owned_trace_pattern.map_or(Ok(()), |state| {
                    ResidentCodeMutationRetirement::OwnedTracePatternState(state).retire()
                })
            }))
            .chain(std::iter::once_with(|| {
                self.owned_build_recipe.map_or(Ok(()), |(owned, plan)| {
                    ResidentCodeMutationRetirement::OwnedBuildRecipe(owned, plan).retire()
                })
            }))
            .chain(std::iter::once_with(|| {
                self.meta_tracer.map_or(Ok(()), |tracer| {
                    ResidentCodeMutationRetirement::MetaTracer(tracer).retire()
                })
            }))
            .chain(std::iter::once_with(|| {
                self.meta_pattern.map_or(Ok(()), |pattern| {
                    ResidentCodeMutationRetirement::MetaPattern(pattern).retire()
                })
            }))
            .chain(std::iter::once_with(|| {
                self.call_holder.map_or(Ok(()), |holder| holder.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.call_routes.map_or(Ok(()), |routes| {
                    ResidentCodeMutationRetirement::CallTraceRoutes(routes).retire()
                })
            }))
            .chain(std::iter::once_with(|| {
                self.meta_callback.map_or(Ok(()), |owner| owner.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.notification.map_or(Ok(()), |owner| owner.retire())
            }))
            .chain(std::iter::once_with(|| {
                self.permission
                    .map_or(Ok(()), |permission| permission.release())
            }))
            .chain(std::iter::once_with(|| {
                self.attempt.map_or(Ok(()), |(attempt, rollback)| {
                    ResidentCodeMutationRetirement::Attempt { attempt, rollback }.retire()
                })
            }))
        {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    contain_inline_owned_drop(incident);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl ResidentCodeMutationRetirement {
    /// Release exclusion and retire callback owners after leaving all guards.
    ///
    /// # Errors
    ///
    /// Returns the retained incident or the first panic payload from permission
    /// release and owner cleanup. Later cleanup incidents are contained. A NIF
    /// attempt with a rollback registry is finalized without resources before
    /// its owners retire outside that registry guard.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::TraceAdmission(admission) => admission.retire(),
            Self::TraceCleanup(retirement) => retirement.retire(),
            Self::MetaCallback(owner) => owner.retire(),
            Self::CallTraceHolder(holder) => holder.retire(),
            Self::Stateless(owner) => owner.retire(),
            Self::PortSources(sources) => sources.retire(),
            Self::SendObservation(observation) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(observation)))
            }
            Self::SendPayload(payload) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
            }
            Self::SendDelivery(delivery) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery)))
            }
            Self::SendSource(source) => retire_native_send_sources(source),
            Self::DetachCancellation(cancellation) => cancellation.retire(),
            Self::OwnedTracePatternState(OwnedTracePatternStateRetirement::Holder(owner)) => {
                owner.retire()
            }
            Self::OwnedBuildRecipe(owned, plan) => {
                let mut first = None;
                for source in owned {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
                    {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            contain_inline_owned_drop(incident);
                        }
                    }
                }
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(plan)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        contain_inline_owned_drop(incident);
                    }
                }
                first.map_or(Ok(()), Err)
            }
            Self::MetaTracer(tracer) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(tracer)))
            }
            Self::MetaPattern(pattern) => {
                let dreamvm_trace::registry::MetaPattern {
                    revision: _,
                    match_spec,
                    tracer,
                } = pattern;
                let first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(match_spec)));
                let second =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(tracer)));
                match (first, second) {
                    (Err(first), Err(second)) => {
                        contain_inline_owned_drop(second);
                        Err(first)
                    }
                    (Err(first), Ok(())) | (Ok(()), Err(first)) => Err(first),
                    (Ok(()), Ok(())) => Ok(()),
                }
            }
            Self::CallTraceRoutes(routes) => {
                let mut first = None;
                for route in routes {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route)))
                    {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            contain_inline_owned_drop(incident);
                        }
                    }
                }
                first.map_or(Ok(()), Err)
            }
            Self::InitNotification(retirement) => retirement.retire(),
            Self::Incident(incident) => Err(incident),
            Self::Permission(permission) => permission.release(),
            Self::Attempt { attempt, rollback } => {
                let attempt = if let Some(code) = rollback.as_ref() {
                    let completion = {
                        let mut code = code
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        code.finalize_module_nif_load(attempt, None)
                    };
                    let (_, attempt) = completion.into_parts();
                    attempt
                } else {
                    attempt
                };
                let retired = attempt.retire();
                let code_retired =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(rollback)));
                match (retired, code_retired) {
                    (Err(first), Err(later)) => {
                        contain_inline_owned_drop(later);
                        Err(first)
                    }
                    (Err(first), Ok(())) | (Ok(()), Err(first)) => Err(first),
                    (Ok(()), Ok(())) => Ok(()),
                }
            }
        }
    }
}

/// Exact callback terminal consumed after every staged effect settles.
#[doc(hidden)]
#[must_use = "a resident NIF-init terminal must finalize its code-server attempt"]
pub struct ResidentNifInitTerminal {
    attempt: dreamvm_code_server::ModuleNifLoadAttempt,
    transaction: Option<dreamvm_resources::NativeResourceTransaction>,
    receipt: ResidentNifInitResultReceipt,
}

impl ResidentNifInitTerminal {
    /// Split the move-only finalization authorities exactly once.
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_code_server::ModuleNifLoadAttempt,
        Option<dreamvm_resources::NativeResourceTransaction>,
        ResidentNifInitResultReceipt,
    ) {
        (self.attempt, self.transaction, self.receipt)
    }
}

/// Process-owned same-IP continuation for one selected Rustler init callback.
pub(crate) struct ResidentNifInitHolderInner {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) source: ProcessWord,
    pub(crate) attempt: Option<dreamvm_code_server::ModuleNifLoadAttempt>,
    pub(crate) code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    pub(crate) callback:
        Option<dreamvm_code_server::nif_interception::SelectedModuleNifLoadCallback>,
    pub(crate) stage: Option<ResidentNifInitStage>,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentNifInitHolder(pub(crate) ResidentNifInitHolderInner);
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    fn resident_nif_init_request(
        generation: core::num::NonZeroU64,
        resume_ip: usize,
    ) -> ResidentNifInitRequest {
        ResidentNifInitRequest {
            generation,
            resume_ip,
            _thread_bound: core::marker::PhantomData,
        }
    }

    fn validate_resident_nif_init_request(
        &self,
        request: &ResidentNifInitRequest,
    ) -> Result<(), ResidentNifInitFailure> {
        let holder = self
            .cold
            .resident_nif_init
            .as_ref()
            .ok_or(ResidentNifInitFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || self.ip != request.resume_ip
        {
            return Err(ResidentNifInitFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn replay_selected_nif_init(
        &self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Option<Result<(), InterpError>> {
        let holder = self.cold.resident_nif_init.as_ref()?;
        Some(
            if holder.resume_ip == self.ip
                && holder.site == site
                && holder.tail == tail
                && holder.owner.same_dispatch_owner(owner)
            {
                Err(InterpError::ResidentNifInitSettlementRequested {
                    request: Self::resident_nif_init_request(holder.generation, holder.resume_ip),
                })
            } else {
                Err(ResidentNifInitFailure::HolderOccupied.into())
            },
        )
    }

    /// Read the current move-only NIF-init phase after exact request validation.
    #[doc(hidden)]
    pub fn resident_nif_init_progress_stage(
        &self,
        request: &ResidentNifInitRequest,
    ) -> Result<ResidentNifInitProgressStage, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .resident_nif_init
            .as_ref()
            .expect("a validated NIF-init request retains its holder");
        match holder.stage.as_ref() {
            Some(ResidentNifInitStage::AwaitingDetach) => {
                Ok(ResidentNifInitProgressStage::AwaitingDetach)
            }
            Some(ResidentNifInitStage::Detaching(_)) => Ok(ResidentNifInitProgressStage::Detaching),
            Some(ResidentNifInitStage::BuildingDocument(_)) => {
                Ok(ResidentNifInitProgressStage::BuildingDocument)
            }
            Some(ResidentNifInitStage::CallbackReady { .. }) => {
                Ok(ResidentNifInitProgressStage::CallbackReady)
            }
            Some(ResidentNifInitStage::CallbackComplete { .. }) => {
                Ok(ResidentNifInitProgressStage::CallbackComplete)
            }
            None => Err(ResidentNifInitFailure::InvalidStage),
        }
    }

    /// Retain one code mutation cleanup owner until the slot releases its guards.
    #[doc(hidden)]
    pub fn retain_resident_code_mutation_retirement(
        &mut self,
        retirement: ResidentCodeMutationRetirement,
    ) {
        if let Some(previous) = self.gates.resident_code_mutation_retirement_mut().take() {
            let mut combined = ResidentTraceRetirement::empty();
            combined.absorb(previous.into_inner());
            combined.absorb(retirement);
            *self.gates.resident_code_mutation_retirement_mut() =
                Some(ResidentCodeMutationRetirementOwner::new_boxed(
                    ResidentCodeMutationRetirement::TraceCleanup(combined),
                ));
            return;
        }
        assert!(
            self.gates.resident_code_mutation_retirement().is_none(),
            "one slot owns one code mutation retirement"
        );
        *self.gates.resident_code_mutation_retirement_mut() =
            Some(ResidentCodeMutationRetirementOwner::new_boxed(retirement));
    }

    /// Keep original canceled message owners until the existing cleanup
    /// barrier restores the process and heap. Their words are Drop-only.
    #[doc(hidden)]
    pub fn retain_deferred_monitor_flush_retirement(
        &mut self,
        retirement: dreamvm_process::DeferredMonitorFlushRetirement,
    ) {
        if !retirement.has_reserved_capacity() {
            return;
        }
        let mut cleanup = ResidentTraceRetirement::empty();
        cleanup.deferred_monitor_messages = Some(retirement);
        self.retain_resident_code_mutation_retirement(
            ResidentCodeMutationRetirement::TraceCleanup(cleanup),
        );
    }

    /// Lend the actual preadmitted post-lease owner during cancellation.
    /// Unwind leaves every withdrawn source seated in the original holder.
    #[doc(hidden)]
    pub fn with_deferred_monitor_flush_retirement<R>(
        &mut self,
        visit: impl FnOnce(&mut dreamvm_process::DeferredMonitorFlushRetirement) -> R,
    ) -> R {
        if let Some(ResidentCodeMutationRetirement::TraceCleanup(cleanup)) = self
            .gates
            .resident_code_mutation_retirement_mut()
            .as_deref_mut()
            && let Some(retirement) = cleanup.deferred_monitor_messages.as_mut()
        {
            return visit(retirement);
        }
        // A flush with no converted sources needs no cleanup holder. The
        // process terminal checks capacity before any source withdrawal, so
        // this empty local cannot acquire an owner that needs postlease Drop.
        visit(&mut dreamvm_process::DeferredMonitorFlushRetirement::default())
    }

    pub(crate) fn withdraw_selected_meta_callback(&mut self) {
        if let Some(owner) = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.meta_callback.take())
        {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::MetaCallback(owner),
            );
        }
    }

    fn withdraw_selected_meta_routes(&mut self) {
        let routes = self.selected_call_trace.as_mut().and_then(|holder| {
            holder
                .routes
                .iter()
                .any(|route| {
                    route.purpose == dreamvm_trace::registry::SelectedCallTraceRoutePurpose::Meta
                })
                .then(|| std::mem::take(&mut holder.routes))
        });
        if let Some(routes) = routes {
            // A callback may have removed the registry's last source owner.
            // Retain this snapshot until program constants and State can retire
            // after the canonical lease and its semantic workspace are closed.
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::CallTraceRoutes(routes),
            );
        }
    }

    pub(crate) fn clear_selected_call_trace(&mut self) {
        self.withdraw_selected_meta_callback();
        self.withdraw_selected_meta_routes();
        if let Some(holder) = self.selected_call_trace.take() {
            let retirement = SelectedCallTraceRetirement::prepare(holder, self.nil_word);
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::CallTraceHolder(retirement),
            );
        }
    }

    /// Transfer the unique inert cleanup receipt before finishing the lease.
    #[doc(hidden)]
    pub fn take_resident_code_mutation_retirement(
        &mut self,
    ) -> Option<ResidentCodeMutationRetirement> {
        self.gates
            .resident_code_mutation_retirement_mut()
            .take()
            .map(ResidentCodeMutationRetirementOwner::into_inner)
    }

    /// Withdraw only source-free NIF authority for selected owner terminal cleanup.
    /// The canonical holder keeps its source and stage until Task retirement.
    #[doc(hidden)]
    pub fn take_resident_nif_init_cancellation(
        &mut self,
    ) -> Option<ResidentCodeMutationRetirement> {
        self.clear_resident_stateless_bif();
        self.clear_selected_call_trace();
        self.clear_selected_trace_pattern_compile();
        let source = self
            .yielding_bif
            .as_mut()
            .and_then(|wrapper| wrapper.trace_change.as_mut())
            .and_then(|holder| holder.continuation.take_unsubmitted_source());
        if let Some(source) = source {
            self.retain_unsubmitted_trace_source(source);
        }
        if let Some(change) = self
            .yielding_bif
            .as_mut()
            .and_then(|wrapper| wrapper.trace_change.take())
        {
            self.retain_trace_process_domain_source(change.continuation);
        }
        if let Some(admission) = self
            .yielding_bif
            .as_mut()
            .and_then(|wrapper| wrapper.trace_admission.take())
        {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::TraceAdmission(admission),
            );
        }
        if let Some(retirement) = self.gates.resident_code_mutation_retirement_mut().take() {
            return Some(retirement.into_inner());
        }
        let holder = self.cold.as_mut_opt()?.resident_nif_init.as_mut()?;
        let attempt = holder.attempt.take()?;
        Some(ResidentCodeMutationRetirement::Attempt {
            attempt,
            rollback: Some(std::sync::Arc::clone(&holder.code_server)),
        })
    }

    pub(crate) fn retain_unsubmitted_trace_source(
        &mut self,
        source: dreamvm_process::SelectedTraceChangeRequest,
    ) {
        let mut cleanup = ResidentTraceRetirement::empty();
        cleanup.source = Some(ResidentTraceSource::Target(source));
        self.retain_resident_code_mutation_retirement(
            ResidentCodeMutationRetirement::TraceCleanup(cleanup),
        );
    }

    pub(crate) fn prevalidate_selected_nif_init(&self) -> Result<(), ResidentNifInitFailure> {
        if self.cold.resident_nif_init.is_some()
            || self.gates.resident_code_mutation_retirement().is_some()
        {
            return Err(ResidentNifInitFailure::HolderOccupied);
        }
        self.cold
            .next_resident_nif_init_generation
            .ok_or(ResidentNifInitFailure::GenerationExhausted)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_selected_nif_init(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        source: ProcessWord,
        attempt: dreamvm_code_server::ModuleNifLoadAttempt,
        callback: Option<dreamvm_code_server::nif_interception::SelectedModuleNifLoadCallback>,
        code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    ) -> InterpError {
        // The caller checks these before beginning the code-server transaction.
        debug_assert!(self.prevalidate_selected_nif_init().is_ok());
        let resume_ip = self.ip;
        let cold = self.cold.ensure_mut();
        let generation = cold
            .next_resident_nif_init_generation
            .expect("prevalidated NIF admission retains its generation");
        cold.next_resident_nif_init_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        cold.resident_nif_init = Some(ResidentNifInitHolder::new_boxed(
            ResidentNifInitHolderInner {
                generation,
                resume_ip,
                site,
                tail,
                owner,
                source,
                attempt: Some(attempt),
                code_server,
                callback,
                stage: Some(ResidentNifInitStage::AwaitingDetach),
            },
        ));
        InterpError::ResidentNifInitSettlementRequested {
            request: Self::resident_nif_init_request(generation, resume_ip),
        }
    }

    /// Read the exact resident load-info root before detachment.
    #[doc(hidden)]
    pub fn resident_nif_init_detach_source(
        &self,
        request: &ResidentNifInitRequest,
    ) -> Result<ProcessWord, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .resident_nif_init
            .as_ref()
            .expect("a validated NIF-init request retains its holder");
        if !matches!(holder.stage, Some(ResidentNifInitStage::AwaitingDetach)) {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        Ok(holder.source)
    }

    /// Whether this request already owns its bounded load-info detach.
    #[doc(hidden)]
    pub fn resident_nif_init_detach_installed(
        &self,
        request: &ResidentNifInitRequest,
    ) -> Result<bool, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .resident_nif_init
            .as_ref()
            .expect("a validated NIF-init request retains its holder");
        Ok(matches!(
            holder.stage,
            Some(ResidentNifInitStage::Detaching(_))
        ))
    }

    /// Move the load-info root into its bounded detach continuation.
    #[doc(hidden)]
    pub fn install_resident_nif_init_detach(
        &mut self,
        request: &ResidentNifInitRequest,
        detach: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<(), ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let nil_word = self.nil_word;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        if !matches!(holder.stage, Some(ResidentNifInitStage::AwaitingDetach)) {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        holder.source = nil_word;
        holder.stage = Some(ResidentNifInitStage::Detaching(detach));
        Ok(())
    }

    /// Lend the exact bounded load-info detach inside its owning holder.
    #[doc(hidden)]
    pub fn with_resident_nif_init_detach_mut<R>(
        &mut self,
        request: &ResidentNifInitRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        let Some(ResidentNifInitStage::Detaching(detach)) = holder.stage.as_mut() else {
            return Err(ResidentNifInitFailure::InvalidStage);
        };
        Ok(use_detach(detach))
    }

    /// Withdraw a ready bounded load-info detach for its fused publication.
    #[doc(hidden)]
    pub fn take_resident_nif_init_detach(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        let Some(ResidentNifInitStage::Detaching(detach)) = holder.stage.take() else {
            return Err(ResidentNifInitFailure::InvalidStage);
        };
        Ok(detach)
    }

    /// Transfer one completed detach into the bounded document stage.
    #[doc(hidden)]
    pub fn install_resident_nif_init_document_session(
        &mut self,
        request: &ResidentNifInitRequest,
        source: OwnedTerm,
    ) -> Result<(), ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        if holder.stage.is_some() {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        holder.stage = Some(ResidentNifInitStage::BuildingDocument(
            OwnedTermDocumentSession::new(source),
        ));
        Ok(())
    }

    /// Take the bounded load-info document session for one scheduler slice.
    #[doc(hidden)]
    pub fn take_resident_nif_init_document_session(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<Option<OwnedTermDocumentSession>, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        match holder.stage.take() {
            Some(ResidentNifInitStage::BuildingDocument(session)) => Ok(Some(session)),
            Some(stage @ ResidentNifInitStage::AwaitingDetach)
            | Some(stage @ ResidentNifInitStage::Detaching(_))
            | Some(stage @ ResidentNifInitStage::CallbackReady { .. })
            | Some(stage @ ResidentNifInitStage::CallbackComplete { .. }) => {
                holder.stage = Some(stage);
                Ok(None)
            }
            None => Err(ResidentNifInitFailure::InvalidStage),
        }
    }

    /// Restore the exact bounded load-info document session after a partial slice.
    #[doc(hidden)]
    pub fn restore_resident_nif_init_document_session(
        &mut self,
        request: &ResidentNifInitRequest,
        session: OwnedTermDocumentSession,
    ) -> Result<(), ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        if holder.stage.is_some() {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        holder.stage = Some(ResidentNifInitStage::BuildingDocument(session));
        Ok(())
    }

    /// Publish the completed source-free document inside the same holder.
    #[doc(hidden)]
    pub fn finish_resident_nif_init_document(
        &mut self,
        request: &ResidentNifInitRequest,
        source: OwnedTerm,
        document: TermDocument,
    ) -> Result<(), ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated NIF-init request retains its holder");
        if holder.stage.is_some() {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        holder.stage = Some(ResidentNifInitStage::CallbackReady { source, document });
        Ok(())
    }

    /// Withdraw one ready callback while its exact attempt remains resident.
    #[doc(hidden)]
    pub fn take_resident_nif_init_callback(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<Option<ResidentNifInitCallback>, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        if !matches!(
            self.cold
                .resident_nif_init
                .as_ref()
                .and_then(|holder| holder.stage.as_ref()),
            Some(ResidentNifInitStage::CallbackReady { .. })
        ) {
            return Ok(None);
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated callback retains its NIF-init holder");
        let ResidentNifInitStage::CallbackReady { source, document } = holder
            .stage
            .take()
            .expect("a validated callback retains its ready stage")
        else {
            unreachable!("a callback-ready NIF-init stage was validated before take")
        };
        Ok(Some(ResidentNifInitCallback {
            callback: holder.callback,
            source,
            document,
            module: holder
                .attempt
                .as_ref()
                .expect("active NIF holder owns its attempt")
                .module(),
            native_impl: holder
                .attempt
                .as_ref()
                .expect("active NIF holder owns its attempt")
                .native_impl(),
        }))
    }

    /// Retain callback effects and its accepted registration without replay.
    /// A veto keeps no transaction but still publishes its ordinary sends.
    #[doc(hidden)]
    pub fn finish_resident_nif_init_callback(
        &mut self,
        request: &ResidentNifInitRequest,
        source: OwnedTerm,
        transaction: Option<dreamvm_resources::NativeResourceTransaction>,
        effects: Vec<ResidentNifInitEffect>,
    ) -> Result<(), ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated callback retains its NIF-init holder");
        if holder.stage.is_some() {
            return Err(ResidentNifInitFailure::InvalidStage);
        }
        holder.stage = Some(ResidentNifInitStage::CallbackComplete {
            source,
            transaction,
            effects: effects.into(),
        });
        Ok(())
    }

    /// Take the next staged callback effect in source order.
    #[doc(hidden)]
    pub fn take_resident_nif_init_effect(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<Option<ResidentNifInitEffect>, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.as_mut())
            .expect("a validated effect request retains its NIF-init holder");
        let Some(ResidentNifInitStage::CallbackComplete { effects, .. }) = holder.stage.as_mut()
        else {
            return Err(ResidentNifInitFailure::InvalidStage);
        };
        Ok(effects.pop_front())
    }

    /// Consume the exact module attempt only after every callback effect.
    #[doc(hidden)]
    pub fn take_resident_nif_init_terminal(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<Option<ResidentNifInitTerminal>, ResidentNifInitFailure> {
        self.validate_resident_nif_init_request(request)?;
        if !matches!(
            self.cold
                .resident_nif_init
                .as_ref()
                .and_then(|holder| holder.stage.as_ref()),
            Some(ResidentNifInitStage::CallbackComplete { effects, .. }) if effects.is_empty()
        ) {
            return Ok(None);
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.take())
            .expect("a validated terminal retains its NIF-init holder")
            .into_inner();
        let ResidentNifInitStage::CallbackComplete {
            source,
            transaction,
            effects,
        } = holder
            .stage
            .expect("a validated terminal retains its callback-complete stage")
        else {
            unreachable!("a callback-complete NIF-init stage was validated before take")
        };
        debug_assert!(effects.is_empty());
        drop(source);
        Ok(Some(ResidentNifInitTerminal {
            attempt: holder
                .attempt
                .expect("active NIF terminal owns its attempt"),
            transaction,
            receipt: ResidentNifInitResultReceipt {
                site: holder.site,
                tail: holder.tail,
                owner: holder.owner,
            },
        }))
    }

    /// Abort any precommit NIF-init stage and recover its exact attempt.
    #[doc(hidden)]
    pub fn abort_resident_nif_init(
        &mut self,
        request: &ResidentNifInitRequest,
    ) -> Result<
        (
            dreamvm_code_server::ModuleNifLoadAttempt,
            ResidentNifInitResultReceipt,
        ),
        ResidentNifInitFailure,
    > {
        self.validate_resident_nif_init_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_nif_init.take())
            .expect("a validated abort retains its NIF-init holder")
            .into_inner();
        drop(holder.stage);
        Ok((
            holder.attempt.expect("active NIF abort owns its attempt"),
            ResidentNifInitResultReceipt {
                site: holder.site,
                tail: holder.tail,
                owner: holder.owner,
            },
        ))
    }

    /// Retain the selected `load_nif/2` result and transfer its exact build request.
    /// The caller settles this request before opcode replay, so initialization
    /// and library lifecycle admission are not repeated.
    #[doc(hidden)]
    pub fn install_resident_nif_init_result(
        &mut self,
        receipt: ResidentNifInitResultReceipt,
        initialized: bool,
        finalized: bool,
    ) -> Result<ResidentStatelessBifRequest, ResidentNifInitFailure> {
        let answer = if initialized && finalized {
            ResidentCompatibilityBuildAnswer::Atom(erly_symbols::Atom::known("ok"))
        } else if !initialized {
            ResidentCompatibilityBuildAnswer::LoadNifError {
                reason: erly_symbols::Atom::known("load"),
                detail: ResidentLoadNifErrorDetail::Text(
                    "Library load-call unsuccessful (1).".to_owned(),
                ),
            }
        } else {
            ResidentCompatibilityBuildAnswer::LoadNifError {
                reason: erly_symbols::Atom::known("bad_lib"),
                detail: ResidentLoadNifErrorDetail::Text(
                    "The NIF load attempt no longer owns the calling module generation.".to_owned(),
                ),
            }
        };
        match self.prepare_selected_compatibility_build(
            receipt.site,
            receipt.tail,
            receipt.owner,
            answer,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => Ok(request),
            Ok(()) | Err(_) => Err(ResidentNifInitFailure::InvalidStage),
        }
    }
}
