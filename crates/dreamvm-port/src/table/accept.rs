//! Classic gen_tcp-style async accept: pending accept state, listener accept slots, and classic port admission.

use super::*;

/// The original listener accept source before its canonical result is published.
/// This holder owns no mailbox terms; its pending child seat remains unpublished.
#[doc(hidden)]
#[must_use = "an async accept must publish or roll back its original admission"]
pub struct PendingClassicAsyncAccept {
    pub(super) listener: DreamPort,
    pub(super) reference: u16,
    caller: DreamPid,
    directory: Arc<dreamvm_process::PidDirectory>,
    generation: dreamvm_process::DirectoryGeneration,
    admission: PreparedClassicPortAdmission,
    route: dreamvm_bif_inet::ClassicBirthRegistry,
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    runtime: tokio::runtime::Handle,
    pub(super) state: ClassicAsyncAcceptState,
    pub(super) completion_credit: Option<PendingPortDeliveryCredit>,
    wake: Arc<ClassicAsyncAcceptWake>,
}

pub(super) enum ClassicAsyncAcceptState {
    Pending(
        std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            dreamvm_bif_inet::PreparedClassicBirth,
                            dreamvm_bif_inet::ClassicBirthFailure,
                        >,
                    > + Send,
            >,
        >,
    ),
    Ready(Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>),
}

// The wake carries readiness only. The operation retains the sole socket and
// admission sources, even when several host wakes coalesce.
pub(super) struct ClassicAsyncAcceptWake {
    pub(super) nominated: std::sync::atomic::AtomicBool,
    pub(super) notify: Arc<Notify>,
}

impl std::task::Wake for ClassicAsyncAcceptWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.nominated.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}

impl PendingClassicAsyncAccept {
    // Qualification and caller generation precede source withdrawal. A later
    // Closing transition cancels this same accepted operation in the Home drive.
    #[allow(
        clippy::too_many_arguments,
        reason = "one admitted accept keeps its identity, generation, plan, and credits together"
    )]
    pub(super) fn bind(
        listener: DreamPort,
        reference: u16,
        directory: Arc<dreamvm_process::PidDirectory>,
        generation: dreamvm_process::DirectoryGeneration,
        admission: PreparedClassicPortAdmission,
        plan: dreamvm_bif_inet::ClassicBirthPlan,
        notify: Arc<Notify>,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        completion_credit: PendingPortDeliveryCredit,
    ) -> Self {
        let caller = admission.owner.clone();
        let route = plan.registry().clone();
        let runtime = plan.context().runtime_handle().clone();
        let future =
            Box::pin(plan.start(admission.port.clone(), admission.activity_source.clone()));
        Self {
            listener,
            reference,
            caller,
            directory,
            generation,
            admission,
            route,
            lifecycle,
            delivery: None,
            runtime,
            state: ClassicAsyncAcceptState::Pending(future),
            completion_credit: Some(completion_credit),
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify,
            }),
        }
    }

    /// Observe the original caller generation without local residency guesses.
    /// Closing and Dead do not publish a live generation; Moving retains it.
    /// This read grants no publication authority for a completed child.
    #[doc(hidden)]
    #[must_use]
    pub fn caller_is_live(&self) -> bool {
        self.directory.directory_generation(&self.caller) == Some(self.generation)
    }

    /// Observe whether the exact pending source has an unconsumed host wake.
    #[doc(hidden)]
    #[must_use]
    pub fn is_nominated(&self) -> bool {
        matches!(self.state, ClassicAsyncAcceptState::Ready(_))
            || self.wake.nominated.load(Ordering::Acquire)
    }

    /// Poll the same original host future after table and resident loans end.
    /// A pending source stays outside the completed-delivery FIFO.
    #[doc(hidden)]
    pub fn poll_host(&mut self) -> std::task::Poll<()> {
        let ClassicAsyncAcceptState::Pending(future) = &mut self.state else {
            return std::task::Poll::Ready(());
        };
        if !self.wake.nominated.swap(false, Ordering::AcqRel) {
            return std::task::Poll::Pending;
        }
        let _runtime = self.runtime.enter();
        let waker = std::task::Waker::from(Arc::clone(&self.wake));
        let mut context = std::task::Context::from_waker(&waker);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(result) => {
                self.state = ClassicAsyncAcceptState::Ready(result);
                std::task::Poll::Ready(())
            }
        }
    }

    /// Borrow the original reference and listener for inet_async publication.
    #[doc(hidden)]
    #[must_use]
    pub fn destination(&self) -> (&DreamPid, &DreamPort, u16) {
        (&self.caller, &self.listener, self.reference)
    }

    /// Borrow the dormant host completion without withdrawing its admission.
    #[doc(hidden)]
    #[must_use]
    pub fn ready(
        &self,
    ) -> Option<
        &Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>,
    > {
        match &self.state {
            ClassicAsyncAcceptState::Pending(_) => None,
            ClassicAsyncAcceptState::Ready(result) => Some(result),
        }
    }

    /// Prepare dormant backing qualification before original arrival admission.
    #[doc(hidden)]
    pub fn prepare_ready(&mut self, table: &PortTable) -> Result<(), PortIdentityError> {
        if let Some(Ok(prepared)) = self.ready() {
            let resource = prepared.resource().clone();
            let backend = prepared.backend_override();
            table.prepare_classic_port_resource(
                &mut self.admission,
                &resource,
                &self.route,
                backend,
            )?;
        }
        Ok(())
    }

    /// Borrow the exact completed inet_async scalar result.
    #[doc(hidden)]
    pub fn result_identity(&self) -> Option<Result<&DreamPort, erly_symbols::Atom>> {
        match self.ready()? {
            Ok(_) => Some(Ok(self.admission.port())),
            Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)) => Some(Err(reason.clone())),
            Err(dreamvm_bif_inet::ClassicBirthFailure::Raise(_)) => {
                unreachable!(
                    "an admitted listener accept has only socket success or errno completion"
                )
            }
        }
    }

    /// Keep one exact prepared arrival through capacity and lifecycle refusal.
    #[doc(hidden)]
    pub fn delivery_mut(&mut self) -> &mut Option<dreamvm_process::PreparedResidentSignalDelivery> {
        &mut self.delivery
    }

    /// Commit the original Live Port and locator before its message becomes visible.
    /// Caller generation is rechecked inside the original arrival acceptance guard.
    #[doc(hidden)]
    pub fn commit_ready_with(
        &mut self,
        table: &mut PortTable,
        mut trace: Option<(
            &mut dreamvm_trace::registry::SessionMap,
            &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
        )>,
        accept: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> bool {
        if !self.caller_is_live() {
            return false;
        }
        if matches!(self.ready(), Some(Err(_))) {
            let directory = &self.directory;
            let caller = &self.caller;
            let generation = self.generation;
            let mut commit = || directory.directory_generation(caller) == Some(generation);
            return match self.lifecycle.as_ref() {
                Some(permit) => permit
                    .with_publication(|| accept(&mut commit))
                    .unwrap_or(false),
                None => accept(&mut commit),
            };
        }
        let locator = match table.prepared_classic_port_locator(&self.admission) {
            Ok(locator) => locator,
            Err(_) => return false,
        };
        let port = self.admission.port().clone();
        let domain = self.admission.identity_domain().clone();
        let route = self.route.clone();
        route
            .with_prepared_classic_locator_publication(&port, &domain, |weak| {
                let mut weak = Some(weak);
                let mut locator = Some(locator);
                let directory = &self.directory;
                let caller = &self.caller;
                let generation = self.generation;
                let admission = &mut self.admission;
                let mut commit = || {
                    if directory.directory_generation(caller) != Some(generation) {
                        return false;
                    }
                    let published = match trace.as_mut() {
                        Some((sessions, birth)) => table
                            .commit_prepared_classic_port_admission_with_trace(
                                admission, sessions, birth,
                            ),
                        None => table.commit_prepared_classic_port_admission(admission),
                    };
                    if published.is_err() {
                        return false;
                    }
                    weak.take()
                        .expect("original empty locator credit")
                        .commit(locator.take().expect("original staged locator"));
                    true
                };
                match self.lifecycle.as_ref() {
                    Some(permit) => permit
                        .with_publication(|| accept(&mut commit))
                        .unwrap_or(false),
                    None => accept(&mut commit),
                }
            })
            .unwrap_or(false)
    }

    /// Activate the accepted original reader after every publication guard is released.
    #[doc(hidden)]
    pub fn activate_ready(&mut self) {
        if matches!(&self.state, ClassicAsyncAcceptState::Ready(Ok(_))) {
            let state = std::mem::replace(
                &mut self.state,
                ClassicAsyncAcceptState::Ready(Err(dreamvm_bif_inet::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("closed"),
                ))),
            );
            if let ClassicAsyncAcceptState::Ready(Ok(prepared)) = state {
                prepared.activate();
            }
        }
    }

    /// Roll back at the original Home before independently retiring sources.
    /// The consumer must retain this same holder when rollback is refused.
    ///
    /// # Errors
    /// Returns the existing exact-table qualification failure unchanged.
    #[doc(hidden)]
    pub fn rollback(&mut self, table: &mut PortTable) -> Result<(), PortIdentityError> {
        if self.admission.is_pending() {
            table.rollback_classic_port_admission(&mut self.admission)?;
            match &self.route {
                dreamvm_bif_inet::ClassicBirthRegistry::Tcp(route) => {
                    let empty = route.remove_classic_locator(
                        self.admission.port(),
                        self.admission.identity_domain(),
                    );
                    assert!(
                        empty.is_none(),
                        "an unpublished accept locator has no Live source"
                    );
                }
                _ => unreachable!("listener accepts retain TCP registry"),
            }
        }
        Ok(())
    }

    /// Retire the rolled-back host source and admission outside all loans.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    ///
    /// # Panics
    /// Panics if the original child seat has not been rolled back or published.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            !self.admission.is_pending(),
            "async accept retains exact rollback custody"
        );
        let Self {
            admission,
            route,
            lifecycle,
            delivery,
            runtime,
            state,
            completion_credit,
            listener,
            caller,
            directory,
            generation: _,
            reference: _,
            wake,
        } = self;
        let mut first = None;
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completion_credit))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(runtime))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(lifecycle))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state))),
        );
        // The admission owns independent observer and backing sources. Use
        // its original contained retirement instead of composite field Drop.
        PortTable::retain_first_incident(&mut first, admission.retire());
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(listener))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(caller))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(directory))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wake))),
        );
        first.map_or(Ok(()), Err)
    }
}

#[derive(Default)]
pub(super) struct ClassicPortOperations {
    // Fallibly admitted storage for the sole passive IO operation, never a
    // second queue. Length is at most one; pop preserves retry capacity.
    pub(super) io: Vec<PendingClassicAsyncIo>,
    pub(super) retired_io: Option<inet_async::ClassicIoWait>,
    pub(super) next_reference: u16,
    pub(super) operations: Vec<PendingClassicAsyncAccept>,
    pub(super) reserved: Arc<AtomicUsize>,
}

/// One reserved seat in the original listener operation cohort.
#[doc(hidden)]
#[must_use = "retain the original accept seat until install or cancellation"]
pub struct PreparedClassicAsyncAcceptSlot {
    pub(super) table: Arc<Notify>,
    pub(super) listener: DreamPort,
    pub(super) reference: u16,
    pub(super) reserved: Arc<AtomicUsize>,
}

impl Drop for PreparedClassicAsyncAcceptSlot {
    fn drop(&mut self) {
        let before = self.reserved.fetch_sub(1, Ordering::AcqRel);
        assert!(
            before != 0,
            "an async accept releases its original seat once"
        );
    }
}

impl PreparedClassicAsyncAcceptSlot {
    /// The original descriptor-local unsigned 16-bit reference.
    #[doc(hidden)]
    #[must_use]
    pub const fn reference(&self) -> u16 {
        self.reference
    }
}

/// The same operation detached only for offloan host polling.
#[doc(hidden)]
#[must_use = "restore the original accept or roll back its child admission"]
pub struct PreparedClassicAsyncAcceptWork {
    pub(super) slot: PreparedClassicAsyncAcceptSlot,
    pub(super) operation: PendingClassicAsyncAccept,
}

impl PreparedClassicAsyncAcceptWork {
    /// Borrow the original operation without transferring its child seat.
    #[doc(hidden)]
    pub fn operation_mut(&mut self) -> &mut PendingClassicAsyncAccept {
        &mut self.operation
    }

    /// Retire the rolled-back original source outside table and resident loans.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    ///
    /// # Panics
    /// Panics if the exact child seat still needs rollback.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let Self { slot, operation } = self;
        drop(slot);
        operation.retire()
    }
}

/// Reserved storage for a classic socket before its host effect.
/// This is not a live port until the exact caller publishes its result.
pub(super) enum ClassicPortSeat {
    Pending {
        port: DreamPort,
        owner: DreamPid,
    },
    Live {
        port: DreamPort,
        resource: dreamvm_bif_inet::ClassicPortResource,
        accepts: ClassicPortOperations,
    },
}

/// Detached admission for one exact unpublished canonical classic port seat.
///
/// The scheduler must return this owner to its original table for commit or
/// rollback. Dropping it releases the unpublished live-index reservation but
/// does not remove the table row; cancellation therefore retains this token
/// in its existing owner receipt until exact table rollback.
#[doc(hidden)]
#[must_use = "classic admission must commit or roll back at its exact table"]
pub struct PreparedClassicPortAdmission {
    pub(super) accepts: Option<ClassicPortOperations>,
    pub(super) table_identity: Arc<Notify>,
    pub(super) key: u64,
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) live_reservation: Option<SelectedPortLiveReservation>,
    pub(super) staged_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    pub(super) staged_backend_data: Option<OwnedTerm>,
    pub(super) retired_backend_data: Option<OwnedTerm>,
    pub(super) membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    pub(super) monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
    pub(super) deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    pub(super) activity_source: dreamvm_resources::port_profile::PortActivitySource,
    pub(super) birth_activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
}

impl PreparedClassicPortAdmission {
    /// Borrow the original owner and staged driver metadata before publication.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_open_metadata(&self) -> Option<(&DreamPid, &'static str)> {
        self.staged_resource
            .as_ref()?
            .driver_metadata()
            .map(|(driver, _)| (&self.owner, driver))
    }

    /// Whether the original unpublished reservation still requires rollback.
    #[doc(hidden)]
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.live_reservation.is_some()
    }

    /// Retire each source after exact table commit or rollback and all loans.
    ///
    /// # Errors
    /// Returns the first incident after attempting every source retirement.
    ///
    /// # Panics
    /// Panics if a still-pending table reservation was not rolled back.
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            self.live_reservation.is_none(),
            "classic source retirement follows exact commit or rollback"
        );
        let Self {
            accepts,
            table_identity,
            key: _,
            port,
            owner,
            live_reservation,
            monitors,
            deliveries,
            activity_source,
            birth_activity,
            staged_resource,
            staged_backend_data,
            retired_backend_data,
            membership,
        } = self;
        let mut first = None;
        macro_rules! retire {
            ($source:expr) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(secondary);
                    }
                }
            };
        }
        retire!(accepts);
        retire!(staged_resource);
        retire!(staged_backend_data);
        retire!(retired_backend_data);
        retire!(membership);
        retire!(birth_activity);
        retire!(activity_source);
        retire!(monitors);
        retire!(deliveries);
        retire!(live_reservation);
        retire!(table_identity);
        retire!(port);
        retire!(owner);
        match first {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }

    /// Borrow the original VM qualification retained for exact cancellation.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        self.monitors.identity_domain()
    }

    /// Borrow the same source admitted before the original host effect.
    #[must_use]
    pub fn activity_source(&self) -> &dreamvm_resources::port_profile::PortActivitySource {
        &self.activity_source
    }

    /// Retain the original birth callback token through effect and publication.
    /// Activation belongs to the existing issuing operation exactly once.
    #[must_use]
    pub fn birth_activity(&self) -> Arc<dreamvm_resources::port_profile::PortActivityToken> {
        Arc::clone(&self.birth_activity)
    }

    /// Exact unpublished identity to admit into the caller destination.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }
}

// Only displaced driver owners enter this existing cold retirement carrier.
// The original OS close remains a callback in SelectedClosedPort; a natural
// Failed ACCEPT preparation retains its original sources in the existing
// selected retirement carrier. No future, lifecycle credit or admission drops
// while the Port table is borrowed.
#[derive(Default)]
pub(super) struct ClassicAcceptPreparation {
    pub(super) plan: Option<dreamvm_bif_inet::ClassicBirthPlan>,
    pub(super) lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    pub(super) slot: Option<PreparedClassicAsyncAcceptSlot>,
    pub(super) admission: Option<PreparedClassicPortAdmission>,
    pub(super) operation: Option<PendingClassicAsyncAccept>,
    pub(super) directory: Option<Arc<dreamvm_process::PidDirectory>>,
    pub(super) handle: Option<tokio::runtime::Handle>,
    pub(super) completion_credit: Option<PendingPortDeliveryCredit>,
}

impl ClassicAcceptPreparation {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let Self {
            plan,
            lifecycle,
            slot,
            admission,
            operation,
            directory,
            handle,
            completion_credit,
        } = self;
        let mut first = None;
        if let Some(operation) = operation {
            PortTable::retain_first_incident(&mut first, operation.retire());
        }
        if let Some(admission) = admission {
            PortTable::retain_first_incident(&mut first, admission.retire());
        }
        macro_rules! retire {
            ($source:expr) => {
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source))),
                );
            };
        }
        retire!(plan);
        retire!(lifecycle);
        retire!(slot);
        retire!(directory);
        retire!(handle);
        retire!(completion_credit);
        first.map_or(Ok(()), Err)
    }
}
